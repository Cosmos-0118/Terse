//! In-app updates from GitHub Releases (the same flow as Vireo's updater).
//!
//! [`check`] asks GitHub for the latest stable release and compares its tag with this build's
//! version. [`install`] (Setup installs only) downloads `Terse-Setup-<v>.exe`, verifies it
//! against the release's `SHA256SUMS.txt` and starts it silently; the caller then closes the
//! window so Setup can replace the files and start Terse again (`/relaunch=1`, see
//! `installer/Terse.iss`). Portable copies open the release page instead.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::engine::tor::sha256_hex;
use crate::platform::wake::Waker;

const REPO: &str = "Cosmos-0118/Terse";
/// This build's version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Every release, for when there is no particular release to point at.
pub const RELEASES_URL: &str = "https://github.com/Cosmos-0118/Terse/releases";
const SUMS_FILE: &str = "SHA256SUMS.txt";

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

/// The latest release, as the last check saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the leading `v`.
    pub version: String,
    /// The release's page on GitHub (notes and downloads).
    pub page_url: String,
    setup_url: Option<String>,
    sums_url: Option<String>,
}

impl Release {
    fn from_github(rel: GhRelease) -> Self {
        let version = rel.tag_name.trim_start_matches(['v', 'V']).to_string();
        let asset = |name: &str| {
            rel.assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(name))
                .map(|a| a.browser_download_url.clone())
        };
        Release {
            setup_url: asset(&setup_name(&version)),
            sums_url: asset(SUMS_FILE),
            page_url: rel.html_url,
            version,
        }
    }

    /// Newer than this build.
    pub fn is_newer(&self) -> bool {
        is_newer(&self.version, CURRENT)
    }

    /// This copy can download and run the update itself; otherwise open [`Release::page_url`].
    pub fn can_install(&self) -> bool {
        self.setup_url.is_some() && self.sums_url.is_some() && installed_by_setup()
    }
}

/// Where the updater is, for the About page.
#[derive(Debug, Clone, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading {
        release: Release,
        received: u64,
        total: Option<u64>,
    },
    /// Setup is running; the window closes so it can replace the files.
    Installing,
    /// `release` is set when the check worked and the download or install failed.
    Failed {
        release: Option<Release>,
        error: String,
    },
}

/// Progress reported from the background tasks to the UI thread.
#[derive(Debug)]
pub enum UpdateEvent {
    Checked(Result<Release, String>),
    Progress { received: u64, total: Option<u64> },
    Launched(Result<(), String>),
}

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("Terse-Updater/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

/// GitHub's API for this repo. `TERSE_UPDATE_API` points it at a local mock for testing the
/// update flow end to end; only loopback URLs are honoured.
fn api_base() -> String {
    match std::env::var("TERSE_UPDATE_API") {
        Ok(u) if u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:") => {
            u.trim_end_matches('/').to_string()
        }
        _ => format!("https://api.github.com/repos/{REPO}"),
    }
}

/// Asks GitHub for the latest stable release.
pub async fn check() -> Result<Release, String> {
    let res = client(Duration::from_secs(20))?
        .get(format!("{}/releases/latest", api_base()))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Couldn't reach GitHub: {e}"))?;
    let status = res.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("No releases have been published yet.".into());
    }
    if !status.is_success() {
        return Err(format!("GitHub answered HTTP {}.", status.as_u16()));
    }
    let body = res.bytes().await.map_err(|e| format!("Couldn't read GitHub's answer: {e}"))?;
    let rel: GhRelease =
        serde_json::from_slice(&body).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    Ok(Release::from_github(rel))
}

/// Downloads `release`'s Setup, verifies it and starts it silently. On success the caller
/// should close the window so Setup can replace `terse.exe`.
pub async fn install(release: Release, tx: Sender<UpdateEvent>, waker: Waker) -> Result<(), String> {
    if !release.is_newer() {
        return Err("Terse is already up to date.".into());
    }
    if !release.can_install() {
        return Err("This copy of Terse can't update itself. Download the update from the release page.".into());
    }
    let exe = fetch_verified_setup(&release, &std::env::temp_dir().join("terse-update"), |received, total| {
        let _ = tx.send(UpdateEvent::Progress { received, total });
        waker.wake();
    })
    .await?;
    launch_setup(&exe).map_err(|e| format!("Couldn't start the installer: {e}"))
}

