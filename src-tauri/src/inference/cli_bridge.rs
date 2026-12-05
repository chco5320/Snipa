//! Optional CLI bridge (`claude -p`, `gemini`): subscription auth without API keys. Images are
//! written to a temp folder and referenced by path; stdout is streamed. Owner: WS-3.
//!
//! Each request runs the CLI once, headless, in a private working folder that holds the
//! protocol and the images. The prompt goes in on stdin and the answer comes back as the
//! CLI's JSON-lines stream, so text arrives token by token. The child lives in a Windows job
//! object: cancelling (or dropping the stream) kills the whole process tree, including the
//! `node` behind an npm `.cmd` shim, and the folder is removed afterwards.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};

use super::{
    normalized_turns, CancellationToken, ChatRole, DeltaStream, InferenceProvider, InferenceRequest, Media,
    ProviderError, StreamDelta, VIDEO_UNSUPPORTED_NOTE,
};
use crate::ipc::CliTool;

type Item = Result<StreamDelta, ProviderError>;

/// `CREATE_NO_WINDOW`: a console child of a GUI app must not flash a terminal.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Extensions `CreateProcess` (directly, or through `cmd.exe` for scripts) can launch.
const LAUNCHABLE: [&str; 4] = ["com", "exe", "bat", "cmd"];
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";
/// How much of the CLI's stderr / stray stdout is kept for an error message.
const DIAGNOSTIC_TAIL: usize = 600;
/// After the CLI reports its result it should exit by itself; if it lingers, it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(3);
const STDERR_GRACE: Duration = Duration::from_millis(500);
const SYSTEM_FILE: &str = "system.md";

/// The executable name of a CLI tool.
pub fn command_name(tool: CliTool) -> &'static str {
    match tool {
        CliTool::Claude => "claude",
        CliTool::Gemini => "gemini",
    }
}

pub fn new(tool: CliTool, model: String) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    let name = command_name(tool);
    let executable =
        resolve_executable(name).ok_or_else(|| ProviderError::Other(format!("The {name} command was not found on PATH")))?;
    with_executable(tool, model, executable)
}

/// [`new`] with the executable given instead of looked up on PATH.
pub fn with_executable(
    tool: CliTool,
    model: String,
    executable: PathBuf,
) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    let model = model.trim().to_string();
    // The model travels as a command-line argument, possibly through `cmd.exe` for a `.cmd`
    // shim, so it is held to the characters model ids are made of.
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '/' | '[' | ']');
    if !model.chars().all(safe) {
        return Err(ProviderError::Other("the CLI model name contains unsupported characters".into()));
    }
    Ok(Arc::new(CliProvider { tool, model, executable }))
}

/// Is the CLI executable on PATH?
pub fn available(tool: CliTool) -> bool {
    resolve_executable(command_name(tool)).is_some()
}

/// Find `name` the way the Windows shell does: each PATH folder in order, each PATHEXT
/// extension in order. npm installs a CLI as an extensionless shell script next to a `.cmd`
/// shim; only the launchable one is returned.
pub fn resolve_executable(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let pathext = std::env::var("PATHEXT").ok();
    resolve_in(name, &path, pathext.as_deref())
}

pub(crate) fn resolve_in(name: &str, path: &OsStr, pathext: Option<&str>) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\', ':']) {
        return None;
    }
    let extensions = |list: &str| -> Vec<String> {
        list.split(';')
            .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| LAUNCHABLE.contains(&ext.as_str()))
            .collect()
    };
    let mut exts = extensions(pathext.unwrap_or(DEFAULT_PATHEXT));
    if exts.is_empty() {
        exts = extensions(DEFAULT_PATHEXT);
    }
    let already_has_ext = Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| LAUNCHABLE.contains(&ext.to_ascii_lowercase().as_str()));
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if already_has_ext {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
            continue;
        }
        for ext in &exts {
            let candidate = dir.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// What one run needs on disk and on stdin.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Prepared {
    /// Sent on stdin. Images are referenced as `@image-N.ext`, relative to the work folder.
    pub prompt: String,
    /// The protocol, written to `system.md` for CLIs that take a system prompt file.
    pub system: String,
    pub images: Vec<(String, Arc<Vec<u8>>)>,
}

fn image_extension(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        _ => "png",
    }
}

/// Both CLIs expand `@path` into a file attachment. Only the references this module writes
/// may do that: an `@` that starts a word in transcript text (typed by the user, or echoed
/// from an earlier answer) is detached from what follows so it cannot pull in a local file.
fn defuse_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut at_word_start = true;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '@' && at_word_start && chars.peek().is_some_and(|next| !next.is_whitespace()) {
            out.push(' ');
        }
        at_word_start = c.is_whitespace();
    }
    out
}

