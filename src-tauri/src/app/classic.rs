//! Classic Snipping Tool mode (PRD §8): freeze, select, clipboard, auto-save, toast, and the
//! snip operations behind the editor, pins and the Ask AI bridge. No AI sits in the capture path.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use tauri_plugin_dialog::DialogExt;

use super::sessions::{self, GenRequest};
use super::state::{CoreRef, PendingSelection, SelectionPurpose};
use super::webviews;
use crate::imaging::{self, Frame};
use crate::ipc::*;
use crate::storage::db::{NewSnip, NewThread, NewTurn};
use crate::storage::paths::Paths;
use crate::win32::ocr;
use crate::win32::overlay::{SelectionMode, SelectionShape};

fn io(e: impl std::fmt::Display) -> IpcError {
    IpcError::new("io", e.to_string())
}

async fn blocking<T, F>(f: F) -> IpcResult<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f).await.map_err(IpcError::internal)
}

/// Start a classic snip. `None` arguments use the saved classic settings.
pub async fn start(core: &CoreRef, mode: Option<ClassicMode>, delay_s: Option<u32>) -> IpcResult<()> {
    let trigger = Instant::now();
    let settings = core.settings.get().classic;
    let mode = mode.unwrap_or(settings.mode);
    let delay = delay_s.unwrap_or(settings.delay_s).min(10);
    if delay > 0 {
        tokio::time::sleep(Duration::from_secs(delay as u64)).await;
    }
    let trigger = if delay > 0 { Instant::now() } else { trigger };
    match mode {
        ClassicMode::Fullscreen => {
            let engine = core.capture.clone();
            let (frame, _) = blocking(move || engine.capture_virtual_screen()).await?.map_err(io)?;
            store_snip(core, frame, mode).await.map(|_| ())
        }
        ClassicMode::Rect => sessions::begin_selection(core, SelectionPurpose::Classic(mode), SelectionMode::Rect, trigger).await,
        ClassicMode::Freeform => sessions::begin_selection(core, SelectionPurpose::Classic(mode), SelectionMode::Freeform, trigger).await,
        ClassicMode::Window => sessions::begin_selection(core, SelectionPurpose::Classic(mode), SelectionMode::Window, trigger).await,
    }
}

/// The user finished selecting on the frozen overlay: cut the snip out of the frozen frame.
pub async fn finish_selection(core: &CoreRef, selection: PendingSelection, rect: PhysRect, shape: SelectionShape, mode: ClassicMode) -> IpcResult<()> {
    let (ox, oy) = selection.origin;
    let frozen = selection.frozen;
    let frame = blocking(move || {
        let mut frame = frozen.crop(PhysRect::new(rect.x - ox, rect.y - oy, rect.w, rect.h));
        if let SelectionShape::Freeform(points) = &shape {
            let local: Vec<(i32, i32)> = points.iter().map(|(x, y)| (x - rect.x, y - rect.y)).collect();
            frame.mask_polygon(&local);
        }
        frame
    })
    .await?;
    if frame.width == 0 || frame.height == 0 {
        return Ok(());
    }
    store_snip(core, frame, mode).await.map(|_| ())
}

/// Blend transparent pixels (freeform snips) onto white, for targets without alpha.
pub fn flatten(frame: &mut Frame) {
    for px in frame.bgra.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * a + 255 * (255 - a)) / 255) as u8;
            }
            px[3] = 255;
        }
    }
}

fn copy_image(frame: &Frame) -> anyhow::Result<()> {
    let mut flat = frame.clone();
    flatten(&mut flat);
    let mut rgba = flat.bgra;
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let mut clipboard = arboard::Clipboard::new()?;
    clipboard.set_image(arboard::ImageData { width: frame.width as usize, height: frame.height as usize, bytes: Cow::Owned(rgba) })?;
    Ok(())
}

