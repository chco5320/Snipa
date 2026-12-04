//! WS-3: the CLI bridge. The everyday tests drive a stand-in `.cmd` script (the shape npm
//! installs a CLI in) that records how it was started and plays back a recorded stream; the
//! `#[ignore]` test at the end asks the real `claude` CLI about a generated image.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures::StreamExt;
use snipa_lib::inference::{
    cli_bridge, CancellationToken, ChatTurn, Endpoints, InferenceProvider, InferenceRequest, KeySource, Media,
    ProviderError, Router, StreamDelta,
};
use snipa_lib::ipc::{CliTool, PrivacySettings, ProviderId, ProvidersSettings};

const PROTOCOL: &str = "# Fast answer\nAnswer with the colour only, in one word.";

/// The part of a `claude -p --output-format stream-json` run before the first pause.
const FIRST_LINES: &str = r#"{"type":"system","subtype":"init","session_id":"s1","tools":[],"model":"claude-haiku-5-5"}
{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","role":"assistant","content":[],"usage":{"input_tokens":3,"output_tokens":1}}},"session_id":"s1"}
{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}},"session_id":"s1"}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Re"}},"session_id":"s1"}
"#;

const LAST_LINES: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"d"}},"session_id":"s1"}
{"type":"stream_event","event":{"type":"content_block_stop","index":0},"session_id":"s1"}
{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"Red"}]},"session_id":"s1"}
{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}},"session_id":"s1"}
{"type":"stream_event","event":{"type":"message_stop"},"session_id":"s1"}
{"type":"result","subtype":"success","is_error":false,"result":"Red","session_id":"s1","usage":{"input_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":10,"output_tokens":2}}
"#;

/// Records its arguments, working folder, stdin and the files it was handed, next to itself.
const RECORD: &str = r#"@echo off
setlocal
> "%~dp0args.txt" echo %*
> "%~dp0cwd.txt" cd
findstr "^" > "%~dp0stdin.txt"
if exist image-1.png copy /b image-1.png "%~dp0seen-image-1.png" > nul
if exist system.md copy /b system.md "%~dp0seen-system.md" > nul
type "%~dp0first.jsonl"
"#;

/// About one second of silence, then the rest of the answer.
const THEN_FINISH: &str = r#"ping -n 2 127.0.0.1 > nul
type "%~dp0last.jsonl"
"#;

/// Never finishes: a grandchild process that holds `lock.txt` open for two minutes.
const THEN_HANG: &str = r#"ping -n 120 127.0.0.1 > "%~dp0lock.txt"
type "%~dp0last.jsonl"
"#;

fn rt() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("tokio runtime")
    })
}

/// A folder holding a stand-in `claude.cmd` and its fixtures.
struct Shim {
    dir: tempfile::TempDir,
}