/// Flatten the transcript into one prompt and collect the images to write next to it.
pub(crate) fn prepare(tool: CliTool, req: &InferenceRequest) -> Result<Prepared, ProviderError> {
    let turns = normalized_turns(&req.turns);
    let Some(last_user) = turns.iter().rposition(|turn| turn.role == ChatRole::User) else {
        return Err(ProviderError::Other("the request has no user message".into()));
    };
    let mut images: Vec<(String, Arc<Vec<u8>>)> = Vec::new();
    // (role, text, attachment references) per turn.
    let mut rendered: Vec<(ChatRole, String, Vec<String>)> = Vec::with_capacity(turns.len());
    for turn in &turns {
        let mut text = defuse_mentions(turn.text.trim());
        let mut references = Vec::new();
        if turn.role == ChatRole::User {
            for media in &turn.media {
                match media {
                    Media::Image { mime, data } => {
                        let name = format!("image-{}.{}", images.len() + 1, image_extension(mime));
                        references.push(format!("@{name}"));
                        images.push((name, data.clone()));
                    }
                    Media::Video { .. } => {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(VIDEO_UNSUPPORTED_NOTE);
                    }
                }
            }
        }
        rendered.push((turn.role, text, references));
    }

    let mut prompt = String::new();
    let system = req.system.trim().to_string();
    if tool == CliTool::Gemini && !system.is_empty() {
        // The Gemini CLI has no system prompt flag: the protocol leads the prompt instead.
        prompt.push_str(&defuse_mentions(&system));
        prompt.push_str("\n\n---\n\n");
    }
    if last_user > 0 {
        prompt.push_str("This is a conversation in progress. Earlier turns:\n\n");
        for (role, text, references) in &rendered[..last_user] {
            prompt.push_str(if *role == ChatRole::User { "User:" } else { "Assistant:" });
            if !text.is_empty() {
                prompt.push(' ');
                prompt.push_str(text);
            }
            // One reference per line: nothing may touch the file name.
            for reference in references {
                prompt.push('\n');
                prompt.push_str(reference);
            }
            prompt.push_str("\n\n");
        }
        prompt.push_str("Answer the user's latest message:\n\n");
    }
    let (_, text, references) = &rendered[last_user];
    if text.is_empty() {
        prompt.push_str("Answer about the attached capture as your instructions describe.");
    } else {
        prompt.push_str(text);
    }
    for reference in references {
        prompt.push('\n');
        prompt.push_str(reference);
    }
    prompt.push('\n');
    Ok(Prepared { prompt, system, images })
}

/// Command-line arguments for one headless run. Every value is a plain token: the prompt
/// travels on stdin and the protocol in a file, so nothing needs shell quoting.
pub(crate) fn arguments(tool: CliTool, model: &str, has_system: bool) -> Vec<String> {
    let mut args: Vec<String> = match tool {
        CliTool::Claude => {
            let mut args = vec![
                "-p",
                // JSON lines with partial messages is the only mode that streams tokens.
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--verbose",
                // No tools: the images are attached by the `@` references, and a snip answer
                // must never run commands or read other files.
                "--tools",
                "",
                "--no-session-persistence",
                // Skip the user's CLAUDE.md, hooks, plugins and MCP servers: faster start, and
                // the protocol alone shapes the answer. Sign-in is unaffected.
                "--safe-mode",
                "--effort",
                "low",
            ];
            if has_system {
                args.extend(["--system-prompt-file", SYSTEM_FILE]);
            }
            args
        }
        CliTool::Gemini => vec!["--output-format", "stream-json"],
    }
    .into_iter()
    .map(str::to_string)
    .collect();
    if !model.is_empty() {
        args.push(if tool == CliTool::Claude { "--model" } else { "-m" }.to_string());
        args.push(model.to_string());
    }
    args
}

/// Turn the CLI's own failure text into the closest `ProviderError`.
fn classify(message: &str) -> ProviderError {
    let lower = message.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if has(&["/login", "not logged in", "invalid api key", "authentication", "unauthorized", "please log in"]) {
        ProviderError::Auth
    } else if has(&["rate limit", "usage limit", "quota", "too many requests"]) {
        ProviderError::RateLimited
    } else {
        ProviderError::Other(tail(message.trim(), DIAGNOSTIC_TAIL))
    }
}

fn tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    text.chars().skip(count - max_chars).collect()
}

