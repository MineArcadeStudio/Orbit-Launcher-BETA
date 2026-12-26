//! Launcher self-update, with a beta channel.
//!
//! Stable releases come from the Orbit-Launcher repo, beta builds from Orbit-Launcher-BETA. Both
//! are signed with the same key (`plugins.updater.pubkey` in tauri.conf.json), so a beta build
//! is checked exactly like a stable one. A beta tester gets whichever of the two is newer, so a
//! stable release that overtakes the beta still reaches them; someone who leaves the beta while
//! on a beta build (`0.6.11-beta.1`) is offered the current stable release even though its
//! version number is lower.

use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{LauncherError, Result};
use crate::state::AppState;

pub const STABLE_FEED: &str = "https://github.com/MineArcadeStudio/Orbit-Launcher/releases/latest/download/latest.json";
pub const BETA_FEED: &str = "https://github.com/MineArcadeStudio/Orbit-Launcher-BETA/releases/latest/download/latest.json";

/// The update found by the last check, waiting for `updater_install`.
static PENDING: Mutex<Option<Update>> = Mutex::new(None);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
    /// From the beta repo.
    pub beta: bool,
    /// Older than this build: going back to stable after the beta.
    pub downgrade: bool,
}

fn fail(error: impl std::fmt::Display) -> LauncherError {
    LauncherError::msg(error.to_string())
}

fn parse(version: &str) -> Option<semver::Version> {
    semver::Version::parse(version.trim_start_matches('v')).ok()
}

/// Whether this build is a beta (its version has a pre-release part, like `0.6.11-beta.1`).
pub fn is_beta_build(version: &str) -> bool {
    parse(version).is_some_and(|v| !v.pre.is_empty())
}

async fn check_feed(app: &AppHandle, feed: &str, any_other_version: bool) -> Result<Option<Update>> {
    let url = feed.parse().map_err(fail)?;
    app.updater_builder()
        .endpoints(vec![url])
        .map_err(fail)?
        .version_comparator(move |current, remote| {
            if any_other_version { remote.version != current } else { remote.version > current }
        })
        .build()
        .map_err(fail)?
        .check()
        .await
        .or_else(|error| match error {
            // A release is being published: its update file is up but doesn't list this platform
            // yet (the builds for each platform finish one by one). Nothing to install yet.
            tauri_plugin_updater::Error::TargetsNotFound(_) | tauri_plugin_updater::Error::TargetNotFound(_) => {
                log::info!("updater: {feed} has no build for this platform yet");
                Ok(None)
            }
            error => Err(fail(error)),
        })
}

/// Of two possible updates, the newer one (a failed check counts as nothing found, unless
/// both failed).
fn newest(a: Result<Option<Update>>, b: Result<Option<Update>>) -> Result<Option<Update>> {
    match (a, b) {
        (Err(error), Err(_)) => Err(error),
        (Ok(found), Err(error)) | (Err(error), Ok(found)) => {
            log::warn!("updater: one feed failed: {error}");
            Ok(found)
        }
        (Ok(a), Ok(b)) => Ok(match (a, b) {
            (Some(a), Some(b)) => {
                if parse(&b.version) > parse(&a.version) { Some(b) } else { Some(a) }
            }
            (a, b) => a.or(b),
        }),
    }
}

#[tauri::command]
pub async fn updater_check(app: AppHandle, state: State<'_, AppState>) -> Result<Option<UpdateInfo>> {
    let beta_tester = state.settings.read().await.beta_tester;
    let current = app.package_info().version.to_string();
    let found = if beta_tester {
        newest(check_feed(&app, STABLE_FEED, false).await, check_feed(&app, BETA_FEED, false).await)?
    } else {
        // Leaving the beta: the stable release is the way back, newer or not.
        check_feed(&app, STABLE_FEED, is_beta_build(&current)).await?
    };
    let info = found.as_ref().map(|update| UpdateInfo {
        version: update.version.clone(),
        current_version: update.current_version.clone(),
        notes: update.body.clone(),
        beta: is_beta_build(&update.version),
        downgrade: parse(&update.version) < parse(&update.current_version),
    });
    *PENDING.lock().unwrap_or_else(|p| p.into_inner()) = found;
    Ok(info)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
}

