//! Window-scoped Tor daemon manager for "Incognito with Tor" windows.
//!
//! Keeps `terse.exe` lightweight by downloading the official Tor Expert Bundle on demand,
//! verifying its pinned SHA-256 digest before extracting, binding `tor.exe` to a Windows Job
//! Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so it can never be orphaned, and speaking
//! Tor's ControlPort protocol (`CookieAuthentication`) for `SIGNAL NEWNYM` circuit cycling.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

use crate::model::storage::data_dir;
use crate::platform::wake::Waker;

/// Pinned official Tor Expert Bundle release for Windows x86_64.
pub const TOR_VERSION: &str = "15.0.26";
/// Version of bundles unpacked before the `VERSION` marker existed (every release up to 0.6.0).
const LEGACY_BUNDLE_VERSION: &str = "15.0.26";
const TOR_BUNDLE_URL: &str =
    "https://archive.torproject.org/tor-package-archive/torbrowser/15.0.26/tor-expert-bundle-windows-x86_64-15.0.26.tar.gz";
const TOR_BUNDLE_SHA256: &str =
    "c1988c701de2f24f7d098d1d6d7f507b58f27740d097f29c246e0524d639b252";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const NEWNYM_COOLDOWN: Duration = Duration::from_secs(10);

/// UI-facing Tor connection state for a Tor-enabled Incognito window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorState {
    Downloading { received: u64, total: Option<u64> },
    Extracting,
    Bootstrapping { pct: u8, summary: String },
    Ready {
        socks_port: u16,
        managed: bool,
    },
    Failed(String),
}

/// The phase of Tor startup (download, unpack, connect) the session is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TorStep {
    Download,
    Unpack,
    Connect,
}

#[derive(Debug, Clone)]
enum TorEvent {
    Downloading { received: u64, total: Option<u64> },
    Extracting,
    Bootstrapping { pct: u8, summary: String },
    Ready {
        socks_port: u16,
        control_port: Option<u16>,
        cookie_path: Option<PathBuf>,
        managed: bool,
    },
    Failed(String),
}

struct JobHandle(HANDLE);
unsafe impl Send for JobHandle {}

impl Drop for JobHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct RunningChild {
    child: Child,
    _job: Option<JobHandle>,
}

/// Manages one window-scoped Tor lifecycle (download/extract -> spawn -> bootstrap -> NEWNYM -> stop).
pub struct TorSession {
    rx: Receiver<TorEvent>,
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<RunningChild>>>,
    control_port: Option<u16>,
    cookie_path: Option<PathBuf>,
    last_newnym: Option<Instant>,
    pub state: TorState,
    /// The phase in progress, or the one that failed.
    pub step: TorStep,
    /// True when this session has to fetch the bundle before connecting.
    pub fetched: bool,
    /// Overall progress (0..=1) across download, unpack and bootstrap; kept on failure.
    pub progress: f32,
    /// When this session started (keys the progress bar's animation).
    pub started: Instant,
    /// When Tor reached `Ready`.
    pub ready_at: Option<Instant>,
}

/// Maps a phase and its own progress (0..=1) onto one bar: when the bundle is fetched, the
/// download takes the first half, unpacking a sliver and bootstrapping the rest; otherwise
/// bootstrapping is the whole bar.
fn overall_progress(fetched: bool, step: TorStep, frac: f32) -> f32 {
    let frac = frac.clamp(0.0, 1.0);
    if !fetched {
        return if step == TorStep::Connect { frac } else { 0.0 };
    }
    match step {
        TorStep::Download => frac * 0.5,
        TorStep::Unpack => 0.55,
        TorStep::Connect => 0.6 + frac * 0.4,
    }
}

/// Where Terse stores the extracted Tor Expert Bundle (`<data_dir>/tor/bundle`).
pub fn bundle_dir() -> PathBuf {
    data_dir().join("tor").join("bundle")
}

/// Path to the managed `tor.exe` inside the extracted bundle.
pub fn managed_tor_exe() -> PathBuf {
    bundle_dir().join("tor").join("tor.exe")
}

/// True when the Tor Expert Bundle has already been downloaded and extracted.
pub fn is_bundle_installed() -> bool {
    managed_tor_exe().is_file()
}