/// Maps a CLI's JSON-lines output to deltas.
///
/// Claude (`--output-format stream-json --include-partial-messages`): `stream_event` lines
/// wrap raw Messages API events, `assistant` lines repeat each finished message, and one
/// `result` line ends the run. Gemini (`--output-format stream-json`): `message` lines carry
/// assistant chunks, `error` lines are non-fatal, and `result` ends the run.
#[derive(Clone)]
pub(crate) struct CliParser {
    tool: CliTool,
    /// Text deltas were seen for the message in progress, so its `assistant` recap is a repeat.
    partial_text: bool,
    emitted_text: bool,
    finished: bool,
    /// Stdout that was not JSON (a crash message, an old CLI's plain output).
    noise: String,
    last_warning: Option<String>,
}

impl CliParser {
    pub(crate) fn new(tool: CliTool) -> Self {
        Self { tool, partial_text: false, emitted_text: false, finished: false, noise: String::new(), last_warning: None }
    }

    fn text(&mut self, text: &str, out: &mut Vec<Item>) {
        if !text.is_empty() {
            self.emitted_text = true;
            out.push(Ok(StreamDelta::Text(text.to_string())));
        }
    }

    /// Handle one stdout line. Returns `true` once the CLI has reported its final result.
    pub(crate) fn on_line(&mut self, line: &str, out: &mut Vec<Item>) -> bool {
        let line = line.trim();
        if line.is_empty() || self.finished {
            return self.finished;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            self.noise.push_str(line);
            self.noise.push('\n');
            self.noise = tail(&self.noise, DIAGNOSTIC_TAIL);
            return false;
        };
        match self.tool {
            CliTool::Claude => self.on_claude(&event, out),
            CliTool::Gemini => self.on_gemini(&event, out),
        }
        self.finished
    }

    fn on_claude(&mut self, event: &Value, out: &mut Vec<Item>) {
        match event["type"].as_str() {
            Some("stream_event") => {
                let inner = &event["event"];
                match inner["type"].as_str() {
                    Some("content_block_delta") if inner["delta"]["type"] == "text_delta" => {
                        self.partial_text = true;
                        self.text(inner["delta"]["text"].as_str().unwrap_or_default(), out);
                    }
                    Some("message_delta") if inner["delta"]["stop_reason"] == "refusal" => {
                        let explanation = inner["delta"]["stop_details"]["explanation"]
                            .as_str()
                            .filter(|e| !e.trim().is_empty())
                            .unwrap_or("no explanation was given");
                        out.push(Err(ProviderError::Refused(explanation.to_string())));
                    }
                    _ => {}
                }
            }
            Some("assistant") => {
                // Without partial messages (an older CLI) this recap is the only text there is.
                if !std::mem::take(&mut self.partial_text) {
                    if let Some(blocks) = event["message"]["content"].as_array() {
                        for block in blocks.iter().filter(|block| block["type"] == "text") {
                            self.text(block["text"].as_str().unwrap_or_default(), out);
                        }
                    }
                }
            }
            Some("result") => {
                self.finished = true;
                let result = event["result"].as_str().unwrap_or_default();
                if event["is_error"] == true {
                    let message = if result.trim().is_empty() {
                        format!("the claude CLI failed ({})", event["subtype"].as_str().unwrap_or("error"))
                    } else {
                        result.to_string()
                    };
                    out.push(Err(classify(&message)));
                    return;
                }
                if !self.emitted_text {
                    self.text(result, out);
                }
                let usage = &event["usage"];
                if usage.is_object() {
                    let count = |name: &str| usage[name].as_u64().unwrap_or(0);
                    let cached = count("cache_read_input_tokens");
                    out.push(Ok(StreamDelta::Usage {
                        input_tokens: count("input_tokens") + count("cache_creation_input_tokens") + cached,
                        output_tokens: count("output_tokens"),
                        cached_input_tokens: cached,
                    }));
                }
            }
            _ => {}
        }
    }

    fn on_gemini(&mut self, event: &Value, out: &mut Vec<Item>) {
        match event["type"].as_str() {
            Some("message") if event["role"] == "assistant" => {
                let content = event["content"].as_str().unwrap_or_default();
                // A non-delta message repeats text that already arrived as chunks.
                if event["delta"] == true || !self.emitted_text {
                    self.text(content, out);
                }
            }
            Some("error") => {
                let message = event["message"].as_str().or_else(|| event["error"]["message"].as_str());
                self.last_warning = message.map(str::to_string);
            }
            Some("result") => {
                self.finished = true;
                let failed = event["status"].as_str().is_some_and(|status| status != "success") || event["error"].is_object();
                if failed {
                    let message = event["error"]["message"]
                        .as_str()
                        .map(str::to_string)
                        .or_else(|| self.last_warning.clone())
                        .unwrap_or_else(|| "the gemini CLI reported an error".to_string());
                    out.push(Err(classify(&message)));
                    return;
                }
                let stats = &event["stats"];
                let count = |names: &[&str]| names.iter().find_map(|name| stats[*name].as_u64());
                let input = count(&["input_tokens", "prompt_tokens", "input"]);
                let output = count(&["output_tokens", "candidates_tokens", "output"]);
                if input.is_some() || output.is_some() {
                    out.push(Ok(StreamDelta::Usage {
                        input_tokens: input.unwrap_or(0),
                        output_tokens: output.unwrap_or(0),
                        cached_input_tokens: count(&["cached", "cached_tokens"]).unwrap_or(0),
                    }));
                }
            }
            _ => {}
        }
    }

