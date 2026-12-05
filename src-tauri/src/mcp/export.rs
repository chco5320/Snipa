//! Send-To targets and thread export (PRD §10.1): clipboard is handled by the app; this module
//! covers Local File, Markdown / Obsidian vault, custom webhook and Session Markdown export.
//! Owner: WS-4.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use chrono::TimeZone;
use serde_json::json;

use crate::ipc::{Role, Thread, Turn, TurnKind, TurnStatus};

/// One answer and the capture it belongs to.
#[derive(Debug, Clone)]
pub struct ExportPayload {
    pub title: String,
    pub question: String,
    pub answer: String,
    /// PNG of the capture, if any.
    pub image_path: Option<PathBuf>,
    pub model: String,
    /// Unix ms.
    pub created_at: i64,
}

/// The JSON shape a webhook endpoint expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookKind {
    /// `discord.com/api/webhooks/...`: `{ "content": ... }`, image attached as multipart.
    Discord,
    /// `hooks.slack.com/...`: `{ "text": ... }`.
    Slack,
    /// Anything else: `{ title, question, answer, model, created_at }`.
    Generic,
}

/// Discord rejects messages whose `content` is longer than this.
pub const DISCORD_CONTENT_LIMIT: usize = 2000;
/// Slack truncates message text beyond this on its side; cut cleanly instead.
pub const SLACK_TEXT_LIMIT: usize = 40_000;
const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);
const SLUG_MAX_CHARS: usize = 48;
const MAX_NAME_ATTEMPTS: u32 = 10_000;

/// Write `<dir>/<timestamp>-<slug>.md` and copy the image next to it. Returns the note path.
///
/// An existing file is never overwritten: a counter is appended to the name instead.
pub fn to_file(payload: &ExportPayload, dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create export folder {}", dir.display()))?;
    let stem = format!("{}-{}", file_stamp(payload.created_at), slug(&payload.title, "capture"));
    let image_ext = payload.image_path.as_deref().map(image_extension);

    // The note and its image share a stem, so both names have to be free.
    let (note_path, mut note, final_stem) = claim(|attempt| {
        let stem = numbered(&stem, attempt);
        let image_taken = image_ext.as_ref().is_some_and(|ext| dir.join(format!("{stem}.{ext}")).exists());
        (!image_taken).then(|| (dir.join(format!("{stem}.md")), stem))
    })?;

    let mut write = || -> anyhow::Result<()> {
        let image_name = match (&payload.image_path, &image_ext) {
            (Some(source), Some(ext)) => {
                let name = format!("{final_stem}.{ext}");
                copy_image(source, &dir.join(&name))?;
                Some(name)
            }
            _ => None,
        };
        let mut text = format!("# {}\n\n{}\n\n", one_line(&payload.title, "Capture"), byline(payload));
        text.push_str(&section_body(payload, image_name.as_deref()));
        note.write_all(text.as_bytes())?;
        Ok(())
    };
    if let Err(e) = write() {
        drop(note);
        let _ = std::fs::remove_file(&note_path);
        return Err(e.context(format!("write {}", note_path.display())));
    }
    Ok(note_path)
}

/// Append a dated section (embedded image + answer) to the Markdown note at `note`, creating it
/// if needed. The image is copied into an `attachments` folder beside the note and embedded
/// with a relative link so it renders in Obsidian.
pub fn to_obsidian(payload: &ExportPayload, note: &Path) -> anyhow::Result<()> {
    let folder = note.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).with_context(|| format!("create note folder {}", folder.display()))?;

    let image_link = match &payload.image_path {
        Some(source) => {
            let attachments = folder.join("attachments");
            std::fs::create_dir_all(&attachments)?;
            let stem = format!("{}-{}", file_stamp(payload.created_at), slug(&payload.title, "capture"));
            let ext = image_extension(source);
            let (target, placeholder, name) = claim(|attempt| {
                let name = format!("{}.{ext}", numbered(&stem, attempt));
                Some((attachments.join(&name), name))
            })?;
            drop(placeholder);
            if let Err(e) = copy_image(source, &target) {
                let _ = std::fs::remove_file(&target);
                return Err(e);
            }
            Some(format!("attachments/{name}"))
        }
        None => None,
    };

    let existing = match std::fs::read(note) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("read note {}", note.display())),
    };
    // Exactly one blank line between whatever is already in the note and the new section.
    let gap = match existing.as_slice() {
        [] => "",
        [.., b'\n', b'\n'] => "",
        [.., b'\n'] => "\n",
        _ => "\n\n",
    };
    let section = format!(
        "{gap}## {} · {}\n\n{}\n*{}*\n",
        heading_stamp(payload.created_at),
        one_line(&payload.title, "Capture"),
        section_body(payload, image_link.as_deref()),
        one_line(&payload.model, "unknown model"),
    );
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(note)
        .and_then(|mut file| file.write_all(section.as_bytes()))
        .with_context(|| format!("append to note {}", note.display()))
}