/// Version of the downloaded Tor Expert Bundle, or `None` when it isn't installed.
pub fn installed_version() -> Option<String> {
    if !is_bundle_installed() {
        return None;
    }
    let marked = fs::read_to_string(bundle_dir().join("VERSION")).ok();
    Some(
        marked
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| LEGACY_BUNDLE_VERSION.to_owned()),
    )
}

/// True when the installed bundle is not the version this build of Terse pins.
pub fn update_available() -> bool {
    installed_version().is_some_and(|v| v != TOR_VERSION)
}

/// Replaces the downloaded bundle with the pinned `TOR_VERSION`. The new bundle is downloaded,
/// SHA-256 verified and unpacked first; the old one is swapped out only after that worked, and
/// put back if the swap fails (for example while a Tor window still has `tor.exe` open).
pub async fn update_bundle(waker: Waker) -> Result<(), String> {
    let (tx, _rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    download_bundle(&tx, waker, &cancel).await.map(|_| ())
}

/// Removes the downloaded Tor Expert Bundle from `<data_dir>/tor`.
pub fn remove_bundle() -> Result<(), String> {
    let root = data_dir().join("tor");
    if root.exists() {
        fs::remove_dir_all(&root).map_err(|e| format!("Couldn't remove Tor files: {e}"))?;
    }
    Ok(())
}

impl TorSession {
    /// Starts Tor asynchronously in the background: ensures `tor.exe` is available (downloading
    /// and SHA-256 verifying the official bundle on first use), spawns it with an ephemeral data
    /// directory inside `work_dir`, and streams bootstrap progress until 100%.
    pub fn start(rt: Handle, waker: Waker, work_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let child: Arc<Mutex<Option<RunningChild>>> = Arc::new(Mutex::new(None));

        let fetched = !is_bundle_installed();
        let cancel_bg = Arc::clone(&cancel);
        let child_bg = Arc::clone(&child);
        rt.spawn(async move {
            run_tor_startup(tx, waker, work_dir, cancel_bg, child_bg).await;
        });

        Self {
            rx,
            cancel,
            child,
            control_port: None,
            cookie_path: None,
            last_newnym: None,
            state: TorState::Bootstrapping {
                pct: 0,
                summary: "Starting Tor".into(),
            },
            step: if fetched { TorStep::Download } else { TorStep::Connect },
            fetched,
            progress: 0.0,
            started: Instant::now(),
            ready_at: None,
        }
    }

    /// Drains background Tor events. Returns `Some(socks_port)` on the transition into `Ready`.
    pub fn poll(&mut self) -> Option<u16> {
        let mut newly_ready = None;
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                TorEvent::Downloading { received, total } => {
                    self.fetched = true;
                    self.step = TorStep::Download;
                    let frac = total.filter(|&t| t > 0).map_or(0.0, |t| received as f32 / t as f32);
                    self.progress = overall_progress(true, TorStep::Download, frac);
                    self.state = TorState::Downloading { received, total };
                }
                TorEvent::Extracting => {
                    self.step = TorStep::Unpack;
                    self.progress = overall_progress(self.fetched, TorStep::Unpack, 0.0);
                    self.state = TorState::Extracting;
                }
                TorEvent::Bootstrapping { pct, summary } => {
                    self.step = TorStep::Connect;
                    self.progress = overall_progress(self.fetched, TorStep::Connect, pct as f32 / 100.0);
                    self.state = TorState::Bootstrapping { pct, summary };
                }
                TorEvent::Ready {
                    socks_port,
                    control_port,
                    cookie_path,
                    managed,
                } => {
                    self.control_port = control_port;
                    self.cookie_path = cookie_path;
                    self.state = TorState::Ready { socks_port, managed };
                    self.step = TorStep::Connect;
                    self.progress = 1.0;
                    self.ready_at = Some(Instant::now());
                    newly_ready = Some(socks_port);
                }
                TorEvent::Failed(msg) => {
                    self.state = TorState::Failed(msg);
                }
            }
        }
        newly_ready
    }

    /// True if we own a ControlPort and can request a fresh Tor circuit (`SIGNAL NEWNYM`).
    pub fn can_new_circuit(&self) -> bool {
        self.control_port.is_some() && self.cookie_path.is_some()
    }

    /// Requests a fresh Tor exit circuit via ControlPort `SIGNAL NEWNYM`.
    pub fn new_circuit(&mut self) -> Result<(), String> {
        if let Some(last) = self.last_newnym {
            let elapsed = last.elapsed();
            if elapsed < NEWNYM_COOLDOWN {
                let wait = (NEWNYM_COOLDOWN - elapsed).as_secs().max(1);
                return Err(format!("Wait {wait}s before switching Tor circuit again."));
            }
        }
        let port = self
            .control_port
            .ok_or_else(|| "Tor control port unavailable (external Tor instance).".to_string())?;
        let cookie_path = self
            .cookie_path
            .as_ref()
            .ok_or_else(|| "Tor auth cookie unavailable.".to_string())?;
        let cookie = fs::read(cookie_path)
            .map_err(|e| format!("Couldn't read Tor auth cookie: {e}"))?;
        let cookie_hex = hex_encode(&cookie);

        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
            .map_err(|e| format!("Couldn't connect to Tor control port: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

        let mut reader = BufReader::new(
            stream
                .try_clone()
                .map_err(|e| format!("Control socket error: {e}"))?,
        );
        write!(stream, "AUTHENTICATE {cookie_hex}\r\n")
            .and_then(|_| stream.flush())
            .map_err(|e| format!("Tor auth failed: {e}"))?;
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("Tor auth response failed: {e}"))?;
        if !line.starts_with("250") {
            return Err(format!("Tor rejected auth: {}", line.trim()));
        }

        line.clear();
        write!(stream, "SIGNAL NEWNYM\r\n")
            .and_then(|_| stream.flush())
            .map_err(|e| format!("Couldn't send NEWNYM: {e}"))?;
        reader
            .read_line(&mut line)
            .map_err(|e| format!("NEWNYM response failed: {e}"))?;
        if !line.starts_with("250") {
            return Err(format!("Tor rejected NEWNYM: {}", line.trim()));
        }
        let _ = write!(stream, "QUIT\r\n");
        self.last_newnym = Some(Instant::now());
        Ok(())
    }

    /// Terminates the managed `tor.exe` child process and waits for exit so temp files unlock.
    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        let running = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut r) = running {
            let _ = r.child.kill();
            let _ = r.child.wait();
            // Dropping `r._job` closes the Job Object handle cleanly.
        }
    }
}

