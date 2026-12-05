//! In-app updates from GitHub Releases.
//!
//! `check` asks the GitHub API for the newest published release of Snipa and compares its tag
//! with the running version. `install` downloads that release's NSIS installer, checks it
//! against the SHA-256 digest GitHub computed for the asset, then runs it silently and quits so
//! it can replace the app files; the app is started again once the installer is done.
//!
//! The UI never supplies a URL: `install` re-reads the release itself and only accepts an
//! installer hosted under this repository's release downloads.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::lifecycle;
use super::state::CoreRef;
use crate::ipc::*;

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/chco5320/Snipa/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/chco5320/Snipa/releases/download/";
/// An installer is ~25 MB; refuse anything absurd rather than fill the disk.
const MAX_INSTALLER_BYTES: u64 = 250 * 1024 * 1024;
const MAX_NOTES_CHARS: usize = 4000;

static INSTALLING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    /// `sha256:<hex>`; GitHub fills this in for every uploaded asset.
    #[serde(default)]
    digest: Option<String>,
}

fn client(read_timeout: Duration) -> Result<reqwest::Client, IpcError> {
    reqwest::Client::builder()
        .user_agent(concat!("Snipa/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(read_timeout)
        .build()
        .map_err(|e| IpcError::new("io", format!("could not start the HTTP client: {e}")))
}

fn guard_local_only(core: &CoreRef) -> Result<(), IpcError> {
    if core.settings.get().privacy.local_only {
        return Err(IpcError::new("local_only", "Local only mode is on, so Snipa will not contact GitHub. Turn it off in Privacy to check for updates."));
    }
    Ok(())
}

/// `v1.2.3`, `1.2.3-beta.1` and `1.2` all parse; anything else is not a version.
fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches(['v', 'V']).split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// The 64-hex-character SHA-256 out of a GitHub `digest` field.
fn digest_hex(digest: &str) -> Option<String> {
    let hex = digest.trim().strip_prefix("sha256:")?.to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

/// The NSIS installer among a release's assets, if it is hosted where we expect.
fn installer_asset(assets: &[GhAsset]) -> Option<&GhAsset> {
    assets.iter().find(|a| {
        let name = a.name.to_ascii_lowercase();
        name.ends_with("-setup.exe")
            && a.browser_download_url.starts_with(DOWNLOAD_PREFIX)
            && !a.name.is_empty()
            && a.name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    })
}

fn trim_notes(body: &str) -> String {
    let body = body.trim();
    if body.chars().count() <= MAX_NOTES_CHARS {
        return body.to_string();
    }
    let mut cut: String = body.chars().take(MAX_NOTES_CHARS).collect();
    cut.push('…');
    cut
}

async fn latest_release(core: &CoreRef) -> Result<(UpdateInfo, Option<GhAsset>), IpcError> {
    guard_local_only(core)?;
    let response = client(Duration::from_secs(15))?
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| IpcError::new("io", format!("Could not reach GitHub: {e}")))?;
    let status = response.status();
    let current = env!("CARGO_PKG_VERSION").to_string();
    if status == reqwest::StatusCode::NOT_FOUND {
        // No published release yet.
        let info = UpdateInfo { latest: current.clone(), current, available: false, installable: false, notes: String::new(), release_url: String::new(), size: 0 };
        return Ok((info, None));
    }
    if !status.is_success() {
        let hint = if status == reqwest::StatusCode::FORBIDDEN { " (GitHub is rate limiting this network; try again later)" } else { "" };
        return Err(IpcError::new("io", format!("GitHub answered {status}{hint}")));
    }
    let release: GhRelease = response.json().await.map_err(|e| IpcError::new("io", format!("GitHub sent an unreadable release: {e}")))?;
    let asset = installer_asset(&release.assets).cloned();
    let latest = release.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    let available = is_newer(&latest, &current);
    let info = UpdateInfo {
        installable: asset.is_some(),
        notes: trim_notes(release.body.as_deref().unwrap_or("")),
        release_url: release.html_url,
        size: asset.as_ref().map_or(0, |a| a.size),
        available,
        latest,
        current,
    };
    Ok((info, asset))
}

pub async fn check(core: &CoreRef) -> Result<UpdateInfo, IpcError> {
    latest_release(core).await.map(|(info, _)| info)
}

fn progress(core: &CoreRef, stage: &str, downloaded: u64, total: u64) {
    core.emit(EVT_UPDATE, UpdateProgress { stage: stage.to_string(), downloaded, total });
}

fn update_dir() -> PathBuf {
    std::env::temp_dir().join("snipa-update")
}

pub async fn install(core: &CoreRef) -> Result<(), IpcError> {
    if cfg!(debug_assertions) {
        return Err(IpcError::new("invalid", "In-app updates only run in installed (release) builds."));
    }
    if INSTALLING.swap(true, Ordering::SeqCst) {
        return Err(IpcError::new("conflict", "An update is already in progress."));
    }
    let result = run_install(core).await;
    if result.is_err() {
        INSTALLING.store(false, Ordering::SeqCst);
    }
    result
}

async fn run_install(core: &CoreRef) -> Result<(), IpcError> {
    let (info, asset) = latest_release(core).await?;
    if !info.available {
        return Err(IpcError::new("invalid", "Snipa is already up to date."));
    }
    let asset = asset.ok_or_else(|| IpcError::new("not_found", "That release has no Windows installer attached."))?;
    if asset.size == 0 || asset.size > MAX_INSTALLER_BYTES {
        return Err(IpcError::new("invalid", "The installer's size is not plausible."));
    }
    let expected = asset.digest.as_deref().and_then(digest_hex).ok_or_else(|| IpcError::new("invalid", "GitHub published no checksum for that installer, so Snipa will not run it."))?;

    let dir = update_dir();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| IpcError::new("io", format!("Could not create a temp folder: {e}")))?;
    let path = dir.join(&asset.name);

    progress(core, "downloading", 0, asset.size);
    let mut response = client(Duration::from_secs(30))?
        .get(&asset.browser_download_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| IpcError::new("io", format!("Download failed: {e}")))?;
    let mut file = std::fs::File::create(&path).map_err(|e| IpcError::new("io", format!("Could not write the installer: {e}")))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();
    while let Some(chunk) = response.chunk().await.map_err(|e| IpcError::new("io", format!("Download failed: {e}")))? {
        downloaded += chunk.len() as u64;
        if downloaded > asset.size.max(1) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(IpcError::new("invalid", "The download was larger than the release says."));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).map_err(|e| IpcError::new("io", format!("Could not write the installer: {e}")))?;
        if last_emit.elapsed() >= Duration::from_millis(120) {
            progress(core, "downloading", downloaded, asset.size);
            last_emit = Instant::now();
        }
    }
    file.flush().map_err(|e| IpcError::new("io", e.to_string()))?;
    drop(file);

    progress(core, "verifying", downloaded, asset.size);
    let actual: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if downloaded != asset.size || actual != expected {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(IpcError::new("invalid", "The download did not match its checksum, so it was discarded."));
    }

    progress(core, "installing", downloaded, asset.size);
    launch_installer(&path)?;
    tracing::info!(version = %info.latest, "update installer started; quitting");
    // Let the UI paint "installing" before the windows close.
    tokio::time::sleep(Duration::from_millis(400)).await;
    lifecycle::quit(core).await;
    Ok(())
}