/// Download the update the last check found (progress goes out as `updater://progress` events; the
/// plugin checks the signature), then install it.
///
/// Installed builds from 0.6.11-beta.3 on have Orbit Setup (`orbit-setup.exe`) next to the launcher:
/// the update is handed to a copy of it in a temporary folder, which shows the animated update
/// window, runs the installer silently once the launcher has quit and opens the launcher again.
/// Returns `"handoff"` then, and the launcher quits a moment later (after its own leaving animation).
/// Without Orbit Setup (dev builds) the plugin's own installer window does it, as before.
#[tauri::command]
pub async fn updater_install(app: AppHandle) -> Result<&'static str> {
    let update = PENDING
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| LauncherError::msg("Check for updates first."))?;
    let mut downloaded = 0u64;
    let events = app.clone();
    let bytes = update
        .download(
            move |chunk, total| {
                downloaded += chunk as u64;
                let _ = events.emit("updater://progress", Progress { downloaded, total });
            },
            || {},
        )
        .await
        .map_err(fail)?;

    #[cfg(windows)]
    match hand_off(&update, &bytes) {
        Ok(true) => {
            let quitting = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
                quitting.exit(0);
            });
            return Ok("handoff");
        }
        Ok(false) => {}
        Err(error) => log::warn!("updater: couldn't hand the update to Orbit Setup, using the plain installer: {error}"),
    }

    update.install(bytes).map_err(fail)?;
    Ok("installed")
}

/// Start Orbit Setup on the downloaded installer. `Ok(false)` when this build has no Orbit Setup.
#[cfg(windows)]
fn hand_off(update: &Update, bytes: &[u8]) -> std::io::Result<bool> {
    let exe = std::env::current_exe()?;
    let Some(setup) = exe.parent().map(|dir| dir.join("orbit-setup.exe")).filter(|p| p.exists()) else {
        return Ok(false);
    };
    // A zipped installer (older bundler settings) is left to the plugin, which unzips it.
    if bytes.starts_with(b"PK") {
        return Ok(false);
    }
    let dir = std::env::temp_dir().join(format!("orbit-update-{}", update.version));
    std::fs::create_dir_all(&dir)?;
    let installer_path = dir.join(format!("Orbit Launcher {} installer.exe", update.version));
    std::fs::write(&installer_path, bytes)?;
    // Run Orbit Setup from the temporary folder: the installer replaces the one next to the launcher.
    let setup_copy = dir.join("orbit-setup.exe");
    std::fs::copy(&setup, &setup_copy)?;
    std::process::Command::new(&setup_copy)
        .arg("--update")
        .arg(&installer_path)
        .args(["--from", &update.current_version, "--to", &update.version])
        .args(["--wait-pid", &std::process::id().to_string()])
        .current_dir(&dir)
        .spawn()?;
    log::info!("updater: handed {} to Orbit Setup", update.version);
    Ok(true)
}

/// Restart into the installed update.
#[tauri::command]
pub fn app_relaunch(app: AppHandle) {
    app.restart();
}

// ---------- for the native front end ----------
//
// The native app has no Tauri updater plugin, so it reads the same public `latest.json` feeds
// itself, downloads this platform's installer from the public GitHub release (no token), checks it
// against the SHA-256 digest GitHub publishes for the asset and against the release signature (the
// same key and rules as the updater plugin), and runs it only when the player says so.

/// A newer launcher found by [`native_check`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeUpdate {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub beta: bool,
    pub downgrade: bool,
    /// This platform's installer, as the feed lists it (a GitHub release asset URL).
    pub asset_url: String,
    /// The installer's signature, from the feed.
    #[serde(skip)]
    pub signature: String,
}

