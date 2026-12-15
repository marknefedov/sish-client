use anyhow::{Context, Result, anyhow, bail};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const GITHUB_REPO: &str = "marknefedov/sish-client";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Environment variables honored to disable automatic updates (standard conventions used by
/// Homebrew/Scoop/Chocolatey wrappers, Claude Code, and CLI/desktop developer tools).
pub const DISABLE_AUTO_UPDATE_ENV_VARS: &[&str] = &[
    "SISH_CLIENT_DISABLE_AUTO_UPDATE",
    "DISABLE_AUTOUPDATER",
    "DISABLE_AUTO_UPDATE",
    "NO_UPDATE_NOTIFIER",
];

/// Marker file name that package managers (Scoop, Chocolatey, Homebrew) or users can place
/// beside the binary or inside the config directory to suppress built-in auto-updates.
pub const NO_AUTO_UPDATE_MARKER: &str = ".no-auto-update";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoUpdateDisableReason {
    EnvVar(&'static str),
    ScoopInstall,
    MarkerFile(PathBuf),
    ConfigDisabled,
}

impl AutoUpdateDisableReason {
    pub fn description(&self) -> String {
        match self {
            AutoUpdateDisableReason::EnvVar(var) => format!("disabled via {var}"),
            AutoUpdateDisableReason::ScoopInstall => "managed by Scoop".to_string(),
            AutoUpdateDisableReason::MarkerFile(_) => {
                format!("disabled via {NO_AUTO_UPDATE_MARKER}")
            }
            AutoUpdateDisableReason::ConfigDisabled => "disabled in config".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub release_url: String,
    pub installer_name: Option<String>,
    pub installer_url: Option<String>,
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Disabled(String),
    SparkleManaged,
    Checking,
    UpToDate,
    Available(AvailableUpdate),
    Downloading(String),
    Error(String),
}

fn is_truthy_env(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return false;
    }
    !matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Checks whether automatic updates are disabled by environment variable, Scoop install path,
/// `.no-auto-update` marker file, or `config.auto_update == false`.
pub fn detect_auto_update_disabled(
    config_auto_update: bool,
    config_dir: Option<&Path>,
) -> Option<AutoUpdateDisableReason> {
    let exe_path = std::env::current_exe().ok();
    detect_auto_update_disabled_with(
        config_auto_update,
        exe_path.as_deref(),
        config_dir,
        |key| std::env::var(key).ok(),
    )
}

fn detect_auto_update_disabled_with<F>(
    config_auto_update: bool,
    exe_path: Option<&Path>,
    config_dir: Option<&Path>,
    get_env: F,
) -> Option<AutoUpdateDisableReason>
where
    F: Fn(&str) -> Option<String>,
{
    for &var in DISABLE_AUTO_UPDATE_ENV_VARS {
        if let Some(val) = get_env(var)
            && is_truthy_env(&val)
        {
            return Some(AutoUpdateDisableReason::EnvVar(var));
        }
    }

    if let Some(exe) = exe_path {
        if is_scoop_path(exe) {
            return Some(AutoUpdateDisableReason::ScoopInstall);
        }
        if let Some(parent) = exe.parent() {
            let marker = parent.join(NO_AUTO_UPDATE_MARKER);
            if marker.exists() {
                return Some(AutoUpdateDisableReason::MarkerFile(marker));
            }
        }
    }

    if let Some(dir) = config_dir {
        let marker = dir.join(NO_AUTO_UPDATE_MARKER);
        if marker.exists() {
            return Some(AutoUpdateDisableReason::MarkerFile(marker));
        }
    }

    if !config_auto_update {
        return Some(AutoUpdateDisableReason::ConfigDisabled);
    }

    None
}

fn is_scoop_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    normalized.contains("/scoop/apps/")
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

fn parse_version(tag: &str) -> Option<Version> {
    let cleaned = tag.trim().trim_start_matches(['v', 'V']);
    Version::parse(cleaned).ok()
}

pub fn is_newer_version(latest_tag: &str, current_version: &str) -> bool {
    match (parse_version(latest_tag), parse_version(current_version)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// Checks GitHub Releases for a newer version of `sish-client`.
pub async fn check_github_release() -> Result<Option<AvailableUpdate>> {
    let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(format!("sish-client/{CURRENT_VERSION}"))
        .build()
        .context("failed to build HTTP client for update check")?;

    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("failed to query GitHub releases")?;

    if !resp.status().is_success() {
        bail!("GitHub API returned HTTP {}", resp.status());
    }

    let release: GitHubRelease = resp
        .json()
        .await
        .context("failed to parse GitHub release JSON")?;

    if release.draft || release.prerelease {
        return Ok(None);
    }

    if !is_newer_version(&release.tag_name, CURRENT_VERSION) {
        return Ok(None);
    }

    let preferred_installer = if cfg!(target_os = "windows") {
        release
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("sish-client-windows-x64-setup.exe"))
            .or_else(|| {
                release
                    .assets
                    .iter()
                    .find(|a| a.name.ends_with("-setup.exe"))
            })
    } else if cfg!(target_os = "macos") {
        release
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("sish-client-macos-arm64.dmg"))
    } else {
        None
    };

    let checksums = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"));

    Ok(Some(AvailableUpdate {
        version: release.tag_name.trim_start_matches(['v', 'V']).to_string(),
        release_url: release.html_url,
        installer_name: preferred_installer.map(|a| a.name.clone()),
        installer_url: preferred_installer.map(|a| a.browser_download_url.clone()),
        checksums_url: checksums.map(|a| a.browser_download_url.clone()),
    }))
}

/// Parses a standard `sha256sum` text file (`<hex>  <filename>`) and finds the expected digest
/// for `asset_name`.
pub fn find_expected_sha256(checksums_text: &str, asset_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name.eq_ignore_ascii_case(asset_name) && hash.len() == 64 {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Downloads the Windows Inno Setup installer, strictly verifies its SHA-256 against
/// `SHA256SUMS.txt`, and spawns it silently (`/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`).
/// Returns `Ok(true)` if the installer was launched and the caller should quit cleanly, or
/// `Ok(false)` if we fell back to opening the release page in the browser.
pub async fn download_and_install_update(update: &AvailableUpdate) -> Result<bool> {
    #[cfg(target_os = "windows")]
    {
        let (Some(asset_name), Some(asset_url), Some(sums_url)) = (
            update.installer_name.as_deref(),
            update.installer_url.as_deref(),
            update.checksums_url.as_deref(),
        ) else {
            let _ = open::that(&update.release_url);
            return Ok(false);
        };

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(180))
            .user_agent(format!("sish-client/{CURRENT_VERSION}"))
            .build()
            .context("failed to build HTTP client")?;

        let sums_text = client
            .get(sums_url)
            .send()
            .await
            .context("failed to download SHA256SUMS.txt")?
            .error_for_status()
            .context("SHA256SUMS.txt returned HTTP error")?
            .text()
            .await
            .context("failed to read SHA256SUMS.txt")?;

        let expected_hash = find_expected_sha256(&sums_text, asset_name).ok_or_else(|| {
            anyhow!("SHA256SUMS.txt does not contain a checksum for {asset_name}")
        })?;

        let installer_bytes = client
            .get(asset_url)
            .send()
            .await
            .context("failed to download Windows installer")?
            .error_for_status()
            .context("Windows installer download returned HTTP error")?
            .bytes()
            .await
            .context("failed to read installer bytes")?;

        let actual_hash = sha256_hex(&installer_bytes);
        if actual_hash != expected_hash {
            bail!(
                "SHA-256 mismatch for {asset_name}: expected {expected_hash}, got {actual_hash}"
            );
        }

        let staging_dir = std::env::temp_dir().join("sish-client-update");
        std::fs::create_dir_all(&staging_dir)
            .context("failed to create update staging directory")?;
        let installer_path = staging_dir.join(asset_name);
        std::fs::write(&installer_path, &installer_bytes)
            .context("failed to write installer to temp directory")?;

        std::process::Command::new(&installer_path)
            .args([
                "/SILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/CLOSEAPPLICATIONS",
                "/RESTARTAPPLICATIONS",
            ])
            .spawn()
            .with_context(|| format!("failed to launch installer {}", installer_path.display()))?;

        Ok(true)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = open::that(&update.release_url);
        Ok(false)
    }
}

/// macOS Sparkle 2 bridge loaded dynamically from `Contents/Frameworks/Sparkle.framework`
/// via `NSBundle` + `objc2` so `cargo build` / `cargo test` require no compile-time Sparkle SDK.
#[cfg(target_os = "macos")]
pub struct SparkleController {
    controller: *mut objc2::runtime::AnyObject,
}

#[cfg(target_os = "macos")]
impl SparkleController {
    /// Attempts to load `Sparkle.framework` from the `.app` bundle and instantiate
    /// `SPUStandardUpdaterController`. Must be called on the macOS main thread.
    pub fn try_init(start_automatically: bool) -> Option<Self> {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_foundation::{NSBundle, NSString};

        let main_bundle = NSBundle::mainBundle();
        let frameworks_path = main_bundle.privateFrameworksPath()?;
        let sparkle_path = format!("{}/Sparkle.framework", frameworks_path);
        let ns_path = NSString::from_str(&sparkle_path);
        let sparkle_bundle = NSBundle::bundleWithPath(&ns_path)?;

        if !sparkle_bundle.isLoaded() {
            let loaded = unsafe { sparkle_bundle.load() };
            if !loaded {
                tracing::warn!("Failed to dynamically load Sparkle.framework from {sparkle_path}");
                return None;
            }
        }

        let cls = AnyClass::get(c"SPUStandardUpdaterController")?;
        let allocated: *mut AnyObject = unsafe { msg_send![cls, alloc] };
        if allocated.is_null() {
            return None;
        }
        let null_ptr: *const AnyObject = std::ptr::null();
        let controller: *mut AnyObject = unsafe {
            msg_send![
                allocated,
                initWithStartingUpdater: start_automatically,
                updaterDelegate: null_ptr,
                userDriverDelegate: null_ptr
            ]
        };
        if controller.is_null() {
            return None;
        }
        tracing::info!(
            "Sparkle 2 updater initialized (background checks: {})",
            start_automatically
        );
        Some(Self { controller })
    }

    /// Triggers Sparkle's native "Check for Updates..." UI. Must be called on the main thread.
    pub fn check_for_updates(&self) {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;

        let null_sender: *const AnyObject = std::ptr::null();
        unsafe {
            let _: () = msg_send![self.controller, checkForUpdates: null_sender];
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub struct SparkleController;

#[cfg(not(target_os = "macos"))]
impl SparkleController {
    pub fn try_init(_start_automatically: bool) -> Option<Self> {
        None
    }

    pub fn check_for_updates(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use uuid::Uuid;

    #[test]
    fn env_vars_disable_auto_updates() {
        for &var in DISABLE_AUTO_UPDATE_ENV_VARS {
            let mut env = HashMap::new();
            env.insert(var.to_string(), "1".to_string());
            let reason =
                detect_auto_update_disabled_with(true, None, None, |k| env.get(k).cloned());
            assert_eq!(reason, Some(AutoUpdateDisableReason::EnvVar(var)));
        }

        // Falsy values should NOT disable updates.
        let mut env = HashMap::new();
        env.insert("SISH_CLIENT_DISABLE_AUTO_UPDATE".to_string(), "0".to_string());
        env.insert("DISABLE_AUTOUPDATER".to_string(), "false".to_string());
        assert_eq!(
            detect_auto_update_disabled_with(true, None, None, |k| env.get(k).cloned()),
            None
        );
    }

    #[test]
    fn scoop_path_and_marker_file_disable_auto_updates() {
        let scoop_exe = Path::new(r"C:\Users\dev\scoop\apps\sish-client\current\sish-client.exe");
        assert_eq!(
            detect_auto_update_disabled_with(true, Some(scoop_exe), None, |_| None),
            Some(AutoUpdateDisableReason::ScoopInstall)
        );

        let dir = std::env::temp_dir().join(format!("sish-updater-marker-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join(NO_AUTO_UPDATE_MARKER);
        std::fs::write(&marker, "").unwrap();

        assert_eq!(
            detect_auto_update_disabled_with(true, None, Some(&dir), |_| None),
            Some(AutoUpdateDisableReason::MarkerFile(marker))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("v0.2.0", "0.1.1"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("v0.1.1", "0.1.1"));
        assert!(!is_newer_version("v0.1.0", "0.1.1"));
    }

    #[test]
    fn sha256_parsing_and_digest_verification() {
        let sample = b"hello sish-client";
        let digest = sha256_hex(sample);
        let sums = format!(
            "0000000000000000000000000000000000000000000000000000000000000000  other.zip\n{digest}  sish-client-windows-x64-setup.exe\n"
        );
        assert_eq!(
            find_expected_sha256(&sums, "sish-client-windows-x64-setup.exe"),
            Some(digest)
        );
        assert_eq!(find_expected_sha256(&sums, "missing.exe"), None);
    }
}