impl Drop for TorSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn send_ev(tx: &Sender<TorEvent>, waker: Waker, ev: TorEvent) {
    let _ = tx.send(ev);
    waker.wake();
}

async fn run_tor_startup(
    tx: Sender<TorEvent>,
    waker: Waker,
    work_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<RunningChild>>>,
) {
    // 1. Locate managed bundle, or `tor.exe` on PATH, or download & verify official Expert Bundle.
    let tor_exe = match locate_or_download_tor(&tx, waker, &cancel).await {
        Ok(exe) => exe,
        Err(err) => {
            // Fallback: check if user already runs a local Tor daemon on 9050 or 9150.
            if let Some(port) = detect_existing_local_tor() {
                send_ev(
                    &tx,
                    waker,
                    TorEvent::Ready {
                        socks_port: port,
                        control_port: None,
                        cookie_path: None,
                        managed: false,
                    },
                );
                return;
            }
            send_ev(&tx, waker, TorEvent::Failed(err));
            return;
        }
    };

    if cancel.load(Ordering::Relaxed) {
        return;
    }

    // 2. Spawn `tor.exe` on a blocking thread and stream bootstrap lines.
    let res = tokio::task::spawn_blocking(move || {
        spawn_and_bootstrap(&tor_exe, &work_dir, &tx, waker, &cancel, &child_slot)
    })
    .await;
    if let Err(e) = res {
        let _ = e;
    }
}

async fn locate_or_download_tor(
    tx: &Sender<TorEvent>,
    waker: Waker,
    cancel: &Arc<AtomicBool>,
) -> Result<PathBuf, String> {
    let managed = managed_tor_exe();
    if managed.is_file() {
        return Ok(managed);
    }
    if let Some(on_path) = find_tor_on_path() {
        return Ok(on_path);
    }

    download_bundle(tx, waker, cancel).await
}

