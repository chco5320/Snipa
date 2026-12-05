//! Per-folder capture actions configured by `<folder>/snipa.md` (`docs/specs/folder-actions.md`).
//!
//! Each capture into a configured folder writes at most one new file (`snip-NNNN.png` or
//! `snip-NNNN.md`), caching parsed `snipa.md` files by modification time so external edits take
//! effect on the next capture.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::SecondsFormat;
use once_cell::sync::Lazy;
use parking_lot::Mutex;

use crate::ipc::{FolderActions, FolderConfig, FolderConfigDoc};

pub const CONFIG_FILE: &str = "snipa.md";
pub const MAX_BODY_CHARS: usize = 8_000;
pub const DEFAULT_BODY: &str = "<!-- Snipa folder settings. Edit in Snipa > Settings > Folders or here. Agents may read this file. -->\n";
const MAX_NUMBER_ATTEMPTS: u32 = 10_000;

/// Parsed `snipa.md` configuration paired with its Markdown context body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedFolderConfig {
    pub config: FolderConfig,
    pub body: String,
}

/// Output produced by writing a single Window capture into a configured folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureResult {
    pub path: PathBuf,
    pub is_markdown: bool,
}

#[derive(Clone)]
struct CachedConfig {
    modified: Option<SystemTime>,
    len: u64,
    loaded: Option<LoadedFolderConfig>,
}

static CONFIG_CACHE: Lazy<Mutex<HashMap<PathBuf, CachedConfig>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Load and parse `<dir>/snipa.md`, cached by `(mtime, byte_len)`.
///
/// Missing or malformed files return `None` (legacy behavior, never overwritten silently).
pub fn load(dir: &Path) -> Option<LoadedFolderConfig> {
    let path = dir.join(CONFIG_FILE);
    let meta = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        _ => {
            CONFIG_CACHE.lock().remove(&path);
            return None;
        }
    };
    let modified = meta.modified().ok();
    let len = meta.len();
    if modified.is_some() {
        if let Some(cached) = CONFIG_CACHE.lock().get(&path) {
            if cached.modified == modified && cached.len == len {
                return cached.loaded.clone();
            }
        }
    }
    let loaded = match std::fs::read_to_string(&path) {
        Ok(raw) => match parse_snipa_md(&raw) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                tracing::warn!(path = %path.display(), "ignoring malformed {CONFIG_FILE}: {err}");
                None
            }
        },
        Err(err) => {
            tracing::warn!(path = %path.display(), "failed reading {CONFIG_FILE}: {err}");
            None
        }
    };
    if modified.is_some() {
        CONFIG_CACHE.lock().insert(path, CachedConfig { modified, len, loaded: loaded.clone() });
    }
    loaded
}

/// Read `<dir>/snipa.md` directly from disk for the Settings UI and MCP read tools.
pub fn read_doc(dir: &Path) -> FolderConfigDoc {
    let dir_str = dir.to_string_lossy().into_owned();
    let path = dir.join(CONFIG_FILE);
    let meta = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            return FolderConfigDoc {
                path: dir_str,
                exists: true,
                config: FolderConfig::default(),
                body: String::new(),
                error: Some(format!("{CONFIG_FILE} is not a regular file")),
                modified_at: 0,
            };
        }
        Err(_) => {
            return FolderConfigDoc {
                path: dir_str,
                exists: false,
                config: FolderConfig::default(),
                body: String::new(),
                error: None,
                modified_at: 0,
            };
        }
    };
    let modified_at = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) => {
            return FolderConfigDoc {
                path: dir_str,
                exists: true,
                config: FolderConfig::default(),
                body: String::new(),
                error: Some(format!("Could not read {CONFIG_FILE}: {err}")),
                modified_at,
            };
        }
    };
    match parse_snipa_md(&raw) {
        Ok(parsed) => FolderConfigDoc {
            path: dir_str,
            exists: true,
            config: parsed.config,
            body: parsed.body,
            error: None,
            modified_at,
        },
        Err(err) => FolderConfigDoc {
            path: dir_str,
            exists: true,
            config: FolderConfig::default(),
            body: raw,
            error: Some(err),
            modified_at,
        },
    }
}

