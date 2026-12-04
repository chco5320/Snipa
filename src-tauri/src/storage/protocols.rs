//! Markdown protocols (PRD §9.4): human-editable `.md` files in `<data>/protocols` with live
//! file watching and five built-in presets. Owner: WS-4.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{bail, Context};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;

use crate::ipc::ProtocolInfo;

/// Built-in preset file stems, default first.
pub const BUILTIN: [&str; 5] = ["fast-answer", "explain", "extract-table", "fix-error", "translate"];

const BUILTIN_TEXT: [&str; 5] = [
    include_str!("../../protocols/fast-answer.md"),
    include_str!("../../protocols/explain.md"),
    include_str!("../../protocols/extract-table.md"),
    include_str!("../../protocols/fix-error.md"),
    include_str!("../../protocols/translate.md"),
];

const MAX_NAME_LEN: usize = 64;
/// Quiet time after the last file event before `on_change` fires.
const DEBOUNCE: Duration = Duration::from_millis(200);
/// A steady stream of events (a sync tool rewriting the folder) still reports this often.
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_secs(1);

struct Inner {
    dir: PathBuf,
    /// Dropping a watcher closes its event channel, which ends its debounce thread.
    watchers: Mutex<Vec<RecommendedWatcher>>,
}

/// Cheap to clone.
#[derive(Clone)]
pub struct ProtocolStore {
    inner: Arc<Inner>,
}

impl ProtocolStore {
    /// Open `dir` (creating it) and write any missing built-in preset. Existing files are never
    /// overwritten, so user edits to presets survive upgrades.
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("create protocol folder {}", dir.display()))?;
        let store = Self { inner: Arc::new(Inner { dir: dir.to_path_buf(), watchers: Mutex::new(Vec::new()) }) };
        for (name, text) in BUILTIN.iter().zip(BUILTIN_TEXT) {
            let path = store.path_of(name);
            if !path.exists() {
                write_atomic(&path, text)?;
            }
        }
        Ok(store)
    }

    pub fn dir(&self) -> PathBuf {
        self.inner.dir.clone()
    }

    /// All `.md` files, built-ins first (in `BUILTIN` order) then the rest alphabetically.
    pub fn list(&self) -> Vec<ProtocolInfo> {
        let Ok(entries) = std::fs::read_dir(&self.inner.dir) else {
            return Vec::new();
        };
        let mut found: Vec<(usize, ProtocolInfo)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if !is_markdown(&path) || !path.is_file() {
                    return None;
                }
                // Files the API could not address by name (odd characters) are left out
                // rather than listed and then unreadable.
                let name = path.file_stem()?.to_str().filter(|stem| valid_name(stem))?.to_string();
                let rank = builtin_index(&name).unwrap_or(BUILTIN.len());
                let modified_at = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                let title = read_text(&path).as_deref().and_then(first_heading).unwrap_or_else(|| name.clone());
                Some((rank, ProtocolInfo { name, title, builtin: rank < BUILTIN.len(), modified_at }))
            })
            .collect();
        found.sort_by(|(rank_a, a), (rank_b, b)| {
            rank_a.cmp(rank_b).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name))
        });
        found.into_iter().map(|(_, info)| info).collect()
    }

    /// Protocol text by file stem. Unknown names fall back to `fast-answer`; if even that file
    /// is gone the embedded default text is returned, so a capture can always be dispatched.
    ///
    /// A file that is empty or only whitespace counts as missing: an editor caught mid-save
    /// must not turn into a capture sent with no instructions.
    pub fn read(&self, name: &str) -> String {
        self.read_named(name).or_else(|| self.read_named(BUILTIN[0])).unwrap_or_else(|| BUILTIN_TEXT[0].to_string())
    }

    /// Create or overwrite `<name>.md`. Names are restricted to `[A-Za-z0-9 _-]{1,64}`.
    pub fn write(&self, name: &str, content: &str) -> anyhow::Result<()> {
        check_name(name)?;
        write_atomic(&self.path_of(name), content)
    }

    /// Delete a protocol. Deleting a built-in restores its shipped text instead.
    pub fn delete(&self, name: &str) -> anyhow::Result<()> {
        check_name(name)?;
        if builtin_index(name).is_some() {
            return self.reset_builtin(name);
        }
        let path = self.path_of(name);
        std::fs::remove_file(&path).with_context(|| format!("delete protocol {name:?}"))
    }

    /// Restore one built-in preset to its shipped text.
    pub fn reset_builtin(&self, name: &str) -> anyhow::Result<()> {
        let Some(index) = builtin_index(name) else {
            bail!("{name:?} is not a built-in protocol");
        };
        write_atomic(&self.path_of(BUILTIN[index]), BUILTIN_TEXT[index])
    }

    /// Watch the folder; `on_change` fires (debounced ~200 ms) after any create / edit / delete,
    /// including edits made in an external editor. The watcher lives as long as the store.
    ///
    /// The folder itself is watched, not the individual files, so editors that save by writing
    /// a temporary file and renaming it over the original are seen like any other edit.
    pub fn watch(&self, on_change: Arc<dyn Fn() + Send + Sync>) -> anyhow::Result<()> {
        let (tx, rx) = mpsc::channel::<()>();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            // An error or a "rescan" notice means events may have been lost: report a change
            // and let the listener re-read the folder.
            let relevant = match &event {
                Ok(event) => event.need_rescan() || (!event.kind.is_access() && event.paths.iter().any(|p| is_markdown(p))),
                Err(_) => true,
            };
            if relevant {
                let _ = tx.send(());
            }
        })
        .context("create protocol folder watcher")?;
        watcher
            .watch(&self.inner.dir, RecursiveMode::NonRecursive)
            .with_context(|| format!("watch protocol folder {}", self.inner.dir.display()))?;

        std::thread::Builder::new()
            .name("snipa-protocol-watch".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let give_up = Instant::now() + MAX_DEBOUNCE_WAIT;
                    loop {
                        match rx.recv_timeout(DEBOUNCE) {
                            Ok(()) if Instant::now() < give_up => continue,
                            Ok(()) | Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    on_change();
                }
            })
            .context("start protocol watcher thread")?;
        self.inner.watchers.lock().push(watcher);
        Ok(())
    }

    fn path_of(&self, name: &str) -> PathBuf {
        self.inner.dir.join(format!("{name}.md"))
    }

    fn read_named(&self, name: &str) -> Option<String> {
        if !valid_name(name) {
            return None;
        }
        read_text(&self.path_of(name)).filter(|text| !text.trim().is_empty())
    }
}