/// `Screenshot 2026-12-04 141502.png` in `dir`, numbered when the name is taken.
fn auto_save_path(dir: &Path) -> PathBuf {
    let stem = format!("Screenshot {}", chrono::Local::now().format("%Y-%m-%d %H%M%S"));
    let mut path = dir.join(format!("{stem}.png"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}).png"));
        n += 1;
    }
    path
}

/// Clipboard first (so paste works at once), then the files, the history row and the toast.
pub async fn store_snip(core: &CoreRef, frame: Frame, mode: ClassicMode) -> IpcResult<Snip> {
    let settings = core.settings.get().classic;
    let snips_dir = core.paths.snips();
    let db = core.db.clone();
    let show_toast = settings.show_toast;
    let snip = blocking(move || -> anyhow::Result<Snip> {
        if settings.auto_copy {
            if let Err(e) = copy_image(&frame) {
                tracing::warn!("clipboard copy failed: {e}");
            }
        }
        let png = imaging::encode(&frame, ImageFormat::Png)?;
        let path = Paths::unique_file(&snips_dir, "snip", "png");
        std::fs::write(&path, &png.bytes)?;
        let mut saved_path = None;
        if settings.auto_save {
            let dir = if settings.save_dir.trim().is_empty() { Paths::default_screenshots_dir() } else { PathBuf::from(settings.save_dir.trim()) };
            let target = std::fs::create_dir_all(&dir).map(|_| auto_save_path(&dir));
            match target.and_then(|target| std::fs::write(&target, &png.bytes).map(|_| target)) {
                Ok(target) => saved_path = Some(target.to_string_lossy().into_owned()),
                Err(e) => tracing::warn!("auto save failed: {e}"),
            }
        }
        db.add_snip(NewSnip { path: path.to_string_lossy().into_owned(), width: frame.width, height: frame.height, mode, saved_path })
    })
    .await?
    .map_err(io)?;
    if show_toast {
        let payload = ToastPayload { snip: snip.clone() };
        *core.toast.lock() = Some(payload.clone());
        webviews::show_toast(core);
        core.emit(EVT_TOAST, payload);
    }
    core.emit(EVT_HISTORY, ());
    tracing::info!(snip = snip.id, ?mode, "snip stored");
    Ok(snip)
}

pub fn dismiss_toast(core: &CoreRef) {
    *core.toast.lock() = None;
    webviews::hide_label(core, webviews::TOAST);
}

pub fn get_snip(core: &CoreRef, snip_id: i64) -> IpcResult<Snip> {
    core.db.get_snip(snip_id)?.ok_or_else(|| IpcError::not_found("snip"))
}

fn decode_base64_png(data: &str) -> IpcResult<Vec<u8>> {
    let payload = data.rsplit_once("base64,").map(|(_, b)| b).unwrap_or(data).trim();
    base64::engine::general_purpose::STANDARD.decode(payload).map_err(|e| IpcError::new("invalid", format!("bad image data: {e}")))
}

/// The edited image when the editor sent one, otherwise the stored snip.
async fn snip_frame(core: &CoreRef, snip_id: i64, png_base64: Option<String>) -> IpcResult<(Snip, Frame)> {
    let snip = get_snip(core, snip_id)?;
    let path = PathBuf::from(&snip.path);
    let frame = blocking(move || -> IpcResult<Frame> {
        match png_base64.filter(|b| !b.is_empty()) {
            Some(data) => imaging::decode(&decode_base64_png(&data)?).map_err(io),
            None => imaging::load(&path).map_err(io),
        }
    })
    .await??;
    Ok((snip, frame))
}

/// Local OCR of a snip ("Copy all text"). The text is kept so History can search it.
pub async fn ocr_snip(core: &CoreRef, snip_id: i64) -> IpcResult<OcrResult> {
    let (_, frame) = snip_frame(core, snip_id, None).await?;
    let result = blocking(move || ocr::recognize(&frame)).await?.map_err(|e| IpcError::new("io", format!("Text recognition is not available: {e:#}")))?;
    core.db.set_snip_ocr(snip_id, &result.text)?;
    Ok(result)
}