/// Create `<dir>/snipa.md` with default settings (`snip: true`) and the starter HTML comment if
/// it does not exist yet. Existing files are never overwritten.
pub fn create(dir: &Path) -> anyhow::Result<FolderConfigDoc> {
    if dir.exists() && !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("create folder {}", dir.display()))?;
    let path = dir.join(CONFIG_FILE);
    if path.exists() {
        let doc = read_doc(dir);
        if let Some(err) = &doc.error {
            bail!("Existing {CONFIG_FILE} has invalid frontmatter: {err}");
        }
        return Ok(doc);
    }
    let config = FolderConfig {
        actions: FolderActions { snip: true, text: false, redact: false },
        ai: false,
    };
    let rendered = render_snipa_md(None, config, DEFAULT_BODY)?;
    write_atomic(&path, rendered.as_bytes())?;
    CONFIG_CACHE.lock().remove(&path);
    Ok(read_doc(dir))
}

/// Save `<dir>/snipa.md` atomically, preserving unknown frontmatter keys and the exact body.
/// Refuses to overwrite an existing file whose frontmatter cannot be parsed.
pub fn save(dir: &Path, config: FolderConfig, body: &str) -> anyhow::Result<FolderConfigDoc> {
    let char_count = body.chars().count();
    if char_count > MAX_BODY_CHARS {
        bail!("Folder context is too long ({char_count} characters; maximum is {MAX_BODY_CHARS}).");
    }
    if dir.exists() && !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("create folder {}", dir.display()))?;
    let path = dir.join(CONFIG_FILE);
    let existing = match std::fs::read_to_string(&path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let rendered = render_snipa_md(existing.as_deref(), config, body)?;
    write_atomic(&path, rendered.as_bytes())?;
    CONFIG_CACHE.lock().remove(&path);
    Ok(read_doc(dir))
}

/// Next available capture number in `dir` (`max(snip-NNNN.{png,md}) + 1`, starting at 1).
pub fn next_number(dir: &Path) -> u32 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 1;
    };
    let mut max_n = 0u32;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(n) = parse_capture_number(name) {
            max_n = max_n.max(n);
        }
    }
    max_n.saturating_add(1)
}

fn parse_capture_number(file_name: &str) -> Option<u32> {
    let rest = file_name.strip_prefix("snip-")?;
    let (digits, ext) = rest.split_once('.')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !(ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("md")) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn claim_file(dir: &Path, ext: &str) -> anyhow::Result<(PathBuf, std::fs::File)> {
    let mut n = next_number(dir);
    let other_ext = if ext == "png" { "md" } else { "png" };
    for _ in 0..MAX_NUMBER_ATTEMPTS {
        let other = dir.join(format!("snip-{n:04}.{other_ext}"));
        if other.exists() {
            n = n.saturating_add(1);
            continue;
        }
        let candidate = dir.join(format!("snip-{n:04}.{ext}"));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                n = n.saturating_add(1);
            }
            Err(e) => return Err(e).with_context(|| format!("create {}", candidate.display())),
        }
    }
    bail!("could not claim a free capture file name in {}", dir.display())
}