/// HTTP POST to a webhook. Discord and Slack URLs get their native JSON shape (`content` /
/// `text`); anything else gets `{title, question, answer, model, created_at}`. The image is
/// attached as multipart for Discord, omitted otherwise. Refused in Local-Only mode unless the
/// URL is loopback.
pub async fn to_webhook(payload: &ExportPayload, url: &str, local_only: bool) -> anyhow::Result<()> {
    let kind = WebhookKind::detect(&parse_webhook_url(url)?);
    to_webhook_as(payload, url, kind, local_only).await
}

/// [`to_webhook`] with the payload shape chosen by the caller instead of detected from the host.
pub async fn to_webhook_as(payload: &ExportPayload, url: &str, kind: WebhookKind, local_only: bool) -> anyhow::Result<()> {
    let target = parse_webhook_url(url)?;
    // Checked before a client even exists: Local-Only means no socket is opened to the outside.
    if local_only && !is_loopback_url(&target) {
        bail!("Local-Only mode is on: the webhook was not sent because its address is not on this computer");
    }
    let mut builder = reqwest::Client::builder().timeout(WEBHOOK_TIMEOUT);
    if local_only {
        // Neither a system proxy nor a redirect may carry a loopback request off the machine.
        builder = builder.no_proxy().redirect(reqwest::redirect::Policy::none());
    }
    let client = builder.build().context("create HTTP client")?;

    let request = match kind {
        WebhookKind::Discord => {
            let content = truncate_utf16(&chat_message(payload, "**"), DISCORD_CONTENT_LIMIT);
            match &payload.image_path {
                Some(image) => {
                    let bytes = tokio::fs::read(image).await.with_context(|| format!("read capture {}", image.display()))?;
                    let file_name = format!("capture.{}", image_extension(image));
                    let mime = mime_for(&file_name);
                    let payload_json = json!({
                        "content": content,
                        "attachments": [{ "id": 0, "filename": file_name }],
                    });
                    let form = reqwest::multipart::Form::new().text("payload_json", payload_json.to_string()).part(
                        "files[0]",
                        reqwest::multipart::Part::bytes(bytes).file_name(file_name).mime_str(mime)?,
                    );
                    client.post(target).multipart(form)
                }
                None => client.post(target).json(&json!({ "content": content })),
            }
        }
        WebhookKind::Slack => {
            client.post(target).json(&json!({ "text": truncate_utf16(&chat_message(payload, "*"), SLACK_TEXT_LIMIT) }))
        }
        WebhookKind::Generic => client.post(target).json(&json!({
            "title": payload.title,
            "question": payload.question,
            "answer": payload.answer,
            "model": payload.model,
            "created_at": payload.created_at,
        })),
    };

    // The webhook URL is a secret (it lives in the vault): keep it out of error text and logs.
    let response = request.send().await.map_err(|e| anyhow!("webhook request failed: {}", e.without_url()))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let detail: String = body.trim().chars().take(200).collect();
        if detail.is_empty() {
            bail!("webhook returned HTTP {status}");
        }
        bail!("webhook returned HTTP {status}: {detail}");
    }
    Ok(())
}