/// Downloads the official pinned Tor Expert Bundle with streaming progress + SHA-256
/// verification, and unpacks it as the managed bundle.
async fn download_bundle(
    tx: &Sender<TorEvent>,
    waker: Waker,
    cancel: &Arc<AtomicBool>,
) -> Result<PathBuf, String> {
    send_ev(
        tx,
        waker,
        TorEvent::Downloading {
            received: 0,
            total: None,
        },
    );
    let client = reqwest::Client::builder()
        .user_agent("Terse-Browser/0.1")
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let mut resp = client
        .get(TOR_BUNDLE_URL)
        .send()
        .await
        .map_err(|e| format!("Couldn't download Tor Expert Bundle: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Tor download returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let total = resp.content_length();
    let mut bytes = Vec::with_capacity(total.unwrap_or(16 * 1024 * 1024) as usize);
    let mut last_tick = Instant::now();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Tor download interrupted: {e}"))?
    {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        bytes.extend_from_slice(&chunk);
        if last_tick.elapsed() >= Duration::from_millis(80) {
            last_tick = Instant::now();
            send_ev(
                tx,
                waker,
                TorEvent::Downloading {
                    received: bytes.len() as u64,
                    total,
                },
            );
        }
    }
    send_ev(
        tx,
        waker,
        TorEvent::Downloading {
            received: bytes.len() as u64,
            total,
        },
    );

    // Verify exact pinned SHA-256 before touching disk extraction.
    send_ev(tx, waker, TorEvent::Extracting);
    let tx_bg = tx.clone();
    tokio::task::spawn_blocking(move || extract_verified_bundle(&bytes, &tx_bg, waker))
        .await
        .map_err(|e| format!("Tor extraction task failed: {e}"))?
}

fn extract_verified_bundle(
    archive_bytes: &[u8],
    _tx: &Sender<TorEvent>,
    _waker: Waker,
) -> Result<PathBuf, String> {
    let actual = sha256_hex(archive_bytes);
    if !actual.eq_ignore_ascii_case(TOR_BUNDLE_SHA256) {
        return Err(format!(
            "Tor bundle SHA-256 mismatch (expected {TOR_BUNDLE_SHA256}, got {actual}). Download rejected."
        ));
    }

    let tor_root = data_dir().join("tor");
    fs::create_dir_all(&tor_root).map_err(|e| format!("Couldn't create tor dir: {e}"))?;
    let pid = std::process::id();
    let archive_path = tor_root.join(format!("bundle-{pid}.tar.gz"));
    let stage_dir = tor_root.join(format!("staging-{pid}"));
    let _ = fs::remove_dir_all(&stage_dir);
    fs::create_dir_all(&stage_dir).map_err(|e| format!("Couldn't create staging dir: {e}"))?;
    fs::write(&archive_path, archive_bytes)
        .map_err(|e| format!("Couldn't write downloaded Tor archive: {e}"))?;

    // Windows 10 1803+ and Windows 11 ship bsdtar at %SystemRoot%\System32\tar.exe.
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let tar_exe = PathBuf::from(system_root).join("System32").join("tar.exe");
    let status = Command::new(&tar_exe)
        .arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(&stage_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    let _ = fs::remove_file(&archive_path);

    let status = status.map_err(|e| format!("Couldn't run System32\\tar.exe: {e}"))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("tar.exe failed with exit code {:?}", status.code()));
    }

    let staged_tor = stage_dir.join("tor").join("tor.exe");
    if !staged_tor.is_file() {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err("Extracted Tor bundle did not contain tor\\tor.exe.".into());
    }

    if let Err(e) = fs::write(stage_dir.join("VERSION"), TOR_VERSION) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("Couldn't write the Tor version marker: {e}"));
    }

    let final_dir = bundle_dir();
    let old_dir = tor_root.join(format!("old-{pid}"));
    let had_old = final_dir.exists();
    if had_old {
        // Move the current bundle aside rather than deleting it, so a failed swap loses nothing.
        let _ = fs::remove_dir_all(&old_dir);
        if fs::rename(&final_dir, &old_dir).is_err() {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(
                "Couldn't replace the Tor bundle. Close any Tor windows and try again.".into(),
            );
        }
    }
    if fs::rename(&stage_dir, &final_dir).is_err() {
        let _ = fs::remove_dir_all(&stage_dir);
        if had_old {
            let _ = fs::rename(&old_dir, &final_dir);
            return Err("Couldn't move the new Tor bundle into place.".into());
        }
        // Another window may have finished extracting simultaneously.
        if managed_tor_exe().is_file() {
            return Ok(managed_tor_exe());
        }
        return Err("Couldn't move extracted Tor bundle into place.".into());
    }
    if had_old {
        let _ = fs::remove_dir_all(&old_dir);
    }
    Ok(managed_tor_exe())
}