/// Downloads the release's Setup into `dir` and checks it against `SHA256SUMS.txt`. Returns
/// the verified file; a mismatch leaves nothing runnable behind.
async fn fetch_verified_setup(
    release: &Release,
    dir: &Path,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let name = setup_name(&release.version);
    let (Some(setup_url), Some(sums_url)) = (&release.setup_url, &release.sums_url) else {
        return Err("The release is missing its installer or checksums.".into());
    };

    let http = client(Duration::from_secs(15 * 60))?;
    let sums = http
        .get(sums_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Couldn't download {SUMS_FILE}: {e}"))?
        .text()
        .await
        .map_err(|e| format!("Couldn't download {SUMS_FILE}: {e}"))?;
    let expected = expected_hash(&sums, &name).ok_or_else(|| format!("{SUMS_FILE} has no entry for {name}."))?;

    let mut res = http
        .get(setup_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Couldn't download the installer: {e}"))?;
    let total = res.content_length();
    let mut bytes = Vec::with_capacity(total.unwrap_or(32 << 20).min(512 << 20) as usize);
    let mut last_tick = Instant::now();
    progress(0, total);
    while let Some(chunk) = res.chunk().await.map_err(|e| format!("The download was interrupted: {e}"))? {
        bytes.extend_from_slice(&chunk);
        if last_tick.elapsed() >= Duration::from_millis(100) {
            last_tick = Instant::now();
            progress(bytes.len() as u64, total);
        }
    }
    progress(bytes.len() as u64, total);

    let (actual, bytes) = tokio::task::spawn_blocking(move || (sha256_hex(&bytes), bytes))
        .await
        .map_err(|e| format!("Checksum task failed: {e}"))?;
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err("The downloaded installer failed its checksum; nothing was installed.".into());
    }

    let io_err = |e: std::io::Error| format!("Couldn't save the installer: {e}");
    tokio::fs::create_dir_all(dir).await.map_err(io_err)?;
    let part = dir.join(format!("{name}.part"));
    let exe = dir.join(&name);
    tokio::fs::write(&part, &bytes).await.map_err(io_err)?;
    let _ = tokio::fs::remove_file(&exe).await;
    tokio::fs::rename(&part, &exe).await.map_err(io_err)?;
    Ok(exe)
}

/// Starts Setup detached from this process, so it outlives the window it is about to close.
fn launch_setup(exe: &Path) -> std::io::Result<()> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    Command::new(exe)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS", "/relaunch=1"])
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map(|_| ())
}

fn setup_name(version: &str) -> String {
    format!("Terse-Setup-{version}.exe")
}

/// True when this exe was installed by Terse Setup (Inno leaves `unins000.exe` beside it), so
/// running a newer Setup upgrades it in place. The portable ZIP has no uninstaller.
fn installed_by_setup() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("unins000.exe").is_file()))
        .unwrap_or(false)
}

/// `v1.2.3`, `1.2.3-beta.1` -> (1, 2, 3). Pre-release suffixes are ignored: `releases/latest`
/// never returns a pre-release.
fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let core = s.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(v)
}

fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(l), Some(c)) if l > c)
}

/// Finds `name`'s hash in `sha256sum` output (`<hex>  <name>` or `<hex> *<name>`).
fn expected_hash(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, rest) = line.trim().split_once(' ')?;
        let file = rest.trim_start_matches([' ', '*']);
        let file = file.rsplit(['/', '\\']).next().unwrap_or(file);
        (hash.len() == 64 && file.eq_ignore_ascii_case(name)).then(|| hash.to_ascii_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("v0.8.0", "0.7.0"));
        assert!(is_newer("0.7.10", "0.7.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("v0.7.0", "0.7.0"));
        assert!(!is_newer("0.6.5", "0.7.0"));
        assert!(!is_newer("garbage", "0.7.0"));
        assert_eq!(parse_version("v1.2.3-beta.1"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn finds_hash_in_sums_file() {
        let h = "a".repeat(64);
        let sums = format!("{}  Terse-0.8.0-win-x64.zip\n{h}  Terse-Setup-0.8.0.exe\n", "b".repeat(64));
        assert_eq!(expected_hash(&sums, "Terse-Setup-0.8.0.exe"), Some(h.clone()));
        let star = format!("{}  *artifacts/Terse-Setup-0.8.0.exe\n", h.to_uppercase());
        assert_eq!(expected_hash(&star, "Terse-Setup-0.8.0.exe"), Some(h));
        assert_eq!(expected_hash(&sums, "Terse-Setup-9.9.9.exe"), None);
    }

    #[test]
    fn maps_github_release_assets() {
        let json = r#"{
            "tag_name": "v0.8.0",
            "html_url": "https://github.com/Cosmos-0118/Terse/releases/tag/v0.8.0",
            "assets": [
                { "name": "Terse-0.8.0-win-x64.zip", "browser_download_url": "https://x/zip" },
                { "name": "Terse-Setup-0.8.0.exe", "browser_download_url": "https://x/setup" },
                { "name": "SHA256SUMS.txt", "browser_download_url": "https://x/sums" }
            ]
        }"#;
        let rel = Release::from_github(serde_json::from_str(json).unwrap());
        assert_eq!(rel.version, "0.8.0");
        assert_eq!(rel.setup_url.as_deref(), Some("https://x/setup"));
        assert_eq!(rel.sums_url.as_deref(), Some("https://x/sums"));

        let bare = r#"{ "tag_name": "v0.8.0", "html_url": "https://x/page" }"#;
        let rel = Release::from_github(serde_json::from_str(bare).unwrap());
        assert!(rel.setup_url.is_none() && rel.sums_url.is_none());
        assert!(!rel.can_install());
    }
}