/// Write the single capture artifact (`snip-NNNN.png` or `snip-NNNN.md`) per the §4 matrix.
pub fn write_capture(
    dir: &Path,
    config: FolderConfig,
    png_bytes: &[u8],
    ocr_text: Option<&str>,
    window_id: u8,
    model: Option<&str>,
) -> anyhow::Result<CaptureResult> {
    if !config.is_active() {
        bail!("cannot write capture when all folder actions and AI are off");
    }
    std::fs::create_dir_all(dir).with_context(|| format!("create capture folder {}", dir.display()))?;

    let is_markdown = config.actions.text || config.ai;
    let wants_image = config.actions.snip || config.actions.redact || (!config.actions.text && config.ai);

    if !is_markdown {
        let (path, mut file) = claim_file(dir, "png")?;
        if let Err(e) = file.write_all(png_bytes).and_then(|()| file.flush()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(e).with_context(|| format!("write {}", path.display()));
        }
        return Ok(CaptureResult { path, is_markdown: false });
    }

    let captured = chrono::Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let mut actions = Vec::new();
    if config.actions.snip {
        actions.push("snip");
    }
    if config.actions.text {
        actions.push("text");
    }
    if config.actions.redact {
        actions.push("redact");
    }
    if config.ai {
        actions.push("ai");
    }

    let mut md = String::new();
    md.push_str("---\n");
    md.push_str(&format!("captured: {captured}\n"));
    md.push_str(&format!("window: {window_id}\n"));
    md.push_str(&format!("actions: [{}]\n", actions.join(", ")));
    if config.ai {
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
            md.push_str(&format!("model: {m}\n"));
        }
    }
    md.push_str("---\n");

    if wants_image {
        md.push_str("\n![snip](data:image/png;base64,");
        md.push_str(&BASE64.encode(png_bytes));
        md.push_str(")\n");
    }
    if config.actions.text {
        let body_text = match ocr_text.map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => t,
            None => "_No text recognised_",
        };
        md.push_str("\n## Text\n\n");
        md.push_str(body_text);
        md.push('\n');
    }

    let (path, mut file) = claim_file(dir, "md")?;
    if let Err(e) = file.write_all(md.as_bytes()).and_then(|()| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(e).with_context(|| format!("write {}", path.display()));
    }
    Ok(CaptureResult { path, is_markdown: true })
}

/// Atomically append `## Answer` (with model + time note) to an existing capture `.md` file.
pub fn append_answer(path: &Path, model: &str, answer: &str) -> anyhow::Result<()> {
    let mut existing = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    if !existing.ends_with('\n') {
        existing.push('\n');
    }
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let model = model.trim();
    let note = if model.is_empty() {
        format!("_{stamp}_")
    } else {
        format!("_{model} · {stamp}_")
    };
    existing.push_str("\n## Answer\n\n");
    existing.push_str(&note);
    existing.push_str("\n\n");
    existing.push_str(answer.trim());
    existing.push('\n');
    write_atomic(path, existing.as_bytes())
}

// ---------------------------------------------------------------------------------------------
// Frontmatter parsing and round-trip rendering
// ---------------------------------------------------------------------------------------------

struct SplitDoc<'a> {
    has_bom: bool,
    nl: &'static str,
    fm: &'a str,
    body: &'a str,
}

fn split_frontmatter(raw: &str) -> Result<SplitDoc<'_>, String> {
    let (has_bom, content) = match raw.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, raw),
    };
    let Some(first_nl) = content.find('\n') else {
        return Err("Missing YAML frontmatter delimited by '---'".into());
    };
    let first_line = &content[..first_nl];
    let nl = if first_line.ends_with('\r') { "\r\n" } else { "\n" };
    if first_line.strip_suffix('\r').unwrap_or(first_line) != "---" {
        return Err("File must start with '---' YAML frontmatter".into());
    }

    let rest_start = first_nl + 1;
    let mut pos = rest_start;
    while pos <= content.len() {
        let rel_nl = content[pos..].find('\n');
        let line_end = rel_nl.map_or(content.len(), |n| pos + n);
        let line = content[pos..line_end].strip_suffix('\r').unwrap_or(&content[pos..line_end]);
        if line == "---" {
            let fm = &content[rest_start..pos];
            let body_start = if rel_nl.is_some() { line_end + 1 } else { line_end };
            let body = &content[body_start..];
            return Ok(SplitDoc { has_bom, nl, fm, body });
        }
        if rel_nl.is_none() {
            break;
        }
        pos = line_end + 1;
    }
    Err("Unclosed YAML frontmatter (missing closing '---')".into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParentKey {
    None,
    Actions,
    OtherMap,
}

fn strip_inline_comment(val: &str) -> &str {
    let trimmed = val.trim();
    if let Some(idx) = trimmed.find('#') {
        if idx == 0 || trimmed.as_bytes()[idx - 1].is_ascii_whitespace() {
            return trimmed[..idx].trim_end();
        }
    }
    trimmed
}

fn parse_bool(val: &str) -> Result<bool, String> {
    match strip_inline_comment(val) {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!("expected 'true' or 'false', got {:?}", other)),
    }
}