#[derive(serde::Deserialize)]
struct Feed {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    pub_date: Option<String>,
    #[serde(default)]
    platforms: std::collections::HashMap<String, FeedPlatform>,
}

#[derive(serde::Deserialize)]
struct FeedPlatform {
    url: String,
    #[serde(default)]
    signature: String,
}

/// Is this installer signed with Orbit's release key, for exactly this version? The key is the one in
/// tauri.conf.json; the version is part of what's signed, so an old installer can't pass as a new one.
fn check_signature(installer: &[u8], signature: &str, version: &str) -> std::result::Result<(), String> {
    use base64::Engine;
    let text = |b64: &str| {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|e| e.to_string())?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    };
    let conf: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json")).map_err(|e| e.to_string())?;
    let key = conf.pointer("/plugins/updater/pubkey").and_then(|v| v.as_str()).ok_or("no release key")?;
    let key = minisign_verify::PublicKey::decode(&text(key)?).map_err(|e| e.to_string())?;
    let signature = minisign_verify::Signature::decode(&text(signature)?).map_err(|e| e.to_string())?;
    key.verify(installer, &signature, true).map_err(|e| e.to_string())?;
    let signed_for = signature.trusted_comment().split('\t').find_map(|part| part.strip_prefix("version:"));
    if signed_for != Some(version) {
        return Err(format!("signed for version {signed_for:?}, not {version}"));
    }
    Ok(())
}

/// The feed's keys for this platform, the installer kind first (as the updater plugin picks them).
fn platform_keys() -> Vec<String> {
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = std::env::consts::ARCH;
    let base = format!("{os}-{arch}");
    let kind = match os {
        "windows" => Some("nsis"),
        "linux" => Some("appimage"),
        _ => None,
    };
    kind.map(|k| format!("{base}-{k}")).into_iter().chain([base]).collect()
}

/// Only the launcher's own public release repos.
const RELEASE_REPOS: [&str; 2] = ["MineArcadeStudio/Orbit-Launcher/", "MineArcadeStudio/Orbit-Launcher-BETA/"];

fn trusted_asset_api_url(url: &str) -> bool {
    RELEASE_REPOS.iter().any(|repo| url.starts_with(&format!("https://api.github.com/repos/{repo}releases/assets/")))
}

fn trusted_download_url(url: &str) -> bool {
    RELEASE_REPOS.iter().any(|repo| url.starts_with(&format!("https://github.com/{repo}releases/download/")))
}

async fn native_feed(state: &AppState, feed: &str, current: &str, any_other_version: bool) -> Result<Option<NativeUpdate>> {
    let feed: Feed = crate::core::download::get_json(&state.http, feed).await?;
    let (Some(remote), Some(here)) = (parse(&feed.version), parse(current)) else {
        return Err(LauncherError::msg("The update feed has a version this launcher can't read."));
    };
    let wanted = if any_other_version { remote != here } else { remote > here };
    if !wanted {
        return Ok(None);
    }
    // Still being published: no build for this platform yet.
    let Some((asset_url, signature)) = platform_keys().iter().find_map(|k| feed.platforms.get(k)).map(|p| (p.url.clone(), p.signature.clone())) else {
        log::info!("updater: {} has no build for this platform yet", feed.version);
        return Ok(None);
    };
    Ok(Some(NativeUpdate {
        beta: is_beta_build(&feed.version),
        downgrade: remote < here,
        version: feed.version,
        current_version: current.to_string(),
        notes: feed.notes,
        pub_date: feed.pub_date,
        asset_url,
        signature,
    }))
}