fn find_tor_on_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("tor.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn detect_existing_local_tor() -> Option<u16> {
    for port in [9050u16, 9150u16] {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return Some(port);
        }
    }
    None
}

fn spawn_and_bootstrap(
    tor_exe: &Path,
    work_dir: &Path,
    tx: &Sender<TorEvent>,
    waker: Waker,
    cancel: &Arc<AtomicBool>,
    child_slot: &Arc<Mutex<Option<RunningChild>>>,
) {
    let tor_data = work_dir.join("tor-data");
    let _ = fs::create_dir_all(&tor_data);
    let control_file = tor_data.join("control_port");
    let cookie_file = tor_data.join("control_auth_cookie");

    let mut cmd = Command::new(tor_exe);
    cmd.args([
        "--DataDirectory",
        &tor_data.to_string_lossy(),
        "--SocksPort",
        "127.0.0.1:auto",
        "--ControlPort",
        "127.0.0.1:auto",
        "--ControlPortWriteToFile",
        &control_file.to_string_lossy(),
        "--CookieAuthentication",
        "1",
        "--CookieAuthFile",
        &cookie_file.to_string_lossy(),
        "--AvoidDiskWrites",
        "1",
        "--ClientOnly",
        "1",
        "--Log",
        "notice stdout",
    ]);

    // Attach bundled GeoIP files when running from our managed bundle.
    let geoip = bundle_dir().join("data").join("tor").join("geoip");
    let geoip6 = bundle_dir().join("data").join("tor").join("geoip6");
    if geoip.is_file() {
        cmd.arg("--GeoIPFile").arg(&geoip);
    }
    if geoip6.is_file() {
        cmd.arg("--GeoIPv6File").arg(&geoip6);
    }

    if let Some(parent) = tor_exe.parent() {
        cmd.current_dir(parent);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    send_ev(
        tx,
        waker,
        TorEvent::Bootstrapping {
            pct: 2,
            summary: "Launching Tor daemon...".into(),
        },
    );

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            send_ev(tx, waker, TorEvent::Failed(format!("Couldn't launch tor.exe: {e}")));
            return;
        }
    };

    let job = bind_kill_on_close(&child);
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        send_ev(tx, waker, TorEvent::Failed("Couldn't read Tor stdout.".into()));
        return;
    };

    {
        let mut slot = child_slot.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        *slot = Some(RunningChild { child, _job: job });
    }

    let mut socks_port: Option<u16> = None;
    let mut ready_sent = false;
    let mut last_err_line = String::new();
    let reader = BufReader::new(stdout);
    for line in reader.lines().map_while(Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if let Some(port) = parse_socks_port_line(&line) {
            socks_port = Some(port);
        }
        if let Some((pct, summary)) = parse_bootstrap_line(&line) {
            if pct >= 100
                && let Some(sp) = socks_port
                && !ready_sent
            {
                ready_sent = true;
                let cp = read_control_port_file(&control_file);
                send_ev(
                    tx,
                    waker,
                    TorEvent::Ready {
                        socks_port: sp,
                        control_port: cp,
                        cookie_path: cp.map(|_| cookie_file.clone()),
                        managed: true,
                    },
                );
            } else if !ready_sent {
                send_ev(tx, waker, TorEvent::Bootstrapping { pct, summary });
            }
        } else if line.contains("[err]") || line.contains("[warn]") {
            last_err_line = line;
        }
    }

    if !ready_sent && !cancel.load(Ordering::Relaxed) {
        let msg = if last_err_line.is_empty() {
            "Tor exited before finishing bootstrap.".to_string()
        } else {
            format!("Tor exited early: {last_err_line}")
        };
        send_ev(tx, waker, TorEvent::Failed(msg));
    }
}