fn parse_frontmatter(fm: &str) -> Result<FolderConfig, String> {
    let mut config = FolderConfig::default();
    let mut parent = ParentKey::None;

    for (idx, raw_line) in fm.split_terminator('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with('\t') {
            return Err(format!("line {line_no}: tabs are not allowed in YAML frontmatter"));
        }
        let indent = line.bytes().take_while(|b| *b == b' ').count();
        let trimmed = &line[indent..];
        if trimmed.starts_with('\t') {
            return Err(format!("line {line_no}: tabs are not allowed in YAML frontmatter"));
        }

        if indent == 0 {
            parent = ParentKey::None;
            let Some((raw_k, raw_v)) = trimmed.split_once(':') else {
                return Err(format!("line {line_no}: expected 'key: value'"));
            };
            let key = raw_k.trim();
            if key.is_empty() || key.contains(char::is_whitespace) {
                return Err(format!("line {line_no}: invalid key {:?}", raw_k));
            }
            let val = raw_v.trim();
            match key {
                "actions" => {
                    if !strip_inline_comment(val).is_empty() {
                        return Err(format!("line {line_no}: 'actions' must be a nested map"));
                    }
                    parent = ParentKey::Actions;
                }
                "ai" => {
                    config.ai = parse_bool(val).map_err(|e| format!("line {line_no} ('ai'): {e}"))?;
                }
                "snipa" | "version" => {
                    if val.is_empty() {
                        return Err(format!("line {line_no} ('{key}'): expected a value"));
                    }
                }
                _ => {
                    if val.is_empty() {
                        parent = ParentKey::OtherMap;
                    }
                }
            }
        } else {
            match parent {
                ParentKey::None => {
                    return Err(format!("line {line_no}: unexpected indentation without a parent key"));
                }
                ParentKey::Actions => {
                    if trimmed.starts_with('-') {
                        return Err(format!("line {line_no}: 'actions' expects key: value pairs, not a list"));
                    }
                    let Some((raw_k, raw_v)) = trimmed.split_once(':') else {
                        return Err(format!("line {line_no}: expected 'key: value' under 'actions'"));
                    };
                    let key = raw_k.trim();
                    if key.is_empty() || key.contains(char::is_whitespace) {
                        return Err(format!("line {line_no}: invalid nested key {:?}", raw_k));
                    }
                    match key {
                        "snip" => {
                            config.actions.snip = parse_bool(raw_v).map_err(|e| format!("line {line_no} ('actions.snip'): {e}"))?;
                        }
                        "text" => {
                            config.actions.text = parse_bool(raw_v).map_err(|e| format!("line {line_no} ('actions.text'): {e}"))?;
                        }
                        "redact" => {
                            config.actions.redact = parse_bool(raw_v).map_err(|e| format!("line {line_no} ('actions.redact'): {e}"))?;
                        }
                        _ => {}
                    }
                }
                ParentKey::OtherMap => {
                    if !(trimmed == "-" || trimmed.starts_with("- ") || trimmed.contains(':')) {
                        return Err(format!("line {line_no}: expected 'key: value' or '- item'"));
                    }
                }
            }
        }
    }
    Ok(config)
}