    /// The process ended. If it never reported a result, a non-zero exit is an error.
    pub(crate) fn on_exit(&mut self, exit_code: Option<i32>, stderr: &str, out: &mut Vec<Item>) {
        if self.finished || exit_code == Some(0) {
            return;
        }
        let name = command_name(self.tool);
        let detail = [stderr.trim(), self.noise.trim(), self.last_warning.as_deref().unwrap_or("").trim()]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or("");
        let status = match exit_code {
            Some(code) => format!("exit code {code}"),
            None => "no exit code".to_string(),
        };
        out.push(Err(if detail.is_empty() {
            ProviderError::Other(format!("the {name} CLI stopped without an answer ({status})"))
        } else {
            match classify(detail) {
                ProviderError::Other(detail) => ProviderError::Other(format!("the {name} CLI failed ({status}): {detail}")),
                specific => specific,
            }
        }));
    }
}

/// The private folder a run works in. Removed when the run is over.
struct WorkDir {
    path: PathBuf,
}

impl WorkDir {
    fn create() -> Result<Self, ProviderError> {
        // The user's temp folder is readable by that user only; the random name keeps
        // parallel runs (Capture All) apart.
        let path = std::env::temp_dir().join(format!("snipa-cli-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path)
            .map_err(|e| ProviderError::Other(format!("could not create a temp folder for the CLI: {e}")))?;
        Ok(Self { path })
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), ProviderError> {
        std::fs::write(self.path.join(name), bytes)
            .map_err(|e| ProviderError::Other(format!("could not write a temp file for the CLI: {e}")))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.path);
        if std::fs::remove_dir_all(&path).is_ok() || !path.exists() {
            return;
        }
        // A process that was just killed can hold the folder for a moment: keep trying off
        // the async threads.
        std::thread::spawn(move || {
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(100));
                if std::fs::remove_dir_all(&path).is_ok() || !path.exists() {
                    return;
                }
            }
        });
    }
}

/// A Windows job object that owns the CLI process tree. The `windows` crate is built without
/// the JobObjects feature, so the five calls are declared here.
mod job {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, length: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    /// Owns the job handle. Closing it kills whatever is still inside.
    pub(super) struct Job(isize);

    impl Job {
        /// A job that kills its processes when closed, with `process` (a process handle)
        /// already inside. Processes it starts from now on join the job automatically.
        pub(super) fn containing(process: *mut c_void) -> Option<Self> {
            // SAFETY: plain Win32 calls on handles this function owns or was lent; the limits
            // struct is a correctly sized `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let job = Job(handle as isize);
                let mut limits = ExtendedLimits::default();
                limits.basic.limit_flags = LIMIT_KILL_ON_JOB_CLOSE;
                let configured = SetInformationJobObject(
                    handle,
                    EXTENDED_LIMIT_INFORMATION,
                    (&limits as *const ExtendedLimits).cast(),
                    std::mem::size_of::<ExtendedLimits>() as u32,
                );
                (configured != 0 && AssignProcessToJobObject(handle, process) != 0).then_some(job)
            }
        }

        pub(super) fn terminate(&self) {
            // SAFETY: the handle is valid until `drop`.
            unsafe {
                TerminateJobObject(self.0 as *mut c_void, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle came from `CreateJobObjectW` and is closed exactly once.
            unsafe {
                CloseHandle(self.0 as *mut c_void);
            }
        }
    }
}

/// Everything one run owns. Field order is the teardown order: the process tree dies before
/// the folder it is running in is removed.
struct Run {
    stdout: Option<BufReader<ChildStdout>>,
    child: Child,
    job: Option<job::Job>,
    stderr: Arc<Mutex<String>>,
    stderr_reader: Option<tokio::task::JoinHandle<()>>,
    parser: CliParser,
    cancel: CancellationToken,
    pending: VecDeque<Item>,
    line: Vec<u8>,
    _workdir: WorkDir,
}

impl Run {
    fn kill(&mut self) {
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.child.start_kill();
        self.stdout = None;
    }