impl Shim {
    fn new(script: &str) -> Self {
        let dir = tempfile::tempdir().expect("temp folder");
        // cmd.exe wants CRLF line endings in a batch file.
        std::fs::write(dir.path().join("claude.cmd"), script.replace('\n', "\r\n")).expect("write the script");
        std::fs::write(dir.path().join("first.jsonl"), FIRST_LINES).expect("write fixture");
        std::fs::write(dir.path().join("last.jsonl"), LAST_LINES).expect("write fixture");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn provider(&self, model: &str) -> Arc<dyn InferenceProvider> {
        cli_bridge::with_executable(CliTool::Claude, model.into(), self.path("claude.cmd")).expect("provider")
    }

    fn text(&self, name: &str) -> String {
        let raw = std::fs::read(self.path(name)).unwrap_or_else(|error| panic!("{name} was not written: {error}"));
        String::from_utf8_lossy(&raw).replace("\r\n", "\n").trim().to_string()
    }

    /// The private folder the CLI was started in.
    fn work_folder(&self) -> PathBuf {
        PathBuf::from(self.text("cwd.txt"))
    }
}

/// A PNG of a white canvas with one solid square in the middle.
fn square_png(colour: [u8; 3]) -> Arc<Vec<u8>> {
    let mut canvas = image::RgbImage::from_pixel(256, 256, image::Rgb([255, 255, 255]));
    for y in 48..208 {
        for x in 48..208 {
            canvas.put_pixel(x, y, image::Rgb(colour));
        }
    }
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(canvas)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode a PNG");
    Arc::new(png)
}

fn colour_request(png: &Arc<Vec<u8>>) -> InferenceRequest {
    InferenceRequest {
        model: String::new(),
        system: PROTOCOL.into(),
        turns: vec![ChatTurn::user(
            "What colour is the square?",
            vec![Media::Image { mime: "image/png".into(), data: png.clone() }],
        )],
        max_output_tokens: 64,
    }
}

async fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn assert_removed(folder: &Path) {
    assert!(
        wait_until(Duration::from_secs(6), || !folder.exists()).await,
        "the work folder {} was left behind",
        folder.display()
    );
}

#[test]
fn streams_the_answer_and_hands_the_cli_its_prompt_image_and_protocol() {
    rt().block_on(async {
        let shim = Shim::new(&format!("{RECORD}{THEN_FINISH}"));
        let provider = shim.provider("claude-haiku-5-5");
        assert_eq!(provider.id(), "cli_bridge");
        assert!(!provider.supports_video());
        let png = square_png([255, 0, 0]);

        let mut stream = provider.stream(colour_request(&png), CancellationToken::new()).await.expect("the CLI starts");
        let mut items = Vec::new();
        while let Some(item) = stream.next().await {
            items.push((Instant::now(), item));
        }
        let ended = Instant::now();
        drop(stream);

        let deltas: Vec<_> = items.iter().map(|(_, item)| item.clone()).collect();
        assert_eq!(
            deltas,
            [
                Ok(StreamDelta::Text("Re".into())),
                Ok(StreamDelta::Text("d".into())),
                Ok(StreamDelta::Usage { input_tokens: 13, output_tokens: 2, cached_input_tokens: 10 }),
            ]
        );
        let lead = ended - items[0].0;
        assert!(lead > Duration::from_millis(400), "the first delta arrived only {lead:?} before the end");
        println!("first delta arrived {lead:?} before the CLI finished");

        assert_eq!(
            shim.text("args.txt"),
            "-p --output-format stream-json --include-partial-messages --verbose --tools \"\" \
             --no-session-persistence --safe-mode --effort low --system-prompt-file system.md \
             --model claude-haiku-5-5"
        );
        assert_eq!(shim.text("stdin.txt"), "What colour is the square?\n@image-1.png");
        assert_eq!(std::fs::read(shim.path("seen-image-1.png")).expect("the CLI saw the image"), *png);
        assert_eq!(std::fs::read(shim.path("seen-system.md")).expect("the CLI saw the protocol"), PROTOCOL.as_bytes());

        let folder = shim.work_folder();
        let name = folder.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_string();
        assert!(name.starts_with("snipa-cli-"), "unexpected work folder {}", folder.display());
        assert_ne!(folder.parent(), Some(shim.dir.path()), "the CLI runs in its own folder, not next to the tool");
        assert_removed(&folder).await;
    });
}

#[test]
fn cancel_ends_the_stream_within_200_ms_and_kills_the_whole_process_tree() {
    rt().block_on(async {
        let shim = Shim::new(&format!("{RECORD}{THEN_HANG}"));
        let lock = shim.path("lock.txt");
        let cancel = CancellationToken::new();
        let mut stream =
            shim.provider("").stream(colour_request(&square_png([0, 0, 255])), cancel.clone()).await.expect("starts");
        assert_eq!(stream.next().await, Some(Ok(StreamDelta::Text("Re".into()))));
        assert!(wait_until(Duration::from_secs(5), || lock.exists()).await, "the grandchild never started");
        assert!(std::fs::remove_file(&lock).is_err(), "the running grandchild holds its output file open");

        let cancelled_at = Instant::now();
        cancel.cancel();
        let mut tail = Vec::new();
        while let Some(item) = stream.next().await {
            tail.push(item);
        }
        let ended_after = cancelled_at.elapsed();
        assert_eq!(tail, [Err(ProviderError::Cancelled)]);
        assert!(ended_after < Duration::from_millis(200), "the stream took {ended_after:?} to end");

        // Only a dead `ping` lets go of the file: the kill reached the grandchild, not just cmd.exe.
        assert!(
            wait_until(Duration::from_secs(3), || std::fs::remove_file(&lock).is_ok()).await,
            "a process from the CLI's tree is still running"
        );
        let tree_dead_after = cancelled_at.elapsed();
        println!("stream ended {ended_after:?} after cancel; process tree gone within {tree_dead_after:?}");
        drop(stream);
        assert_removed(&shim.work_folder()).await;
    });
}

#[test]
fn dropping_the_stream_kills_the_cli_too() {
    rt().block_on(async {
        let shim = Shim::new(&format!("{RECORD}{THEN_HANG}"));
        let lock = shim.path("lock.txt");
        let mut stream = shim
            .provider("")
            .stream(colour_request(&square_png([0, 128, 0])), CancellationToken::new())
            .await
            .expect("starts");
        assert_eq!(stream.next().await, Some(Ok(StreamDelta::Text("Re".into()))));
        assert!(wait_until(Duration::from_secs(5), || lock.exists()).await, "the grandchild never started");
        drop(stream);
        assert!(
            wait_until(Duration::from_secs(3), || std::fs::remove_file(&lock).is_ok()).await,
            "a process from the CLI's tree outlived its stream"
        );
        assert_removed(&shim.work_folder()).await;
    });
}

#[test]
fn a_failing_cli_is_reported_with_its_own_words() {
    async fn failure(script: &str) -> Vec<Result<StreamDelta, ProviderError>> {
        let shim = Shim::new(script);
        let stream = shim
            .provider("")
            .stream(colour_request(&square_png([255, 0, 0])), CancellationToken::new())
            .await
            .expect("the script starts");
        stream.collect().await
    }

    rt().block_on(async {
        let signed_out = failure("@echo off\r\necho Not logged in. Please run /login 1>&2\r\nexit /b 1\r\n").await;
        assert_eq!(signed_out, [Err(ProviderError::Auth)]);

        let crashed = failure("@echo off\r\necho Unexpected token in config 1>&2\r\nexit /b 3\r\n").await;
        assert_eq!(
            crashed,
            [Err(ProviderError::Other("the claude CLI failed (exit code 3): Unexpected token in config".into()))]
        );

        let limited = failure(
            "@echo off\r\necho {\"type\":\"result\",\"subtype\":\"error_during_execution\",\"is_error\":true,\"result\":\"Claude usage limit reached\"}\r\n",
        )
        .await;
        assert_eq!(limited, [Err(ProviderError::RateLimited)]);

        let missing = cli_bridge::with_executable(CliTool::Claude, String::new(), PathBuf::from(r"C:\no\such\claude.exe"))
            .expect("construction does not touch the disk")
            .stream(colour_request(&square_png([255, 0, 0])), CancellationToken::new())
            .await;
        assert!(
            matches!(&missing, Err(ProviderError::Other(message)) if message.starts_with("could not start the claude CLI")),
            "a missing executable is an error, not a panic"
        );
    });
}

struct NoKeys;

impl KeySource for NoKeys {
    fn get(&self, _name: &str) -> Option<String> {
        None
    }
}

/// Live: one real request through the installed `claude` CLI, signed in with the user's own
/// subscription. Sends a generated red square and nothing else.
/// Run with: `cargo test --test ws3_cli -- --ignored --nocapture`.
#[test]
#[ignore = "needs the claude CLI installed and signed in; makes one real request"]
fn live_claude_cli_names_the_colour_of_a_square() {
    rt().block_on(async {
        let mut settings = ProvidersSettings::default();
        settings.cli_bridge.enabled = true;
        settings.cli_bridge.tool = CliTool::Claude;
        let router = Router::new(Arc::new(NoKeys), Endpoints::default());
        let provider = router
            .provider(ProviderId::CliBridge, &settings, &PrivacySettings::default())
            .expect("the claude CLI is on PATH");

        let started = Instant::now();
        let mut first_delta = None;
        let mut answer = String::new();
        let mut usage = None;
        let run = async {
            let mut stream = provider.stream(colour_request(&square_png([255, 0, 0])), CancellationToken::new()).await?;
            while let Some(item) = stream.next().await {
                match item? {
                    StreamDelta::Text(text) => {
                        first_delta.get_or_insert_with(|| started.elapsed());
                        answer.push_str(&text);
                    }
                    other => usage = Some(other),
                }
            }
            Ok::<(), ProviderError>(())
        };
        tokio::time::timeout(Duration::from_secs(120), run)
            .await
            .expect("the CLI answered within two minutes")
            .expect("the CLI answered without an error");
        let total = started.elapsed();
        println!(
            "claude CLI: first delta after {:?}, complete after {total:?}, answer {answer:?}, usage {usage:?}",
            first_delta.expect("at least one text delta")
        );
        assert!(answer.to_lowercase().contains("red"), "expected the colour red, got {answer:?}");
    });
}