/// Session Markdown Export: the full thread with embedded images, written to
/// `<dir>/<title-slug>/thread.md` (+ image files). Returns the Markdown path.
///
/// An earlier export of the same title is left alone; the new one goes to `<title-slug>-2`.
pub fn thread_to_markdown(thread: &Thread, dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create export folder {}", dir.display()))?;
    let base = slug(&thread.title, "thread");
    let folder = (1..=MAX_NAME_ATTEMPTS)
        .find_map(|attempt| {
            let folder = dir.join(numbered(&base, attempt));
            match std::fs::create_dir(&folder) {
                Ok(()) => Some(Ok(folder)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .ok_or_else(|| anyhow!("no free export folder name for {base:?}"))?
        .with_context(|| format!("create export folder in {}", dir.display()))?;

    let mut out = format!(
        "# {}\n\nExported from Snipa on {}. Model `{}`, protocol `{}`.\n",
        one_line(&thread.title, "Thread"),
        heading_stamp(chrono::Utc::now().timestamp_millis()),
        one_line(&thread.model, "unknown"),
        one_line(&thread.protocol, "none"),
    );
    let mut files = MediaCopier { folder: &folder, images: 0, clips: 0 };
    let mut step = 0;
    for turn in &thread.turns {
        out.push('\n');
        match turn.role {
            Role::User => {
                step += 1;
                let label = match turn.kind {
                    TurnKind::Recording => "Recording",
                    TurnKind::Text => "Follow up",
                    TurnKind::Capture | TurnKind::Answer => "Capture",
                };
                out.push_str(&format!("## {step}. {label} · {}\n\n", heading_stamp(turn.created_at)));
                user_turn(turn, &mut files, &mut out);
            }
            Role::Assistant => assistant_turn(turn, &mut out),
        }
    }

    let path = folder.join("thread.md");
    std::fs::write(&path, out).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

impl WebhookKind {
    /// Pick the payload shape from the webhook's host (and, for Discord, its path).
    pub fn detect(url: &reqwest::Url) -> Self {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let is = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
        if (is("discord.com") || is("discordapp.com")) && url.path().starts_with("/api/webhooks") {
            Self::Discord
        } else if host == "hooks.slack.com" || host == "hooks.slack-gov.com" {
            Self::Slack
        } else {
            Self::Generic
        }
    }
}

/// `true` when the URL's host is this machine: `localhost`, `127.0.0.0/8` or `::1`. Local-Only
/// mode allows exactly these, and the MCP server accepts browser origins only from them.
pub fn is_loopback_url(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    }
}

fn parse_webhook_url(url: &str) -> anyhow::Result<reqwest::Url> {
    // No detail from the parser either: it would quote the (secret) URL back.
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| anyhow!("the webhook URL is not a valid URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        bail!("the webhook URL must start with http:// or https://");
    }
    Ok(parsed)
}

/// Title, quoted question and answer as one chat message. `bold` is the markup that wraps the
/// title: `**` for Discord Markdown, `*` for Slack mrkdwn.
fn chat_message(payload: &ExportPayload, bold: &str) -> String {
    let mut text = String::new();
    let title = one_line(&payload.title, "");
    if !title.is_empty() {
        text.push_str(&format!("{bold}{title}{bold}\n"));
    }
    if !payload.question.trim().is_empty() {
        text.push_str(&quote(&payload.question));
        text.push('\n');
    }
    text.push_str(payload.answer.trim());
    text
}

/// Cut `text` to at most `limit` UTF-16 code units (how chat services count length), ending
/// with an ellipsis when anything was removed.
fn truncate_utf16(text: &str, limit: usize) -> String {
    if text.encode_utf16().count() <= limit {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 1; // the ellipsis
    for c in text.chars() {
        used += c.len_utf16();
        if used > limit {
            break;
        }
        out.push(c);
    }
    let mut out = out.trim_end().to_string();
    out.push('…');
    out
}

/// Image (when there is one), the question as a quote, then the answer.
fn section_body(payload: &ExportPayload, image_link: Option<&str>) -> String {
    let mut body = String::new();
    if let Some(link) = image_link {
        body.push_str(&format!("![Capture]({link})\n\n"));
    }
    if !payload.question.trim().is_empty() {
        body.push_str(&quote(&payload.question));
        body.push_str("\n\n");
    }
    body.push_str(payload.answer.trim());
    body.push('\n');
    body
}

fn byline(payload: &ExportPayload) -> String {
    format!("{} · {}", heading_stamp(payload.created_at), one_line(&payload.model, "unknown model"))
}

fn user_turn(turn: &Turn, files: &mut MediaCopier<'_>, out: &mut String) {
    for media in &turn.media {
        let alt = match media.t_ms {
            Some(t) => format!("Frame at {:.1} s", t as f32 / 1000.0),
            None => "Capture".to_string(),
        };
        match files.image(Path::new(&media.path)) {
            Some(name) => out.push_str(&format!("![{alt}]({name})\n\n")),
            None => out.push_str(&format!("*{alt}: the image file is no longer available.*\n\n")),
        }
    }
    if let Some(clip) = &turn.clip_path {
        match files.clip(Path::new(clip)) {
            Some(name) => out.push_str(&format!("[Recording clip]({name})\n\n")),
            None => out.push_str("*The recording clip is no longer available.*\n\n"),
        }
    }
    if !turn.text.trim().is_empty() {
        out.push_str(&quote(&turn.text));
        out.push('\n');
    }
}

fn assistant_turn(turn: &Turn, out: &mut String) {
    match turn.model.as_deref().map(|m| one_line(m, "")).filter(|m| !m.is_empty()) {
        Some(model) => out.push_str(&format!("### Answer · `{model}`\n\n")),
        None => out.push_str("### Answer\n\n"),
    }
    if !turn.text.trim().is_empty() {
        out.push_str(turn.text.trim());
        out.push_str("\n\n");
    }
    match turn.status {
        TurnStatus::Done => {}
        TurnStatus::Cancelled => out.push_str("*Cancelled before it finished.*\n\n"),
        TurnStatus::Error => {
            out.push_str(&format!("*Failed: {}*\n\n", one_line(turn.error.as_deref().unwrap_or(""), "unknown error")))
        }
        TurnStatus::Pending | TurnStatus::Streaming => out.push_str("*Still generating when this was exported.*\n\n"),
    }
    // The loop adds the blank line before the next heading.
    out.truncate(out.trim_end_matches('\n').len() + 1);
}

/// Copies a thread's media into the export folder under short sequential names.
struct MediaCopier<'a> {
    folder: &'a Path,
    images: u32,
    clips: u32,
}

impl MediaCopier<'_> {
    fn image(&mut self, source: &Path) -> Option<String> {
        let name = format!("image-{:02}.{}", self.images + 1, image_extension(source));
        std::fs::copy(source, self.folder.join(&name)).ok()?;
        self.images += 1;
        Some(name)
    }

    fn clip(&mut self, source: &Path) -> Option<String> {
        let ext = safe_extension(source).unwrap_or_else(|| "mp4".into());
        let name = format!("clip-{:02}.{ext}", self.clips + 1);
        std::fs::copy(source, self.folder.join(&name)).ok()?;
        self.clips += 1;
        Some(name)
    }
}

/// Create a new file under the first free name `candidate` yields (it is called with attempt
/// 1, 2, 3...; `None` skips an attempt). Creation is atomic, so two exports racing for the same
/// name cannot overwrite each other.
fn claim<T>(mut candidate: impl FnMut(u32) -> Option<(PathBuf, T)>) -> anyhow::Result<(PathBuf, File, T)> {
    for attempt in 1..=MAX_NAME_ATTEMPTS {
        let Some((path, extra)) = candidate(attempt) else {
            continue;
        };
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file, extra)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", path.display())),
        }
    }
    bail!("could not find a free file name for the export")
}

fn copy_image(source: &Path, target: &Path) -> anyhow::Result<()> {
    std::fs::copy(source, target).with_context(|| format!("copy capture {} to {}", source.display(), target.display()))?;
    Ok(())
}

fn numbered(stem: &str, attempt: u32) -> String {
    if attempt <= 1 {
        stem.to_string()
    } else {
        format!("{stem}-{attempt}")
    }
}

/// A short file-system-safe name: lowercase letters and digits (of any script) joined by
/// single dashes. Everything a path could abuse (separators, dots, colons, control characters)
/// becomes a dash, and DOS device names are kept from standing alone.
fn slug(text: &str, fallback: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.chars().count() >= SLUG_MAX_CHARS {
            break;
        }
    }
    let out = out.trim_end_matches('-');
    let reserved = matches!(out, "con" | "prn" | "aux" | "nul")
        || (out.len() == 4 && (out.starts_with("com") || out.starts_with("lpt")) && out.ends_with(|c: char| c.is_ascii_digit()));
    match (out.is_empty(), reserved) {
        (true, _) => fallback.to_string(),
        (false, true) => format!("{out}-{fallback}"),
        (false, false) => out.to_string(),
    }
}

