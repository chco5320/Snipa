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