/// Run the installer silently once this process is gone, then start Snipa again. `cmd` keeps
/// waiting for the installer (`start /wait`) so the relaunch only happens after it finishes.
#[cfg(windows)]
fn launch_installer(installer: &std::path::Path) -> Result<(), IpcError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let app = std::env::current_exe().map_err(|e| IpcError::new("io", e.to_string()))?;
    let script = format!("\"start /wait \"\" \"{}\" /S /UPDATE & start \"\" \"{}\"\"", installer.display(), app.display());
    std::process::Command::new("cmd.exe")
        .args(["/D", "/C"])
        .raw_arg(script)
        .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| IpcError::new("io", format!("Could not start the installer: {e}")))?;
    Ok(())
}

#[cfg(not(windows))]
fn launch_installer(_installer: &std::path::Path) -> Result<(), IpcError> {
    Err(IpcError::new("invalid", "In-app updates are Windows only."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str, url: &str) -> GhAsset {
        GhAsset { name: name.into(), size: 10, browser_download_url: url.into(), digest: None }
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("not-a-version", "0.1.0"));
        assert_eq!(parse_version("v2.3.4-beta.1+build"), Some((2, 3, 4)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn digest_must_be_a_sha256() {
        let hex = "a".repeat(64);
        assert_eq!(digest_hex(&format!("sha256:{hex}")), Some(hex.clone()));
        assert_eq!(digest_hex(&format!("SHA256:{hex}")), None);
        assert_eq!(digest_hex("sha256:abc"), None);
        assert_eq!(digest_hex(&format!("sha1:{hex}")), None);
    }

    #[test]
    fn only_a_repo_hosted_installer_is_accepted() {
        let good = format!("{DOWNLOAD_PREFIX}v0.1.1/Snipa_0.1.1_x64-setup.exe");
        let assets = vec![asset("notes.txt", &good), asset("Snipa_0.1.1_x64-setup.exe", "https://evil.example/Snipa_0.1.1_x64-setup.exe"), asset("Snipa_0.1.1_x64-setup.exe", &good)];
        assert_eq!(installer_asset(&assets).map(|a| a.browser_download_url.as_str()), Some(good.as_str()));
        assert!(installer_asset(&[asset("..\\x-setup.exe", &good)]).is_none());
        assert!(installer_asset(&[]).is_none());
    }
}