/// [`updater_check`] for the native app: the same feeds and channel rules, `current` being the
/// running build's version.
pub async fn native_check(state: &AppState, current: &str) -> Result<Option<NativeUpdate>> {
    let beta_tester = state.settings.read().await.beta_tester;
    if !beta_tester {
        return native_feed(state, STABLE_FEED, current, is_beta_build(current)).await;
    }
    let (a, b) = (native_feed(state, STABLE_FEED, current, false).await, native_feed(state, BETA_FEED, current, false).await);
    match (a, b) {
        (Err(error), Err(_)) => Err(error),
        (Ok(found), Err(error)) | (Err(error), Ok(found)) => {
            log::warn!("updater: one feed failed: {error}");
            Ok(found)
        }
        (Ok(Some(a)), Ok(Some(b))) => Ok(Some(if parse(&b.version) > parse(&a.version) { b } else { a })),
        (Ok(a), Ok(b)) => Ok(a.or(b)),
    }
}

#[derive(serde::Deserialize)]
struct AssetInfo {
    name: String,
    size: u64,
    #[serde(default)]
    digest: Option<String>,
    browser_download_url: String,
}

/// Download the update's installer into a temporary folder and check it. `progress(downloaded, total)`
/// is called as it comes in. Returns the installer's path.
pub async fn native_download(
    state: &AppState,
    update: &NativeUpdate,
    progress: impl Fn(u64, Option<u64>),
) -> Result<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    if !trusted_asset_api_url(&update.asset_url) {
        return Err(LauncherError::msg("This update isn't from Orbit's releases, so it wasn't downloaded."));
    }
    let asset: AssetInfo = state
        .http
        .get(&update.asset_url)
        .header("User-Agent", crate::USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()
        .map_err(fail)?
        .json()
        .await?;
    let expected = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| LauncherError::msg("This update can't be checked, so it wasn't downloaded. Get it from GitHub instead."))?;
    if !crate::core::path_security::is_safe_filename(&asset.name) || !trusted_download_url(&asset.browser_download_url) {
        return Err(LauncherError::msg("This update isn't from Orbit's releases, so it wasn't downloaded."));
    }

    let dir = std::env::temp_dir().join(format!("orbit-update-{}", update.version.replace(['/', '\\'], "")));
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(&asset.name);
    // Already downloaded and intact: nothing to do.
    if dest.is_file() {
        if let Ok(bytes) = std::fs::read(&dest) {
            if format!("{:x}", Sha256::digest(&bytes)) == expected && check_signature(&bytes, &update.signature, &update.version).is_ok() {
                progress(asset.size, Some(asset.size));
                return Ok(dest);
            }
        }
    }
    let part = dir.join(format!("{}.part", asset.name));
    let mut response = state
        .http
        .get(&asset.browser_download_url)
        .header("User-Agent", crate::USER_AGENT)
        .timeout(std::time::Duration::from_secs(900))
        .send()
        .await?
        .error_for_status()
        .map_err(fail)?;
    let total = response.content_length().or(Some(asset.size)).filter(|t| *t > 0);
    let mut file = std::fs::File::create(&part)?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    progress(0, total);
    while let Some(chunk) = response.chunk().await? {
        file.write_all(&chunk)?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        progress(downloaded, total);
    }
    file.flush()?;
    drop(file);
    if format!("{:x}", hasher.finalize()) != expected {
        let _ = std::fs::remove_file(&part);
        return Err(LauncherError::msg("The download was damaged. Try again."));
    }
    if let Err(why) = check_signature(&std::fs::read(&part)?, &update.signature, &update.version) {
        log::error!("updater: {} has a bad signature: {why}", asset.name);
        let _ = std::fs::remove_file(&part);
        return Err(LauncherError::msg("This update isn't signed by Orbit, so it wasn't installed."));
    }
    let _ = std::fs::remove_file(&dest);
    std::fs::rename(&part, &dest)?;
    log::info!("updater: downloaded {} for {}", asset.name, update.version);
    Ok(dest)
}