/// Extension of a media file, lowercased, only when it is plain ASCII letters and digits.
fn safe_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    (!ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric())).then(|| ext.to_ascii_lowercase())
}

fn image_extension(path: &Path) -> String {
    safe_extension(path).unwrap_or_else(|| "png".into())
}

fn mime_for(file_name: &str) -> &'static str {
    match file_name.rsplit('.').next().unwrap_or("") {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/png",
    }
}

/// Collapse to a single trimmed line (headings and bylines must not break across lines).
fn one_line(text: &str, fallback: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        fallback.to_string()
    } else {
        joined
    }
}

/// Markdown block quote of every line.
fn quote(text: &str) -> String {
    text.trim().lines().map(|line| format!("> {}", line.trim_end()).trim_end().to_string()).collect::<Vec<_>>().join("\n")
}

fn local_time(unix_ms: i64) -> chrono::DateTime<chrono::Local> {
    chrono::Local.timestamp_millis_opt(unix_ms).single().unwrap_or_else(chrono::Local::now)
}

/// `20261204-141502`: sorts by time in a file listing.
fn file_stamp(unix_ms: i64) -> String {
    local_time(unix_ms).format("%Y%m%d-%H%M%S").to_string()
}

/// `2026-12-04 14:15`: for people.
fn heading_stamp(unix_ms: i64) -> String {
    local_time(unix_ms).format("%Y-%m-%d %H:%M").to_string()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use parking_lot::Mutex;

    use super::*;
    use crate::ipc::{MediaRef, ProviderId};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-not-really-pixels-";

    fn stamp_ms() -> i64 {
        chrono::Local.with_ymd_and_hms(2026, 12, 4, 14, 15, 2).unwrap().timestamp_millis()
    }

    fn payload(dir: &Path) -> ExportPayload {
        let image = dir.join("source capture.png");
        std::fs::write(&image, PNG).unwrap();
        ExportPayload {
            title: "Window 2: What's the Q3 total?".into(),
            question: "sum the last column\nplease".into(),
            answer: "**$4,210**\n\n- three rows\n- one header".into(),
            image_path: Some(image),
            model: "gemini-flash".into(),
            created_at: stamp_ms(),
        }
    }

    #[test]
    fn slugs_are_filesystem_safe() {
        assert_eq!(slug("Window 2: What's the Q3 total?", "x"), "window-2-what-s-the-q3-total");
        assert_eq!(slug("../../etc/passwd", "x"), "etc-passwd");
        assert_eq!(slug("C:\\Windows\\System32", "x"), "c-windows-system32");
        assert_eq!(slug("  ***  ", "capture"), "capture");
        assert_eq!(slug("", "thread"), "thread");
        assert_eq!(slug("NUL", "thread"), "nul-thread");
        assert_eq!(slug("com1", "thread"), "com1-thread");
        assert_eq!(slug("Übersicht für 東京", "x"), "übersicht-für-東京");
        assert_eq!(slug("a\nb\tc\u{0}d", "x"), "a-b-c-d");
        let long = slug(&"word ".repeat(40), "x");
        assert!(long.chars().count() <= SLUG_MAX_CHARS && !long.ends_with('-'), "{long}");
        for s in [slug("a.b.", "x"), slug("trailing space ", "x"), slug("dots...", "x")] {
            assert!(!s.ends_with(['.', ' ', '-']), "{s:?}");
            assert!(s.chars().all(|c| c.is_alphanumeric() || c == '-'));
        }
    }

    #[test]
    fn file_export_writes_note_and_image_and_never_overwrites() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("exports").join("deep");
        let p = payload(tmp.path());

        let first = to_file(&p, &out).unwrap();
        assert_eq!(first, out.join("20261204-141502-window-2-what-s-the-q3-total.md"));
        assert_eq!(std::fs::read(first.with_extension("png")).unwrap(), PNG);
        assert_eq!(
            std::fs::read_to_string(&first).unwrap(),
            "# Window 2: What's the Q3 total?\n\n2026-12-04 14:15 · gemini-flash\n\n\
             ![Capture](20261204-141502-window-2-what-s-the-q3-total.png)\n\n\
             > sum the last column\n> please\n\n**$4,210**\n\n- three rows\n- one header\n"
        );

        // Same second, same title: a counter, not an overwrite.
        let mut edited = p.clone();
        edited.answer = "second answer".into();
        let second = to_file(&edited, &out).unwrap();
        assert_eq!(second, out.join("20261204-141502-window-2-what-s-the-q3-total-2.md"));
        assert!(std::fs::read_to_string(&second).unwrap().contains("(20261204-141502-window-2-what-s-the-q3-total-2.png)"));
        assert!(std::fs::read_to_string(&first).unwrap().contains("**$4,210**"), "the first export is untouched");

        // A stray image under the next name is not clobbered either.
        std::fs::write(out.join("20261204-141502-window-2-what-s-the-q3-total-3.png"), b"someone else's").unwrap();
        let third = to_file(&p, &out).unwrap();
        assert_eq!(third, out.join("20261204-141502-window-2-what-s-the-q3-total-4.md"));
        assert_eq!(std::fs::read(out.join("20261204-141502-window-2-what-s-the-q3-total-3.png")).unwrap(), b"someone else's");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 7);
    }

    #[test]
    fn file_export_without_image_or_question() {
        let tmp = tempfile::tempdir().unwrap();
        let p = ExportPayload {
            title: "\n".into(),
            question: "  ".into(),
            answer: "just text\n".into(),
            image_path: None,
            model: String::new(),
            created_at: stamp_ms(),
        };
        let path = to_file(&p, tmp.path()).unwrap();
        assert_eq!(path.file_name().unwrap(), "20261204-141502-capture.md");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Capture\n\n2026-12-04 14:15 · unknown model\n\njust text\n");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn file_export_reports_a_missing_image_and_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        let mut p = payload(tmp.path());
        p.image_path = Some(tmp.path().join("gone.png"));
        let err = to_file(&p, &out).unwrap_err();
        assert!(format!("{err:#}").contains("gone.png"), "{err:#}");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "no half-written note");
    }

    #[test]
    fn obsidian_appends_dated_sections_with_relative_images() {
        let tmp = tempfile::tempdir().unwrap();
        let note = tmp.path().join("vault").join("Inbox").join("Snipa.md");
        let p = payload(tmp.path());

        to_obsidian(&p, &note).unwrap();
        let mut later = p.clone();
        later.answer = "a second answer".into();
        later.question.clear();
        to_obsidian(&later, &note).unwrap();

        let text = std::fs::read_to_string(&note).unwrap();
        assert_eq!(
            text,
            "## 2026-12-04 14:15 · Window 2: What's the Q3 total?\n\n\
             ![Capture](attachments/20261204-141502-window-2-what-s-the-q3-total.png)\n\n\
             > sum the last column\n> please\n\n**$4,210**\n\n- three rows\n- one header\n\n*gemini-flash*\n\
             \n\
             ## 2026-12-04 14:15 · Window 2: What's the Q3 total?\n\n\
             ![Capture](attachments/20261204-141502-window-2-what-s-the-q3-total-2.png)\n\n\
             a second answer\n\n*gemini-flash*\n"
        );
        assert_eq!(text.matches("\n## ").count() + 1, 2, "two sections");
        let attachments = note.parent().unwrap().join("attachments");
        let mut images: Vec<_> = std::fs::read_dir(&attachments).unwrap().map(|e| e.unwrap().file_name()).collect();
        images.sort();
        assert_eq!(images.len(), 2, "two images");
        // Every embedded link resolves relative to the note, which is how Obsidian reads it.
        for link in text.lines().filter_map(|l| l.strip_prefix("![Capture](")?.strip_suffix(')')) {
            assert!(!link.contains(['\\', ' ', ':']), "relative, forward slashes: {link}");
            assert_eq!(std::fs::read(note.parent().unwrap().join(link)).unwrap(), PNG);
        }
    }

    #[test]
    fn obsidian_keeps_existing_note_content() {
        let tmp = tempfile::tempdir().unwrap();
        let mut p = payload(tmp.path());
        p.image_path = None;
        for (existing, expected_gap) in [("# My notes\n\nhand written", "\n\n"), ("# My notes\n", "\n"), ("# My notes\n\n", "")] {
            let note = tmp.path().join(format!("note-{}.md", existing.len()));
            std::fs::write(&note, existing).unwrap();
            to_obsidian(&p, &note).unwrap();
            let text = std::fs::read_to_string(&note).unwrap();
            assert!(text.starts_with(&format!("{existing}{expected_gap}## 2026-12-04 14:15 · ")), "{text:?}");
            assert!(text.ends_with("- one header\n\n*gemini-flash*\n"));
        }
        assert!(!tmp.path().join("attachments").exists(), "no attachment folder without an image");
    }

    fn turn(id: i64, role: Role, kind: TurnKind, text: &str, media: Vec<MediaRef>) -> Turn {
        Turn {
            id,
            thread_id: 1,
            role,
            kind,
            text: text.into(),
            media,
            clip_path: None,
            status: TurnStatus::Done,
            error: None,
            model: (role == Role::Assistant).then(|| "gemini-flash".to_string()),
            parent_turn_id: None,
            created_at: stamp_ms() + id * 60_000,
        }
    }

    fn media(path: &Path, t_ms: Option<u32>) -> MediaRef {
        MediaRef { path: path.to_string_lossy().into_owned(), mime: "image/png".into(), width: 4, height: 4, t_ms }
    }

    #[test]
    fn thread_export_embeds_every_image_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = tmp.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let (a, k1, k2, clip) = (file("a.png", b"A"), file("k1.jpg", b"K1"), file("k2.jpg", b"K2"), file("rec.mp4", b"MP4"));
        let mut recording = turn(4, Role::User, TurnKind::Recording, "", vec![media(&k1, Some(0)), media(&k2, Some(2500))]);
        recording.clip_path = Some(clip.to_string_lossy().into_owned());
        let mut failed = turn(5, Role::Assistant, TurnKind::Answer, "", vec![]);
        failed.status = TurnStatus::Error;
        failed.error = Some("rate\nlimited".into());
        let mut cancelled = turn(7, Role::Assistant, TurnKind::Answer, "partial ans", vec![]);
        cancelled.status = TurnStatus::Cancelled;
        cancelled.model = None;
        let thread = Thread {
            id: 1,
            window_id: None,
            title: "Budget: Q3 / Q4 review".into(),
            color: "#9ccbf2".into(),
            protocol: "fast-answer".into(),
            provider: ProviderId::Gemini,
            model: "gemini-flash".into(),
            created_at: stamp_ms(),
            updated_at: stamp_ms(),
            turns: vec![
                turn(0, Role::User, TurnKind::Capture, "what is the total?", vec![media(&a, None)]),
                turn(1, Role::Assistant, TurnKind::Answer, "# Total\n\n**$4,210**\n", vec![]),
                turn(2, Role::User, TurnKind::Text, "and per month?", vec![]),
                turn(3, Role::Assistant, TurnKind::Answer, "About $1,403.", vec![]),
                recording,
                failed,
                turn(6, Role::User, TurnKind::Capture, "", vec![media(&tmp.path().join("deleted.png"), None)]),
                cancelled,
            ],
        };

        let out = tmp.path().join("exports");
        let path = thread_to_markdown(&thread, &out).unwrap();
        assert_eq!(path, out.join("budget-q3-q4-review").join("thread.md"));
        let text = std::fs::read_to_string(&path).unwrap();
        let (head, body) = text.split_once("\n\n## ").unwrap();
        assert!(head.starts_with("# Budget: Q3 / Q4 review\n\nExported from Snipa on "), "{head}");
        assert!(head.ends_with(". Model `gemini-flash`, protocol `fast-answer`."), "{head}");
        assert_eq!(
            format!("## {body}"),
            "## 1. Capture · 2026-12-04 14:15\n\n![Capture](image-01.png)\n\n> what is the total?\n\
             \n### Answer · `gemini-flash`\n\n# Total\n\n**$4,210**\n\
             \n## 2. Follow up · 2026-12-04 14:17\n\n> and per month?\n\
             \n### Answer · `gemini-flash`\n\nAbout $1,403.\n\
             \n## 3. Recording · 2026-12-04 14:19\n\n![Frame at 0.0 s](image-02.jpg)\n\n![Frame at 2.5 s](image-03.jpg)\n\n\
             [Recording clip](clip-01.mp4)\n\n\
             \n### Answer · `gemini-flash`\n\n*Failed: rate limited*\n\
             \n## 4. Capture · 2026-12-04 14:21\n\n*Capture: the image file is no longer available.*\n\n\
             \n### Answer\n\npartial ans\n\n*Cancelled before it finished.*\n"
        );
        let folder = path.parent().unwrap();
        assert_eq!(std::fs::read(folder.join("image-01.png")).unwrap(), b"A");
        assert_eq!(std::fs::read(folder.join("image-03.jpg")).unwrap(), b"K2");
        assert_eq!(std::fs::read(folder.join("clip-01.mp4")).unwrap(), b"MP4");
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 5);

        // Exporting again never touches the first export.
        std::fs::write(&path, "edited by the user").unwrap();
        let again = thread_to_markdown(&thread, &out).unwrap();
        assert_eq!(again, out.join("budget-q3-q4-review-2").join("thread.md"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited by the user");
    }

    #[test]
    fn webhook_kind_is_detected_from_the_host() {
        let kind = |url: &str| WebhookKind::detect(&reqwest::Url::parse(url).unwrap());
        assert_eq!(kind("https://discord.com/api/webhooks/123/abc"), WebhookKind::Discord);
        assert_eq!(kind("https://canary.discord.com/api/webhooks/123/abc?wait=true"), WebhookKind::Discord);
        assert_eq!(kind("https://discordapp.com/api/webhooks/123/abc"), WebhookKind::Discord);
        assert_eq!(kind("https://discord.com/channels/1/2"), WebhookKind::Generic);
        assert_eq!(kind("https://notdiscord.com/api/webhooks/1/a"), WebhookKind::Generic);
        assert_eq!(kind("https://discord.com.evil.example/api/webhooks/1/a"), WebhookKind::Generic);
        assert_eq!(kind("https://hooks.slack.com/services/T0/B0/xyz"), WebhookKind::Slack);
        assert_eq!(kind("https://HOOKS.SLACK.COM/services/T0/B0/xyz"), WebhookKind::Slack);
        assert_eq!(kind("https://slack.com/api/chat.postMessage"), WebhookKind::Generic);
        assert_eq!(kind("http://127.0.0.1:5678/webhook/snipa"), WebhookKind::Generic);
    }

    #[test]
    fn loopback_detection() {
        let lo = |url: &str| is_loopback_url(&reqwest::Url::parse(url).unwrap());
        for url in ["http://localhost:8080/x", "http://LOCALHOST/", "http://127.0.0.1/", "http://127.8.9.10:1/", "http://[::1]:9/", "https://app.localhost/"] {
            assert!(lo(url), "{url}");
        }
        for url in [
            "http://example.com/",
            "http://localhost.example.com/",
            "http://127.0.0.1.example.com/",
            "http://192.168.1.10/",
            "http://10.0.0.1/",
            "http://0.0.0.0/",
            "http://[::ffff:8.8.8.8]/",
            "http://[fe80::1]/",
            "http://notlocalhost/",
        ] {
            assert!(!lo(url), "{url}");
        }
    }

    #[test]
    fn long_messages_are_cut_with_an_ellipsis() {
        assert_eq!(truncate_utf16("short", 2000), "short");
        let exact = "x".repeat(2000);
        assert_eq!(truncate_utf16(&exact, 2000), exact);
        let cut = truncate_utf16(&"x".repeat(2001), 2000);
        assert_eq!(cut.encode_utf16().count(), 2000);
        assert!(cut.ends_with("x…"));
        // Emoji are two UTF-16 units each and are never split.
        let emoji = truncate_utf16(&"😀".repeat(1500), 2000);
        assert!(emoji.encode_utf16().count() <= 2000);
        assert_eq!(emoji.chars().filter(|c| *c == '😀').count(), 999);
        assert!(emoji.ends_with('…'));
        assert_eq!(truncate_utf16("word then space  and more", 17), "word then space…");
    }

    #[derive(Clone, Default)]
    struct Mock {
        requests: Arc<Mutex<Vec<(HeaderMap, Bytes)>>>,
        status: Arc<Mutex<Option<(StatusCode, &'static str)>>>,
    }

    /// A local webhook endpoint that records what it receives.
    async fn mock_server() -> (String, Mock, tokio::task::JoinHandle<()>) {
        async fn hook(State(mock): State<Mock>, headers: HeaderMap, body: Bytes) -> (StatusCode, &'static str) {
            mock.requests.lock().push((headers, body));
            mock.status.lock().unwrap_or((StatusCode::NO_CONTENT, ""))
        }
        let mock = Mock::default();
        let app = axum::Router::new().route("/hook/secret-token", axum::routing::post(hook)).with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}/hook/secret-token", listener.local_addr().unwrap().port());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (url, mock, task)
    }

    fn content_type(headers: &HeaderMap) -> &str {
        headers.get("content-type").unwrap().to_str().unwrap()
    }

    #[tokio::test]
    async fn webhook_shapes_for_discord_slack_and_generic() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, mock, server) = mock_server().await;
        let mut p = payload(tmp.path());
        p.answer = "a".repeat(2500);

        // Discord with an image: multipart carrying payload_json and the file.
        to_webhook_as(&p, &url, WebhookKind::Discord, true).await.unwrap();
        // Discord without an image: plain JSON.
        let mut text_only = p.clone();
        text_only.image_path = None;
        to_webhook_as(&text_only, &url, WebhookKind::Discord, false).await.unwrap();
        to_webhook_as(&p, &url, WebhookKind::Slack, false).await.unwrap();
        // The public entry point picks the generic shape for an unknown host.
        to_webhook(&p, &url, true).await.unwrap();

        let requests = mock.requests.lock().clone();
        assert_eq!(requests.len(), 4);

        let (headers, body) = &requests[0];
        let boundary = content_type(headers).strip_prefix("multipart/form-data; boundary=").expect("multipart").to_string();
        let raw = String::from_utf8_lossy(body);
        let parts: Vec<&str> = raw.split(&format!("--{boundary}")).collect();
        let json_part = parts.iter().find(|part| part.contains("name=\"payload_json\"")).expect("payload_json part");
        let payload_json: serde_json::Value = serde_json::from_str(json_part.split_once("\r\n\r\n").unwrap().1.trim()).unwrap();
        let content = payload_json["content"].as_str().unwrap();
        assert_eq!(content.encode_utf16().count(), DISCORD_CONTENT_LIMIT, "content is capped at 2000");
        assert!(content.starts_with("**Window 2: What's the Q3 total?**\n> sum the last column\n> please\naaaa"));
        assert!(content.ends_with("a…"));
        assert_eq!(payload_json["attachments"], json!([{ "id": 0, "filename": "capture.png" }]));
        let file_part = parts.iter().find(|part| part.contains("name=\"files[0]\"")).expect("file part");
        assert!(file_part.contains("filename=\"capture.png\"") && file_part.to_lowercase().contains("content-type: image/png"));
        assert!(body.windows(PNG.len()).any(|w| w == PNG), "the image bytes are attached");

        let (headers, body) = &requests[1];
        assert_eq!(content_type(headers), "application/json");
        let discord_text: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(discord_text.as_object().unwrap().keys().collect::<Vec<_>>(), ["content"]);
        assert_eq!(discord_text["content"].as_str().unwrap().encode_utf16().count(), DISCORD_CONTENT_LIMIT);

        let (headers, body) = &requests[2];
        assert_eq!(content_type(headers), "application/json");
        let slack: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(slack.as_object().unwrap().keys().collect::<Vec<_>>(), ["text"]);
        let text = slack["text"].as_str().unwrap();
        assert!(text.starts_with("*Window 2: What's the Q3 total?*\n> sum the last column"));
        assert!(text.ends_with(&"a".repeat(2500)), "Slack's limit is far higher: nothing is cut");

        let (headers, body) = &requests[3];
        assert_eq!(content_type(headers), "application/json");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body).unwrap(),
            json!({
                "title": "Window 2: What's the Q3 total?",
                "question": "sum the last column\nplease",
                "answer": "a".repeat(2500),
                "model": "gemini-flash",
                "created_at": stamp_ms(),
            })
        );
        server.abort();
    }

    #[tokio::test]
    async fn webhook_errors_carry_the_status_but_not_the_url() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, mock, server) = mock_server().await;
        let p = payload(tmp.path());

        *mock.status.lock() = Some((StatusCode::BAD_REQUEST, "invalid_payload"));
        let err = to_webhook(&p, &url, false).await.unwrap_err().to_string();
        assert_eq!(err, "webhook returned HTTP 400 Bad Request: invalid_payload");
        *mock.status.lock() = Some((StatusCode::INTERNAL_SERVER_ERROR, ""));
        let err = to_webhook(&p, &url, false).await.unwrap_err().to_string();
        assert_eq!(err, "webhook returned HTTP 500 Internal Server Error");

        // Nothing is listening any more: a connection error that does not leak the secret path.
        server.abort();
        let _ = server.await;
        let err = format!("{:#}", to_webhook(&p, &url, false).await.unwrap_err());
        assert!(err.starts_with("webhook request failed"), "{err}");
        assert!(!err.contains("secret-token") && !err.contains("127.0.0.1"), "{err}");

        for bad in ["not a url", "ftp://example.com/x", "file:///C:/secret-token", ""] {
            let err = to_webhook(&p, bad, false).await.unwrap_err().to_string();
            assert!(err.contains("webhook URL") && !err.contains("secret-token"), "{err}");
        }
    }

    #[tokio::test]
    async fn local_only_refuses_remote_webhooks_before_connecting() {
        let tmp = tempfile::tempdir().unwrap();
        let p = payload(tmp.path());
        // 192.0.2.0/24 is reserved for documentation: a connection attempt would hang until the
        // timeout, so an immediate error shows that none was made.
        let started = std::time::Instant::now();
        for url in [
            "https://discord.com/api/webhooks/1/secret-token",
            "https://hooks.slack.com/services/T/B/secret-token",
            "http://192.0.2.1:9/hook/secret-token",
            "http://localhost.example.com/secret-token",
        ] {
            let err = to_webhook(&p, url, true).await.unwrap_err().to_string();
            assert!(err.contains("Local-Only"), "{err}");
            assert!(!err.contains("secret-token"), "{err}");
        }
        assert!(started.elapsed() < Duration::from_secs(2), "refused without touching the network");

        // Loopback targets still work in Local-Only mode.
        let (url, mock, server) = mock_server().await;
        to_webhook(&p, &url, true).await.unwrap();
        to_webhook(&p, &url.replace("127.0.0.1", "localhost"), true).await.unwrap();
        assert_eq!(mock.requests.lock().len(), 2);
        server.abort();
    }
}