    async fn finish(&mut self) {
        self.stdout = None;
        let exit_code = match tokio::time::timeout(EXIT_GRACE, self.child.wait()).await {
            Ok(Ok(status)) => status.code(),
            _ => {
                self.kill();
                None
            }
        };
        if !self.parser.finished && exit_code != Some(0) {
            // The failure text is on stderr; let its reader catch up with the exit. A
            // grandchild can keep the pipe open, hence the limit.
            if let Some(reader) = self.stderr_reader.take() {
                let _ = tokio::time::timeout(STDERR_GRACE, reader).await;
            }
        }
        let stderr = self.stderr.lock().clone();
        let mut out = Vec::new();
        self.parser.on_exit(exit_code, &stderr, &mut out);
        self.pending.extend(out);
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.kill();
    }
}

struct CliProvider {
    tool: CliTool,
    model: String,
    executable: PathBuf,
}

#[async_trait]
impl InferenceProvider for CliProvider {
    fn id(&self) -> &'static str {
        "cli_bridge"
    }

    fn supports_video(&self) -> bool {
        false
    }

    async fn stream(&self, req: InferenceRequest, cancel: CancellationToken) -> Result<DeltaStream, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let name = command_name(self.tool);
        let prepared = prepare(self.tool, &req)?;
        let workdir = WorkDir::create()?;
        for (file, bytes) in &prepared.images {
            workdir.write(file, bytes)?;
        }
        let has_system = self.tool == CliTool::Claude && !prepared.system.is_empty();
        if has_system {
            workdir.write(SYSTEM_FILE, prepared.system.as_bytes())?;
        }

        let mut command = Command::new(&self.executable);
        command
            .args(arguments(self.tool, &self.model, has_system))
            .current_dir(&workdir.path)
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .creation_flags(CREATE_NO_WINDOW);
        let mut child =
            command.spawn().map_err(|e| ProviderError::Other(format!("could not start the {name} CLI: {e}")))?;
        let job = child.raw_handle().and_then(|handle| job::Job::containing(handle.cast()));

        if let Some(mut stdin) = child.stdin.take() {
            let prompt = prepared.prompt.into_bytes();
            tokio::spawn(async move {
                // Closing stdin is what tells the CLI the prompt is complete.
                let _ = stdin.write_all(&prompt).await;
                let _ = stdin.shutdown().await;
            });
        }
        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_reader = child.stderr.take().map(|mut pipe| {
            let sink = stderr.clone();
            tokio::spawn(async move {
                let mut buffer = [0u8; 2048];
                while let Ok(read) = pipe.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                    let mut text = sink.lock();
                    text.push_str(&String::from_utf8_lossy(&buffer[..read]));
                    *text = tail(&text, DIAGNOSTIC_TAIL);
                }
            })
        });
        let stdout = child
            .stdout
            .take()
            .map(BufReader::new)
            .ok_or_else(|| ProviderError::Other(format!("could not read the {name} CLI's output")))?;

        let run = Run {
            stdout: Some(stdout),
            child,
            job,
            stderr,
            stderr_reader,
            parser: CliParser::new(self.tool),
            cancel,
            pending: VecDeque::new(),
            line: Vec::new(),
            _workdir: workdir,
        };
        Ok(Box::pin(futures::stream::unfold(run, |mut run| async move {
            loop {
                if let Some(item) = run.pending.pop_front() {
                    if item.is_err() {
                        run.pending.clear();
                        run.kill();
                    }
                    return Some((item, run));
                }
                let finished = run.parser.finished;
                let stdout = run.stdout.as_mut()?;
                run.line.clear();
                let read = tokio::select! {
                    biased;
                    _ = run.cancel.cancelled() => {
                        run.kill();
                        run.pending.push_back(Err(ProviderError::Cancelled));
                        continue;
                    }
                    read = async {
                        let next = stdout.read_until(b'\n', &mut run.line);
                        if finished {
                            // The answer is complete; only waiting for the CLI to exit.
                            tokio::time::timeout(EXIT_GRACE, next).await.unwrap_or(Ok(0))
                        } else {
                            next.await
                        }
                    } => read,
                };
                match read {
                    Ok(0) => run.finish().await,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&run.line).into_owned();
                        let mut out = Vec::new();
                        run.parser.on_line(&line, &mut out);
                        run.pending.extend(out);
                    }
                    Err(error) => {
                        run.pending.push_back(Err(ProviderError::Other(format!("could not read the CLI's output: {error}"))));
                    }
                }
            }
        })))
    }
}
