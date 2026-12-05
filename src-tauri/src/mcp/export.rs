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