fn bind_kill_on_close(child: &Child) -> Option<JobHandle> {
    unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .is_ok();
        if !ok {
            let _ = CloseHandle(job);
            return None;
        }
        let proc = HANDLE(child.as_raw_handle());
        if AssignProcessToJobObject(job, proc).is_err() {
            let _ = CloseHandle(job);
            return None;
        }
        Some(JobHandle(job))
    }
}

/// Parses Tor stdout lines like `Opened Socks listener connection (ready) on 127.0.0.1:54321`.
pub fn parse_socks_port_line(line: &str) -> Option<u16> {
    if !line.contains("Opened Socks listener") {
        return None;
    }
    let idx = line.rfind("127.0.0.1:")?;
    let rest = &line[idx + "127.0.0.1:".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u16>().ok().filter(|&p| p > 0)
}

/// Parses Tor stdout lines like `Bootstrapped 45% (requesting_descriptors): Asking for relay descriptors`.
pub fn parse_bootstrap_line(line: &str) -> Option<(u8, String)> {
    let idx = line.find("Bootstrapped ")?;
    let rest = &line[idx + "Bootstrapped ".len()..];
    let pct_end = rest.find('%')?;
    let pct = rest[..pct_end].trim().parse::<u8>().ok()?.min(100);
    let summary = rest[pct_end + 1..]
        .split_once(':')
        .map(|(_, s)| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("Connecting to Tor network...")
        .to_string();
    Some((pct, summary))
}

fn read_control_port_file(path: &Path) -> Option<u16> {
    let mut raw = String::new();
    fs::File::open(path).ok()?.read_to_string(&mut raw).ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.trim().strip_prefix("PORT=127.0.0.1:") {
            if let Ok(port) = rest.trim().parse::<u16>()
                && port > 0
            {
                return Some(port);
            }
        }
    }
    None
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Zero-dependency FIPS 180-4 SHA-256 digest (hex lowercase) for verifying the downloaded Tor bundle.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    hex_encode(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overall_progress_only_moves_forward_through_the_phases() {
        // Fetching first: download, unpack and bootstrap share one bar, in order.
        let fetched = [
            overall_progress(true, TorStep::Download, 0.0),
            overall_progress(true, TorStep::Download, 1.0),
            overall_progress(true, TorStep::Unpack, 0.0),
            overall_progress(true, TorStep::Connect, 0.0),
            overall_progress(true, TorStep::Connect, 1.0),
        ];
        assert!(fetched.windows(2).all(|w| w[0] <= w[1]), "{fetched:?}");
        assert_eq!(fetched[4], 1.0);
        // Already installed: bootstrap is the whole bar, and stray values are clamped.
        assert_eq!(overall_progress(false, TorStep::Connect, 0.5), 0.5);
        assert_eq!(overall_progress(false, TorStep::Connect, 7.0), 1.0);
        assert_eq!(overall_progress(true, TorStep::Download, -1.0), 0.0);
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn parses_tor_stdout_lines() {
        assert_eq!(
            parse_socks_port_line(
                "Oct 21 12:00:00.000 [notice] Opened Socks listener connection (ready) on 127.0.0.1:54321"
            ),
            Some(54321)
        );
        assert_eq!(
            parse_socks_port_line("Oct 21 12:00:00.000 [notice] Opened Socks listener on 127.0.0.1:9050"),
            Some(9050)
        );
        assert_eq!(parse_socks_port_line("Opened Control listener on 127.0.0.1:9051"), None);

        assert_eq!(
            parse_bootstrap_line(
                "Oct 21 12:00:01.000 [notice] Bootstrapped 45% (requesting_descriptors): Asking for relay descriptors"
            ),
            Some((45, "Asking for relay descriptors".into()))
        );
        assert_eq!(
            parse_bootstrap_line("Oct 21 12:00:05.000 [notice] Bootstrapped 100% (done): Done"),
            Some((100, "Done".into()))
        );
    }
}