/// Start a downloaded installer. On Windows it runs (through Orbit Setup when the launcher has it,
/// like the regular update) and the launcher should quit, returning `true`; elsewhere its folder opens.
pub fn native_run_installer(installer: &std::path::Path, from: &str, to: &str) -> Result<bool> {
    let dir = installer.parent().ok_or_else(|| LauncherError::msg("The installer has no folder."))?;
    if !installer.starts_with(std::env::temp_dir()) || !installer.is_file() {
        return Err(LauncherError::msg("The installer isn't where the launcher put it. Download the update again."));
    }
    #[cfg(windows)]
    {
        let setup = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|d| d.join("orbit-setup.exe")))
            .filter(|p| p.exists());
        if let Some(setup) = setup {
            let copy = dir.join("orbit-setup.exe");
            std::fs::copy(&setup, &copy)?;
            std::process::Command::new(&copy)
                .arg("--update")
                .arg(installer)
                .args(["--from", from, "--to", to])
                .args(["--wait-pid", &std::process::id().to_string()])
                .current_dir(dir)
                .spawn()?;
        } else {
            std::process::Command::new(installer).current_dir(dir).spawn()?;
        }
        log::info!("updater: started the installer for {to}");
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        let _ = (from, to);
        tauri_plugin_opener::reveal_item_in_dir(installer).map_err(fail)?;
        Ok(false)
    }
}

/// Open a web page in the browser (http and https only).
pub fn native_open_url(url: &str) -> Result<()> {
    let url = url.trim();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(LauncherError::msg("Only http:// and https:// links can be opened."));
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the real beta feed: the published installer passes; a changed one, or the same one
    /// offered as another version, doesn't. Needs the network: `cargo test --lib -- --ignored signature`.
    #[tokio::test]
    #[ignore]
    async fn published_signature_is_checked() {
        let http = reqwest::Client::builder().user_agent(crate::USER_AGENT).build().unwrap();
        let feed: Feed = http.get(BETA_FEED).send().await.unwrap().json().await.unwrap();
        let p = &feed.platforms["windows-x86_64"];
        let mut bytes = http.get(&p.url).header("Accept", "application/octet-stream").send().await.unwrap().bytes().await.unwrap().to_vec();
        assert!(bytes.len() > 1_000_000);
        check_signature(&bytes, &p.signature, &feed.version).unwrap();
        assert!(check_signature(&bytes, &p.signature, "9.9.9").is_err());
        assert!(check_signature(&bytes, "", &feed.version).is_err());
        bytes[1000] ^= 1;
        assert!(check_signature(&bytes, &p.signature, &feed.version).is_err());
    }

    #[test]
    fn native_update_urls_are_checked() {
        assert!(trusted_asset_api_url("https://api.github.com/repos/MineArcadeStudio/Orbit-Launcher/releases/assets/1"));
        assert!(trusted_asset_api_url("https://api.github.com/repos/MineArcadeStudio/Orbit-Launcher-BETA/releases/assets/1"));
        assert!(!trusted_asset_api_url("https://api.github.com/repos/MineArcadeStudio/Orbit-Launcher-EVIL/releases/assets/1"));
        assert!(!trusted_asset_api_url("https://example.com/repos/MineArcadeStudio/Orbit-Launcher/releases/assets/1"));
        assert!(trusted_download_url("https://github.com/MineArcadeStudio/Orbit-Launcher/releases/download/v0.6.11/x.exe"));
        assert!(!trusted_download_url("https://github.com/someone/Orbit-Launcher/releases/download/v0.6.11/x.exe"));
        assert!(platform_keys().len() >= 1);
    }

    #[test]
    fn beta_builds_are_told_apart() {
        assert!(is_beta_build("0.6.11-beta.1"));
        assert!(is_beta_build("v1.1.12-beta.2"));
        assert!(!is_beta_build("0.6.10"));
        assert!(!is_beta_build("nonsense"));
        // A stable release of the same number is newer than its betas.
        assert!(parse("0.6.11") > parse("0.6.11-beta.3"));
        assert!(parse("0.6.11-beta.10") > parse("0.6.11-beta.9"));
    }
}