/// Quick Redact: boxes of emails, phone numbers and card numbers found by local OCR.
pub async fn detect_pii(core: &CoreRef, snip_id: i64) -> IpcResult<Vec<Redaction>> {
    let (_, frame) = snip_frame(core, snip_id, None).await?;
    blocking(move || ocr::recognize(&frame).map(|result| ocr::find_pii(&result))).await?.map_err(|e| IpcError::new("io", format!("Text recognition is not available: {e:#}")))
}

/// Overwrite the snip (and its auto-saved copy) with the edited image.
pub async fn save_edit(core: &CoreRef, snip_id: i64, png_base64: String) -> IpcResult<Snip> {
    let snip = get_snip(core, snip_id)?;
    let (path, saved) = (PathBuf::from(&snip.path), snip.saved_path.clone().map(PathBuf::from));
    let (width, height) = blocking(move || -> IpcResult<(u32, u32)> {
        let bytes = decode_base64_png(&png_base64)?;
        let frame = imaging::decode(&bytes).map_err(io)?;
        std::fs::write(&path, &bytes).map_err(io)?;
        if let Some(saved) = saved.filter(|p| p.exists()) {
            let _ = std::fs::write(saved, &bytes);
        }
        Ok((frame.width, frame.height))
    })
    .await??;
    core.db.set_snip_size(snip_id, width, height)?;
    // The old recognised text may hold what was just redacted.
    core.db.set_snip_ocr(snip_id, "")?;
    core.media_cache.lock().retain(|(p, _)| p != &snip.path);
    core.emit(EVT_HISTORY, ());
    get_snip(core, snip_id)
}

fn extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpg => "jpg",
        ImageFormat::Gif => "gif",
        ImageFormat::Webp => "webp",
    }
}

/// Save As with the native dialog. Returns the path written, or `None` when cancelled.
pub async fn export_snip(core: &CoreRef, parent: Option<tauri::WebviewWindow>, snip_id: i64, format: ImageFormat, png_base64: Option<String>) -> IpcResult<Option<String>> {
    let (_, mut frame) = snip_frame(core, snip_id, png_base64).await?;
    let ext = extension(format);
    let app = core.app.clone();
    let name = format!("Screenshot {}.{ext}", chrono::Local::now().format("%Y-%m-%d %H%M%S"));
    let picked = blocking(move || {
        let mut dialog = app.dialog().file().set_title("Save snip").set_file_name(name).add_filter(ext.to_uppercase(), &[ext]);
        if let Some(parent) = &parent {
            dialog = dialog.set_parent(parent);
        }
        dialog.blocking_save_file().and_then(|file| file.into_path().ok())
    })
    .await?;
    let Some(mut path) = picked else { return Ok(None) };
    let has_ext = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(ext) || (ext == "jpg" && e.eq_ignore_ascii_case("jpeg")));
    if !has_ext {
        path.as_mut_os_string().push(format!(".{ext}"));
    }
    let written = path.clone();
    blocking(move || {
        if !matches!(format, ImageFormat::Png | ImageFormat::Webp) {
            flatten(&mut frame);
        }
        imaging::save(&frame, &path)
    })
    .await?
    .map_err(io)?;
    Ok(Some(written.to_string_lossy().into_owned()))
}

pub async fn copy_snip(core: &CoreRef, snip_id: i64, png_base64: Option<String>) -> IpcResult<()> {
    let (_, frame) = snip_frame(core, snip_id, png_base64).await?;
    blocking(move || copy_image(&frame)).await?.map_err(io)
}

pub fn pin_snip(core: &CoreRef, snip_id: i64) -> IpcResult<()> {
    let snip = get_snip(core, snip_id)?;
    webviews::open_pin(core, snip_id, snip.width, snip.height)?;
    Ok(())
}