fn parse_snipa_md(raw: &str) -> Result<LoadedFolderConfig, String> {
    let doc = split_frontmatter(raw)?;
    let config = parse_frontmatter(doc.fm)?;
    Ok(LoadedFolderConfig { config, body: doc.body.to_string() })
}

fn trailing_comment(raw_val: &str) -> &str {
    let trimmed = raw_val.trim();
    if let Some(idx) = trimmed.find('#') {
        if idx > 0 && trimmed.as_bytes()[idx - 1].is_ascii_whitespace() {
            let prefix_len = trimmed[..idx].trim_end().len();
            return &trimmed[prefix_len..];
        }
    }
    ""
}

fn render_snipa_md(existing_raw: Option<&str>, config: FolderConfig, body: &str) -> anyhow::Result<String> {
    let char_count = body.chars().count();
    if char_count > MAX_BODY_CHARS {
        bail!("Folder context is too long ({char_count} characters; maximum is {MAX_BODY_CHARS}).");
    }

    let Some(raw) = existing_raw else {
        return Ok(format!(
            "---\nsnipa: folder\nversion: 1\nactions:\n  snip: {}\n  text: {}\n  redact: {}\nai: {}\n---\n{}",
            config.actions.snip, config.actions.text, config.actions.redact, config.ai, body
        ));
    };

    let split = split_frontmatter(raw).map_err(|e| anyhow!("Cannot overwrite malformed {CONFIG_FILE}: {e}"))?;
    parse_frontmatter(split.fm).map_err(|e| anyhow!("Cannot overwrite malformed {CONFIG_FILE}: {e}"))?;

    let mut out: Vec<String> = Vec::new();
    let mut in_actions = false;
    let mut actions_indent: Option<String> = None;
    let mut saw_actions = false;
    let mut actions_end_idx: Option<usize> = None;
    let mut saw_snip = false;
    let mut saw_text = false;
    let mut saw_redact = false;
    let mut saw_ai = false;

    for raw_line in split.fm.split_terminator('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            out.push(line.to_string());
            continue;
        }
        let indent = line.bytes().take_while(|b| *b == b' ').count();
        if indent == 0 {
            in_actions = false;
            let (raw_k, raw_v) = line.split_once(':').expect("validated");
            let key = raw_k.trim();
            match key {
                "actions" => {
                    saw_actions = true;
                    in_actions = true;
                    out.push(line.to_string());
                    actions_end_idx = Some(out.len());
                }
                "ai" => {
                    saw_ai = true;
                    out.push(format!("{raw_k}: {}{}", config.ai, trailing_comment(raw_v)));
                }
                _ => out.push(line.to_string()),
            }
        } else if in_actions {
            let indent_str = &line[..indent];
            actions_indent.get_or_insert_with(|| indent_str.to_string());
            let (raw_k, raw_v) = line[indent..].split_once(':').expect("validated");
            match raw_k.trim() {
                "snip" => {
                    saw_snip = true;
                    out.push(format!("{indent_str}{raw_k}: {}{}", config.actions.snip, trailing_comment(raw_v)));
                }
                "text" => {
                    saw_text = true;
                    out.push(format!("{indent_str}{raw_k}: {}{}", config.actions.text, trailing_comment(raw_v)));
                }
                "redact" => {
                    saw_redact = true;
                    out.push(format!("{indent_str}{raw_k}: {}{}", config.actions.redact, trailing_comment(raw_v)));
                }
                _ => out.push(line.to_string()),
            }
            actions_end_idx = Some(out.len());
        } else {
            out.push(line.to_string());
        }
    }

    if saw_actions {
        let indent = actions_indent.as_deref().unwrap_or("  ");
        let mut missing = Vec::new();
        if !saw_snip {
            missing.push(format!("{indent}snip: {}", config.actions.snip));
        }
        if !saw_text {
            missing.push(format!("{indent}text: {}", config.actions.text));
        }
        if !saw_redact {
            missing.push(format!("{indent}redact: {}", config.actions.redact));
        }
        if !missing.is_empty() {
            let at = actions_end_idx.unwrap_or(out.len());
            out.splice(at..at, missing);
        }
    } else {
        out.push("actions:".to_string());
        out.push(format!("  snip: {}", config.actions.snip));
        out.push(format!("  text: {}", config.actions.text));
        out.push(format!("  redact: {}", config.actions.redact));
    }

    if !saw_ai {
        out.push(format!("ai: {}", config.ai));
    }

    let nl = split.nl;
    let mut rendered = String::with_capacity(raw.len() + body.len() + 64);
    if split.has_bom {
        rendered.push('\u{feff}');
    }
    rendered.push_str("---");
    rendered.push_str(nl);
    for line in out {
        rendered.push_str(&line);
        rendered.push_str(nl);
    }
    rendered.push_str("---");
    rendered.push_str(nl);
    rendered.push_str(body);
    Ok(rendered)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let temp = path.with_file_name(format!(".snipa-{}.tmp", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let result = std::fs::write(&temp, bytes).and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.with_context(|| format!("write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::imaging::{self, Frame};

    fn real_png() -> Vec<u8> {
        let frame = Frame::solid(8, 6, [10, 20, 30, 255]);
        imaging::encode(&frame, crate::ipc::ImageFormat::Png).unwrap().bytes
    }

    fn cfg(snip: bool, text: bool, redact: bool, ai: bool) -> FolderConfig {
        FolderConfig { actions: FolderActions { snip, text, redact }, ai }
    }

    #[test]
    fn round_trip_keeps_body_and_unknown_keys_byte_for_byte() {
        let tmp = tempfile::tempdir().unwrap();
        let initial = "\
---
snipa: folder
version: 1
# top comment
custom_tag: receipts
actions:
  snip: true
  text: false
  extra_action: keep-me
  redact: false # trailing comment
ai: false
metadata:
  owner: Chase
  tags:
    - tax
---

Leading blank line and **Markdown** body without trailing newline";
        let path = tmp.path().join(CONFIG_FILE);
        std::fs::write(&path, initial).unwrap();

        let doc = read_doc(tmp.path());
        assert!(doc.exists && doc.error.is_none());
        assert_eq!(doc.config, cfg(true, false, false, false));
        assert_eq!(doc.body, "\nLeading blank line and **Markdown** body without trailing newline");

        let updated = save(tmp.path(), cfg(false, true, true, true), &doc.body).unwrap();
        assert_eq!(updated.config, cfg(false, true, true, true));
        assert_eq!(updated.body, doc.body);

        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("# top comment"));
        assert!(on_disk.contains("custom_tag: receipts"));
        assert!(on_disk.contains("  extra_action: keep-me"));
        assert!(on_disk.contains("  redact: true # trailing comment"));
        assert!(on_disk.contains("metadata:\n  owner: Chase\n  tags:\n    - tax"));
        assert!(on_disk.ends_with("\n---\n\nLeading blank line and **Markdown** body without trailing newline"));
    }

    #[test]
    fn malformed_frontmatter_is_reported_and_never_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(CONFIG_FILE);
        let broken = "---\nsnipa: folder\nactions:\n  snip: maybe\n---\nKeep this content!";
        std::fs::write(&path, broken).unwrap();

        assert!(load(tmp.path()).is_none());
        let doc = read_doc(tmp.path());
        assert!(doc.exists);
        assert!(doc.error.as_deref().is_some_and(|e| e.contains("actions.snip")));

        let err = save(tmp.path(), cfg(true, false, false, false), "new body").unwrap_err();
        assert!(format!("{err:#}").contains("malformed"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

        // Unclosed frontmatter also refuses overwrite.
        let unclosed = "---\nsnipa: folder\n";
        std::fs::write(&path, unclosed).unwrap();
        assert!(load(tmp.path()).is_none());
        assert!(read_doc(tmp.path()).error.is_some());
        assert!(save(tmp.path(), cfg(true, false, false, false), "x").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), unclosed);
    }

    #[test]
    fn load_cache_picks_up_external_edits_when_mtime_changes() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load(tmp.path()).is_none());

        create(tmp.path()).unwrap();
        assert_eq!(load(tmp.path()).unwrap().config, cfg(true, false, false, false));

        // Sleep briefly so Windows filesystem mtime advances reliably, or alter length + content.
        std::thread::sleep(std::time::Duration::from_millis(25));
        let edited = "---\nsnipa: folder\nversion: 1\nactions:\n  snip: false\n  text: true\n  redact: true\nai: true\n---\nExternal context\n";
        std::fs::write(tmp.path().join(CONFIG_FILE), edited).unwrap();

        let reloaded = load(tmp.path()).unwrap();
        assert_eq!(reloaded.config, cfg(false, true, true, true));
        assert_eq!(reloaded.body, "External context\n");
    }

    #[test]
    fn create_uses_starter_comment_and_save_rejects_oversized_body() {
        let tmp = tempfile::tempdir().unwrap();
        let doc = create(tmp.path()).unwrap();
        assert!(doc.exists && doc.error.is_none());
        assert_eq!(doc.body, DEFAULT_BODY);
        assert!(doc.body.contains("<!-- Snipa folder settings."));

        let too_long = "a".repeat(MAX_BODY_CHARS + 1);
        let err = save(tmp.path(), doc.config, &too_long).unwrap_err();
        assert!(err.to_string().contains("8001"));
    }

    #[test]
    fn behavior_matrix_writes_exact_single_file_per_capture() {
        let png = real_png();

        // S -> snip-0001.png
        {
            let tmp = tempfile::tempdir().unwrap();
            let res = write_capture(tmp.path(), cfg(true, false, false, false), &png, None, 1, None).unwrap();
            assert!(!res.is_markdown);
            assert_eq!(res.path.file_name().unwrap(), "snip-0001.png");
            assert_eq!(std::fs::read(&res.path).unwrap(), png);
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        // R -> snip-0001.png
        {
            let tmp = tempfile::tempdir().unwrap();
            let res = write_capture(tmp.path(), cfg(false, false, true, false), &png, None, 2, None).unwrap();
            assert!(!res.is_markdown);
            assert_eq!(res.path.file_name().unwrap(), "snip-0001.png");
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        // T -> snip-0001.md (no image, OCR text; empty OCR -> placeholder)
        {
            let tmp = tempfile::tempdir().unwrap();
            let res = write_capture(tmp.path(), cfg(false, true, false, false), &png, Some("   "), 2, Some("ignored-model")).unwrap();
            assert!(res.is_markdown);
            assert_eq!(res.path.file_name().unwrap(), "snip-0001.md");
            let text = std::fs::read_to_string(&res.path).unwrap();
            assert!(!text.contains("data:image/png;base64,"));
            assert!(!text.contains("model:"));
            assert!(text.contains("actions: [text]"));
            assert!(text.contains("## Text\n\n_No text recognised_\n"));
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        // S+T -> snip-0001.md with embedded image that decodes to valid PNG + OCR text
        {
            let tmp = tempfile::tempdir().unwrap();
            let res = write_capture(tmp.path(), cfg(true, true, false, false), &png, Some("Hello OCR"), 3, None).unwrap();
            let text = std::fs::read_to_string(&res.path).unwrap();
            assert!(text.contains("window: 3\nactions: [snip, text]\n"));
            assert!(text.contains("![snip](data:image/png;base64,"));
            assert!(text.contains("## Text\n\nHello OCR\n"));
            let b64 = text.split("![snip](data:image/png;base64,").nth(1).unwrap().split(')').next().unwrap();
            let decoded_bytes = BASE64.decode(b64).unwrap();
            assert_eq!(decoded_bytes, png);
            let frame = imaging::decode(&decoded_bytes).unwrap();
            assert_eq!((frame.width, frame.height), (8, 6));
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        // R+T -> snip-0001.md with image + text
        {
            let tmp = tempfile::tempdir().unwrap();
            let res = write_capture(tmp.path(), cfg(false, true, true, false), &png, Some("Mail [REDACTED: email]"), 1, None).unwrap();
            let text = std::fs::read_to_string(&res.path).unwrap();
            assert!(text.contains("actions: [text, redact]\n"));
            assert!(text.contains("![snip](data:image/png;base64,"));
            assert!(text.contains("Mail [REDACTED: email]"));
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        // A alone -> embeds image, no ## Text, writes model line, appends ## Answer atomically
        {
            let tmp = tempfile::tempdir().unwrap();
            let res = write_capture(tmp.path(), cfg(false, false, false, true), &png, None, 2, Some("gemini-2.5-flash")).unwrap();
            let text = std::fs::read_to_string(&res.path).unwrap();
            assert!(text.contains("actions: [ai]\nmodel: gemini-2.5-flash\n"));
            assert!(text.contains("![snip](data:image/png;base64,"));
            assert!(!text.contains("## Text"));

            append_answer(&res.path, "gemini-2.5-flash", "Answer body").unwrap();
            let updated = std::fs::read_to_string(&res.path).unwrap();
            assert!(updated.contains("## Answer\n\n_gemini-2.5-flash · "));
            assert!(updated.ends_with("Answer body\n"));
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        // T+A -> no image embedded, has ## Text, appends Error on failure
        {
            let tmp = tempfile::tempdir().unwrap();
            let res = write_capture(tmp.path(), cfg(false, true, false, true), &png, Some("Row 1"), 1, Some("claude")).unwrap();
            let text = std::fs::read_to_string(&res.path).unwrap();
            assert!(!text.contains("data:image/png;base64,"));
            assert!(text.contains("## Text\n\nRow 1\n"));
            append_answer(&res.path, "claude", "Error: Network timeout").unwrap();
            let updated = std::fs::read_to_string(&res.path).unwrap();
            assert!(updated.contains("## Answer\n\n_claude · "));
            assert!(updated.contains("Error: Network timeout\n"));
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        // none + A off -> is_active() is false
        assert!(!cfg(false, false, false, false).is_active());
    }

    #[test]
    fn numbering_takes_max_plus_one_with_gaps_and_concurrent_create_new() {
        let tmp = tempfile::tempdir().unwrap();
        let png = Arc::new(real_png());
        std::fs::write(tmp.path().join("snip-0001.png"), b"a").unwrap();
        std::fs::write(tmp.path().join("snip-0004.md"), b"b").unwrap();
        std::fs::write(tmp.path().join("other-0099.png"), b"c").unwrap();
        assert_eq!(next_number(tmp.path()), 5);

        let dir = Arc::new(tmp.path().to_path_buf());
        let handles: Vec<_> = (0..6)
            .map(|i| {
                let dir = dir.clone();
                let png = png.clone();
                std::thread::spawn(move || {
                    let config = if i % 2 == 0 {
                        cfg(true, false, false, false)
                    } else {
                        cfg(false, true, false, false)
                    };
                    write_capture(&dir, config, &png, Some("ok"), (i % 5 + 1) as u8, None).unwrap().path
                })
            })
            .collect();

        let mut names: Vec<String> = handles
            .into_iter()
            .map(|h| h.join().unwrap().file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let unique: std::collections::HashSet<&String> = names.iter().collect();
        assert_eq!(unique.len(), 6, "concurrent captures must claim distinct files: {names:?}");
        for name in &names {
            let n = parse_capture_number(name).unwrap();
            assert!(n >= 5, "expected number >= 5, got {name}");
        }
    }
}