/// Shipped text of a built-in preset.
pub fn builtin_text(name: &str) -> Option<&'static str> {
    builtin_index(name).map(|index| BUILTIN_TEXT[index])
}

/// Windows file names are case-insensitive, so `Fast-Answer.md` is still the default preset.
fn builtin_index(name: &str) -> Option<usize> {
    BUILTIN.iter().position(|builtin| builtin.eq_ignore_ascii_case(name))
}

/// `[A-Za-z0-9 _-]{1,64}`, minus the DOS device names Windows refuses to open as files. The
/// character set already rules out path separators, `..` and drive prefixes.
fn valid_name(name: &str) -> bool {
    const RESERVED: [&str; 4] = ["con", "prn", "aux", "nul"];
    let lower = name.to_ascii_lowercase();
    let device = RESERVED.contains(&lower.as_str())
        || (lower.len() == 4 && (lower.starts_with("com") || lower.starts_with("lpt")) && lower.ends_with(|c: char| c.is_ascii_digit()));
    (1..=MAX_NAME_LEN).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-'))
        && !device
}

fn check_name(name: &str) -> anyhow::Result<()> {
    if !valid_name(name) {
        bail!("invalid protocol name {name:?}: use 1 to {MAX_NAME_LEN} letters, digits, spaces, underscores or dashes");
    }
    Ok(())
}