/// Bridge a classic snip into an Agent Chat Panel (PRD §8.1 "Ask AI").
pub async fn ask_ai(core: &CoreRef, snip_id: i64) -> IpcResult<()> {
    let (snip, mut frame) = snip_frame(core, snip_id, None).await?;
    let settings = core.settings.get();
    let vision = settings.vision.clone();
    let redact = settings.privacy.pre_send_redaction;
    let image = blocking(move || -> anyhow::Result<_> {
        if redact {
            ocr::redact_frame(&mut frame).map_err(|e| anyhow::anyhow!("Pre-send redaction is on, but local OCR failed: {e}"))?;
        }
        imaging::optimize_for_upload(&frame, &vision)
    })
    .await?
    .map_err(io)?;
    let provider = settings.providers.default_provider;
    let model = settings.providers.model(provider, settings.providers.default_tier);
    let protocol = settings.default_protocol.clone();
    let thread_id = core.db.create_thread(NewThread {
        title: format!("Snip {}", chrono::Local::now().format("%b %-d, %H:%M")),
        color: settings.accent.clone(),
        protocol: protocol.clone(),
        provider,
        model: model.clone(),
    })?;
    // The thread keeps its own copy, so deleting the snip later does not break the thread.
    let path = Paths::unique_file(&core.paths.captures(), "snip", "png");
    let media = MediaRef { path: path.to_string_lossy().into_owned(), mime: image.mime.to_string(), width: image.width, height: image.height, t_ms: None };
    let bytes = Arc::new(image.bytes);
    core.cache_media(media.path.clone(), bytes.clone());
    blocking(move || std::fs::write(&path, &*bytes)).await?.map_err(io)?;
    core.db.add_turn(
        thread_id,
        NewTurn { role: Role::User, kind: TurnKind::Capture, text: String::new(), media: vec![media], clip_path: None, status: TurnStatus::Done, model: None, parent_turn_id: None },
    )?;
    let answer_turn_id = core.db.add_turn(
        thread_id,
        NewTurn { role: Role::Assistant, kind: TurnKind::Answer, text: String::new(), media: Vec::new(), clip_path: None, status: TurnStatus::Pending, model: Some(model.clone()), parent_turn_id: None },
    )?;
    sessions::open_thread(core, thread_id)?;
    sessions::start_generation(core, GenRequest { thread_id, window_id: None, answer_turn_id, provider, model, protocol, deliver: false, trigger: None, folder_context: None, folder_output: None });
    core.emit(EVT_THREAD, ThreadChanged { thread_id, window_id: None });
    core.emit(EVT_HISTORY, ());
    tracing::info!(snip = snip.id, thread_id, "ask ai");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_blends_transparent_pixels_onto_white() {
        let mut frame = Frame { width: 3, height: 1, bgra: vec![10, 20, 30, 255, 10, 20, 30, 0, 0, 0, 0, 128] };
        flatten(&mut frame);
        assert_eq!(frame.pixel(0, 0), [10, 20, 30, 255]);
        assert_eq!(frame.pixel(1, 0), [255, 255, 255, 255]);
        assert_eq!(frame.pixel(2, 0), [127, 127, 127, 255]);
    }

    #[test]
    fn base64_accepts_bare_and_data_url_payloads() {
        assert_eq!(decode_base64_png("aGk=").unwrap(), b"hi");
        assert_eq!(decode_base64_png("data:image/png;base64,aGk=").unwrap(), b"hi");
        assert_eq!(decode_base64_png("***").unwrap_err().code, "invalid");
    }

    #[test]
    fn auto_save_names_do_not_collide() {
        let tmp = tempfile::tempdir().unwrap();
        let first = auto_save_path(tmp.path());
        std::fs::write(&first, b"x").unwrap();
        let second = auto_save_path(tmp.path());
        assert_ne!(first, second);
        assert!(first.file_name().unwrap().to_string_lossy().starts_with("Screenshot "));
    }
}