fn is_markdown(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

/// File content as text: tolerant of a UTF-8 byte order mark (Notepad) and of stray bytes.
fn read_text(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// Text of the first ATX heading (`# Title`), if any.
fn first_heading(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix('#')?.trim_start_matches('#');
        // `#hashtag` is not a heading; `# Title` and `## Title ##` are.
        let title = rest.strip_prefix([' ', '\t'])?.trim().trim_end_matches('#').trim();
        (!title.is_empty()).then(|| title.to_string())
    })
}

/// Write through a temporary file and rename, so a capture that reads the protocol at the
/// same moment sees either the old text or the new text, never a truncated file.
fn write_atomic(path: &Path, content: &str) -> anyhow::Result<()> {
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("protocol.md");
    let temp = path.with_file_name(format!("{file_name}.{}.tmp", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let result = std::fs::write(&temp, content).and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.with_context(|| format!("write protocol {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn names(store: &ProtocolStore) -> Vec<String> {
        store.list().into_iter().map(|p| p.name).collect()
    }

    /// A callback that counts its calls and lets a test block until the next one (bounded).
    fn counter() -> (Arc<AtomicUsize>, mpsc::Receiver<()>, Arc<dyn Fn() + Send + Sync>) {
        let count = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let seen = count.clone();
        let callback: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            let _ = tx.lock().send(());
        });
        (count, rx, callback)
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn presets_are_created_on_first_open_and_listed_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nested").join("protocols");
        let store = ProtocolStore::open(&dir).unwrap();
        assert_eq!(store.dir(), dir);
        assert_eq!(names(&store), BUILTIN);
        for (info, name) in store.list().iter().zip(BUILTIN) {
            assert!(info.builtin);
            assert!(info.modified_at > 0);
            assert_eq!(std::fs::read_to_string(dir.join(format!("{name}.md"))).unwrap(), builtin_text(name).unwrap());
            assert_eq!(store.read(name), builtin_text(name).unwrap());
        }
        let titles: Vec<String> = store.list().into_iter().map(|p| p.title).collect();
        assert_eq!(titles, ["Fast answer", "Explain", "Extract table", "Fix error", "Translate"]);
        // No temporary files left behind by the atomic writes.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), BUILTIN.len());
    }

    #[test]
    fn shipped_presets_are_short_and_say_what_the_prd_requires() {
        for name in BUILTIN {
            let text = builtin_text(name).unwrap();
            assert!(text.starts_with("# "), "{name} starts with a title heading");
            assert!(!text.contains('\r'), "{name} is embedded with LF line endings");
            assert!(text.len() < 1500, "{name} is sent with every capture and must stay short ({} bytes)", text.len());
        }
        let fast = builtin_text("fast-answer").unwrap();
        assert!(fast.contains("1 to 3 lines") && fast.contains("at most 3") && fast.contains("No preamble"));
        assert!(fast.contains("say exactly what you cannot read instead of guessing"));
        assert!(builtin_text("extract-table").unwrap().contains("CSV"));
        assert!(builtin_text("fix-error").unwrap().contains("**Cause:**"));
        assert!(builtin_text("translate").unwrap().contains("into English"));
        assert_eq!(builtin_text("FAST-ANSWER"), builtin_text("fast-answer"));
        assert_eq!(builtin_text("nope"), None);
    }

    #[test]
    fn user_edits_survive_reopen_and_missing_presets_come_back() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(tmp.path()).unwrap();
        store.write("fast-answer", "# Mine\n\nAnswer in pirate speak.").unwrap();
        std::fs::remove_file(tmp.path().join("translate.md")).unwrap();
        drop(store);

        let store = ProtocolStore::open(tmp.path()).unwrap();
        assert_eq!(store.read("fast-answer"), "# Mine\n\nAnswer in pirate speak.");
        assert_eq!(store.list()[0].title, "Mine");
        assert!(store.list()[0].builtin);
        assert_eq!(store.read("translate"), builtin_text("translate").unwrap());
    }

    #[test]
    fn read_falls_back_to_fast_answer_then_to_the_embedded_text() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(tmp.path()).unwrap();
        store.write("fast-answer", "edited default").unwrap();
        assert_eq!(store.read("does-not-exist"), "edited default");
        assert_eq!(store.read("../fast-answer"), "edited default");
        assert_eq!(store.read(""), "edited default");

        // An empty file (an editor caught mid-save) is treated like a missing one.
        std::fs::write(tmp.path().join("blank.md"), " \r\n\t").unwrap();
        assert_eq!(store.read("blank"), "edited default");
        // Notepad's byte order mark is not part of the prompt.
        std::fs::write(tmp.path().join("bom.md"), b"\xEF\xBB\xBF# With BOM").unwrap();
        assert_eq!(store.read("bom"), "# With BOM");

        std::fs::remove_file(tmp.path().join("fast-answer.md")).unwrap();
        assert_eq!(store.read("does-not-exist"), builtin_text("fast-answer").unwrap());
        assert_eq!(store.read("fast-answer"), builtin_text("fast-answer").unwrap());
        std::fs::remove_dir_all(tmp.path()).unwrap();
        assert_eq!(store.read("explain"), builtin_text("fast-answer").unwrap());
        assert!(store.list().is_empty());
    }

    #[test]
    fn write_delete_and_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(tmp.path()).unwrap();
        store.write("Study mode", "# Quiz me\nAsk before answering.").unwrap();
        assert_eq!(store.read("Study mode"), "# Quiz me\nAsk before answering.");
        store.write("Study mode", "no heading here").unwrap();
        assert_eq!(store.read("Study mode"), "no heading here");
        let info = store.list().into_iter().find(|p| p.name == "Study mode").unwrap();
        assert_eq!((info.title.as_str(), info.builtin), ("Study mode", false));

        store.delete("Study mode").unwrap();
        assert!(!tmp.path().join("Study mode.md").exists());
        assert!(store.delete("Study mode").is_err(), "deleting a missing protocol is reported");

        // Deleting or resetting a built-in restores the shipped text.
        store.write("explain", "broken").unwrap();
        store.delete("explain").unwrap();
        assert_eq!(store.read("explain"), builtin_text("explain").unwrap());
        store.write("fix-error", "broken").unwrap();
        store.reset_builtin("fix-error").unwrap();
        assert_eq!(store.read("fix-error"), builtin_text("fix-error").unwrap());
        std::fs::remove_file(tmp.path().join("translate.md")).unwrap();
        store.reset_builtin("Translate").unwrap();
        assert!(tmp.path().join("translate.md").exists());
        assert!(store.reset_builtin("Study mode").is_err());
        assert_eq!(names(&store), BUILTIN);
    }

    #[test]
    fn names_are_validated() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(&tmp.path().join("protocols")).unwrap();
        let long = "a".repeat(MAX_NAME_LEN + 1);
        for bad in [
            "", "..", "../evil", "..\\evil", "a/b", "a\\b", "C:evil", "name.md", "tab\there", "new\nline", "ünïcode", "a*b", "what?",
            "nul", "CON", "com1", "LPT9", long.as_str(),
        ] {
            assert!(store.write(bad, "x").is_err(), "write must reject {bad:?}");
            assert!(store.delete(bad).is_err(), "delete must reject {bad:?}");
            assert_eq!(store.read(bad), builtin_text("fast-answer").unwrap(), "read must not resolve {bad:?}");
        }
        assert!(!tmp.path().join("evil.md").exists(), "nothing escaped the protocol folder");
        for good in ["a", "My Protocol_2-b", "COM10", "console", &"a".repeat(MAX_NAME_LEN)] {
            store.write(good, "ok").unwrap();
            assert_eq!(store.read(good), "ok");
        }
    }

    #[test]
    fn listing_order_and_file_filtering() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(tmp.path()).unwrap();
        store.write("zebra", "# Z").unwrap();
        store.write("Apple pie", "intro line\n\n## Second level title ##\nbody").unwrap();
        store.write("banana", "#not-a-heading\ntext").unwrap();
        std::fs::write(tmp.path().join("UPPER.MD"), "# Shouting").unwrap();
        std::fs::write(tmp.path().join("notes.txt"), "not a protocol").unwrap();
        std::fs::write(tmp.path().join("bad name!.md"), "unaddressable").unwrap();
        std::fs::create_dir(tmp.path().join("folder.md")).unwrap();

        let listed = store.list();
        let got: Vec<(&str, &str, bool)> = listed.iter().map(|p| (p.name.as_str(), p.title.as_str(), p.builtin)).collect();
        assert_eq!(
            got,
            [
                ("fast-answer", "Fast answer", true),
                ("explain", "Explain", true),
                ("extract-table", "Extract table", true),
                ("fix-error", "Fix error", true),
                ("translate", "Translate", true),
                ("Apple pie", "Second level title", false),
                ("banana", "banana", false),
                ("UPPER", "Shouting", false),
                ("zebra", "Z", false),
            ]
        );
    }

    #[test]
    fn watcher_fires_after_external_writes_and_debounces_bursts() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(tmp.path()).unwrap();
        let (count, fired, callback) = counter();
        store.watch(callback).unwrap();

        // An external editor saving in place, several writes in quick succession.
        let started = Instant::now();
        for n in 0..5 {
            std::fs::write(tmp.path().join("explain.md"), format!("# Explain v{n}")).unwrap();
        }
        fired.recv_timeout(WAIT).expect("watcher did not report an external write");
        assert!(started.elapsed() >= DEBOUNCE, "the callback waits for the folder to go quiet");
        assert_eq!(store.read("explain"), "# Explain v4");
        assert!(fired.recv_timeout(Duration::from_millis(600)).is_err(), "a burst of writes is one notification");
        assert_eq!(count.load(Ordering::SeqCst), 1);

        // Files that are not protocols do not wake the listener.
        std::fs::write(tmp.path().join("scratch.tmp"), "x").unwrap();
        assert!(fired.recv_timeout(Duration::from_millis(600)).is_err());

        // Create, and delete, through the store and from outside.
        store.write("custom", "# Custom").unwrap();
        fired.recv_timeout(WAIT).expect("no notification for a new protocol");
        std::fs::remove_file(tmp.path().join("custom.md")).unwrap();
        fired.recv_timeout(WAIT).expect("no notification for a deleted protocol");
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn watcher_survives_rename_replace_saves() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(tmp.path()).unwrap();
        let (_count, fired, callback) = counter();
        store.watch(callback).unwrap();
        let target = tmp.path().join("fast-answer.md");

        // Editors such as Vim and VS Code write a sibling file and rename it over the original,
        // which replaces the file the watcher first saw. Do it repeatedly.
        for round in 0..3 {
            let swap = tmp.path().join(format!(".fast-answer.md.swp{round}"));
            std::fs::write(&swap, format!("# Saved {round}")).unwrap();
            std::fs::rename(&swap, &target).unwrap();
            fired.recv_timeout(WAIT).unwrap_or_else(|_| panic!("no notification for rename-replace save {round}"));
            assert_eq!(store.read("fast-answer"), format!("# Saved {round}"));
        }

        // Backup-style save: move the original away, then write a fresh file under its name.
        std::fs::rename(&target, tmp.path().join("fast-answer.md~")).unwrap();
        std::fs::write(&target, "# After backup").unwrap();
        fired.recv_timeout(WAIT).expect("no notification for a backup-then-write save");
        assert_eq!(store.read("fast-answer"), "# After backup");
    }

    #[test]
    fn watcher_stops_with_the_store_and_several_can_coexist() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProtocolStore::open(tmp.path()).unwrap();
        let (first_count, first, first_cb) = counter();
        let (second_count, second, second_cb) = counter();
        store.watch(first_cb).unwrap();
        store.clone().watch(second_cb).unwrap();
        store.write("explain", "changed").unwrap();
        first.recv_timeout(WAIT).unwrap();
        second.recv_timeout(WAIT).unwrap();

        drop(store);
        std::fs::write(tmp.path().join("explain.md"), "after the store is gone").unwrap();
        assert!(first.recv_timeout(Duration::from_millis(700)).is_err());
        assert_eq!((first_count.load(Ordering::SeqCst), second_count.load(Ordering::SeqCst)), (1, 1));
    }
}
