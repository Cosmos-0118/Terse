//! WebView2 download interception and lifecycle control.
//!
//! Keeps Chromium's download engine (auth/cookies, `blob:`/`data:`, HTTP/2+3, optional
//! `ParallelDownloading`, Mark-of-the-Web) while replacing Edge's stock popup with Terse's own
//! UI (`args.SetHandled(true)`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NAME_TOO_LONG,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_LARGE,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_SHORT,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TRANSIENT_ERROR,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_INVALID_REQUEST,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_BAD_CONTENT,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CONTENT_LENGTH_MISMATCH,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CROSS_ORIGIN_REDIRECT,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FAILED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FORBIDDEN,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_UNAUTHORIZED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED,
    COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_SHUTDOWN, COREWEBVIEW2_DOWNLOAD_STATE,
    COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED, COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS,
    COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED, ICoreWebView2, ICoreWebView2DownloadOperation,
    ICoreWebView2_4, ICoreWebView2_13,
};
use webview2_com::{
    BytesReceivedChangedEventHandler, DownloadStartingEventHandler, StateChangedEventHandler,
    take_pwstr,
};
use windows_core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR};

use super::controller::{Shared, TabNav};
use super::guards::{risky_download, within};
use super::{EventTx, WebEvent};
use crate::engine::adblock::{AdblockShield, Verdict};
use crate::engine::telemetry;
use crate::model::blocklog::BlockKind;
use crate::model::downloads::{DownloadState, default_downloads_dir};

/// Throttle progress callbacks so fast local/CDN transfers don't flood the UI thread.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

pub(super) struct DownloadStore {
    pub(super) next_id: u64,
    pub(super) ops: HashMap<u64, ICoreWebView2DownloadOperation>,
    /// Downloads explicitly paused by the user (some WebView2 builds report `USER_CANCELED`
    /// with `CanResume == true` when `Pause()` is called).
    pub(super) paused: HashSet<u64>,
    pub(super) default_dir: Option<String>,
}

impl DownloadStore {
    pub(super) fn new(next_id: u64, default_dir: Option<String>) -> Self {
        Self {
            next_id: next_id.max(1),
            ops: HashMap::new(),
            paused: HashSet::new(),
            default_dir,
        }
    }

    pub(super) fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }
}

/// Applies Terse's configured download folder to the shared WebView2 profile so Chromium
/// handles filename sanitization and collision numbering (`file (1).ext`) inside it.
pub(super) fn apply_profile_download_dir(webview: &ICoreWebView2, dir: Option<&str>) {
    let target = match dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => default_downloads_dir(),
    };
    let _ = std::fs::create_dir_all(&target);
    let Ok(wv13) = webview.cast::<ICoreWebView2_13>() else {
        return;
    };
    unsafe {
        if let Ok(profile) = wv13.Profile() {
            let h = HSTRING::from(target.as_os_str());
            let _ = profile.SetDefaultDownloadFolderPath(PCWSTR(h.as_ptr()));
        }
    }
}

/// Hooks `ICoreWebView2_4::add_DownloadStarting` for both adblock/drive-by protection and
/// Terse's custom download manager.
pub(super) fn register_download_handler(
    webview: &ICoreWebView2,
    shared: &Rc<RefCell<Shared>>,
    shield: &Rc<AdblockShield>,
    nav: &Rc<TabNav>,
    source: &Rc<RefCell<String>>,
    tx: &EventTx,
    tab: u64,
) {
    let Ok(wv4) = webview.cast::<ICoreWebView2_4>() else {
        return;
    };
    let shared = Rc::clone(shared);
    let shield = Rc::clone(shield);
    let nav = Rc::clone(nav);
    let source = Rc::clone(source);
    let tx = tx.clone();

    let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let Ok(op) = (unsafe { args.DownloadOperation() }) else {
            return Ok(());
        };
        let mut uri_pw = PWSTR::null();
        if unsafe { op.Uri(&mut uri_pw) }.is_err() {
            return Ok(());
        }
        let url = take_pwstr(uri_pw);
        let page = source.borrow().clone();

        // 1. Adblock & drive-by download protection (only when shields are active on this site).
        if shield.is_enabled() && !shield.site_disabled(&page) {
            let asked = within(nav.last_gesture.get(), Duration::from_secs(5))
                || (within(nav.chain_started.get(), Duration::from_secs(10))
                    && (nav.chain_host.get()
                        || nav.chain_user.get()
                        || nav.popup_child.get()));
            let listed = shield.check(&url, &page, "other", "GET") == Verdict::Block;
            let drive_by = !asked && risky_download(&url) && shield.cross_site(&url, &page);
            telemetry::log!(
                tab,
                "DOWNLOAD",
                format_args!("url={url:?} asked={asked} listed={listed} drive_by={drive_by}"),
            );
            if listed || drive_by {
                unsafe {
                    let _ = args.SetCancel(true);
                }
                let _ = tx.send(WebEvent::AdBlocked(tab));
                let _ = tx.send(WebEvent::BlockLog {
                    kind: BlockKind::Download,
                    url,
                    resource: "",
                    page,
                });
                return Ok(());
            }
        }

        // 2. Take over presentation from Edge's stock download popup.
        unsafe {
            let _ = args.SetHandled(true);
        }

        // Resolve destination path (honouring custom download_dir even if the runtime ignored
        // SetDefaultDownloadFolderPath).
        let mut path_pw = PWSTR::null();
        let mut path = if unsafe { args.ResultFilePath(&mut path_pw) }.is_ok() {
            take_pwstr(path_pw)
        } else {
            String::new()
        };
        if let Some(custom_dir) = shared.borrow().downloads.default_dir.clone()
            && !custom_dir.trim().is_empty()
            && let Some(rewritten) = ensure_in_folder(&path, Path::new(custom_dir.trim()))
        {
            let h = HSTRING::from(rewritten.as_os_str());
            if unsafe { args.SetResultFilePath(PCWSTR(h.as_ptr())) }.is_ok() {
                path = rewritten.to_string_lossy().into_owned();
            }
        }

        let mut mime_pw = PWSTR::null();
        let mime = if unsafe { op.MimeType(&mut mime_pw) }.is_ok() {
            take_pwstr(mime_pw)
        } else {
            String::new()
        };
        let total_bytes = read_total_bytes(&op);

        let id = {
            let mut sh = shared.borrow_mut();
            let id = sh.downloads.alloc_id();
            sh.downloads.ops.insert(id, op.clone());
            id
        };

        let _ = tx.send(WebEvent::DownloadStarted {
            id,
            url,
            path,
            mime,
            total_bytes,
        });

        attach_operation_events(id, &op, &shared, &tx);
        Ok(())
    }));

    let mut token = 0i64;
    unsafe {
        let _ = wv4.add_DownloadStarting(&handler, &mut token);
    }
}

fn attach_operation_events(
    id: u64,
    op: &ICoreWebView2DownloadOperation,
    shared: &Rc<RefCell<Shared>>,
    tx: &EventTx,
) {
    let mut token = 0i64;

    // Progress updates (throttled to ~10 Hz per active download).
    {
        let tx = tx.clone();
        let last_emit = Cell::new(Option::<Instant>::None);
        let handler = BytesReceivedChangedEventHandler::create(Box::new(move |sender, _| {
            let Some(op) = sender else { return Ok(()) };
            let now = Instant::now();
            let received = read_bytes_received(&op);
            let total = read_total_bytes(&op);
            let done = total.is_some_and(|t| received >= t);
            if !done
                && let Some(prev) = last_emit.get()
                && now.duration_since(prev) < PROGRESS_INTERVAL
            {
                return Ok(());
            }
            last_emit.set(Some(now));
            let _ = tx.send(WebEvent::DownloadProgress {
                id,
                received,
                total,
            });
            Ok(())
        }));
        unsafe {
            let _ = op.add_BytesReceivedChanged(&handler, &mut token);
        }
    }

    // Lifecycle transitions (immediate).
    {
        let tx = tx.clone();
        let shared = Rc::clone(shared);
        let handler = StateChangedEventHandler::create(Box::new(move |sender, _| {
            let Some(op) = sender else { return Ok(()) };
            let mut raw_state = COREWEBVIEW2_DOWNLOAD_STATE::default();
            let _ = unsafe { op.State(&mut raw_state) };
            let received = read_bytes_received(&op);
            let total = read_total_bytes(&op);
            let mut can_resume_raw = BOOL(0);
            let _ = unsafe { op.CanResume(&mut can_resume_raw) };
            let can_resume = can_resume_raw.as_bool();
            let mut raw_reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
            let _ = unsafe { op.InterruptReason(&mut raw_reason) };
            let mut path_pw = PWSTR::null();
            let path = if unsafe { op.ResultFilePath(&mut path_pw) }.is_ok() {
                let s = take_pwstr(path_pw);
                (!s.is_empty()).then_some(s)
            } else {
                None
            };

            let user_paused = shared.borrow().downloads.paused.contains(&id);
            let (state, reason) = map_state(raw_state, raw_reason, can_resume, user_paused);

            if state == DownloadState::InProgress {
                shared.borrow_mut().downloads.paused.remove(&id);
            } else if state.is_finished() {
                let mut sh = shared.borrow_mut();
                sh.downloads.paused.remove(&id);
                if !can_resume || state != DownloadState::Failed {
                    sh.downloads.ops.remove(&id);
                }
            }

            let _ = tx.send(WebEvent::DownloadState {
                id,
                state,
                received,
                total,
                can_resume,
                reason,
                path,
            });
            Ok(())
        }));
        unsafe {
            let _ = op.add_StateChanged(&handler, &mut token);
        }
    }
}

pub(super) fn pause_op(shared: &Rc<RefCell<Shared>>, id: u64) {
    let op = {
        let mut sh = shared.borrow_mut();
        sh.downloads.paused.insert(id);
        sh.downloads.ops.get(&id).cloned()
    };
    if let Some(op) = op {
        unsafe {
            let _ = op.Pause();
        }
    }
}

pub(super) fn resume_op(shared: &Rc<RefCell<Shared>>, id: u64) {
    let op = {
        let mut sh = shared.borrow_mut();
        sh.downloads.paused.remove(&id);
        sh.downloads.ops.get(&id).cloned()
    };
    if let Some(op) = op {
        unsafe {
            let mut can = BOOL(0);
            if op.CanResume(&mut can).is_ok() && can.as_bool() {
                let _ = op.Resume();
            }
        }
    }
}

pub(super) fn cancel_op(shared: &Rc<RefCell<Shared>>, id: u64) {
    let op = {
        let mut sh = shared.borrow_mut();
        sh.downloads.paused.remove(&id);
        sh.downloads.ops.get(&id).cloned()
    };
    if let Some(op) = op {
        unsafe {
            let _ = op.Cancel();
        }
    }
}

fn read_bytes_received(op: &ICoreWebView2DownloadOperation) -> u64 {
    let mut n = 0i64;
    if unsafe { op.BytesReceived(&mut n) }.is_ok() && n > 0 {
        n as u64
    } else {
        0
    }
}

fn read_total_bytes(op: &ICoreWebView2DownloadOperation) -> Option<u64> {
    let mut n = 0i64;
    if unsafe { op.TotalBytesToReceive(&mut n) }.is_ok() && n > 0 {
        Some(n as u64)
    } else {
        None
    }
}

fn map_state(
    state: COREWEBVIEW2_DOWNLOAD_STATE,
    reason: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON,
    can_resume: bool,
    user_paused: bool,
) -> (DownloadState, Option<String>) {
    if state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
        return (DownloadState::InProgress, None);
    }
    if state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
        return (DownloadState::Completed, None);
    }
    if state == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
        if reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED
            || (user_paused && can_resume)
        {
            return (DownloadState::Paused, None);
        }
        if reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED
            || reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_SHUTDOWN
        {
            return (DownloadState::Canceled, None);
        }
        return (DownloadState::Failed, Some(reason_label(reason).to_string()));
    }
    (DownloadState::Failed, Some("Download interrupted".to_string()))
}

fn reason_label(reason: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON) -> &'static str {
    match reason {
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED => "File error",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED => "Access denied",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE => "Disk full",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NAME_TOO_LONG => "File name too long",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_LARGE => "File too large",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS => "Blocked — harmful file",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TRANSIENT_ERROR => "File in use",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY => "Blocked by policy",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED => {
            "Security check failed"
        }
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_SHORT => "Incomplete file",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_HASH_MISMATCH => "Checksum mismatch",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED => "Network error",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT => "Connection timed out",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED => "Network disconnected",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN => "Server unreachable",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_INVALID_REQUEST => "Invalid request",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FAILED => "Server error",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_NO_RANGE => "Resume not supported",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_BAD_CONTENT => "No file on server",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_UNAUTHORIZED => "Sign-in required",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FORBIDDEN => "Access forbidden",
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CONTENT_LENGTH_MISMATCH => {
            "Incomplete download"
        }
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CROSS_ORIGIN_REDIRECT => {
            "Redirect blocked"
        }
        _ => "Download interrupted",
    }
}

/// If `current` is not already inside `folder`, returns a collision-free path in `folder`
/// preserving the suggested file name.
fn ensure_in_folder(current: &str, folder: &Path) -> Option<PathBuf> {
    let cur = Path::new(current);
    if let Some(parent) = cur.parent()
        && same_dir(parent, folder)
    {
        return None;
    }
    let name = cur.file_name()?;
    let _ = std::fs::create_dir_all(folder);
    let candidate = folder.join(name);
    if !candidate.exists() {
        return Some(candidate);
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = Path::new(name).extension().and_then(|e| e.to_str());
    for n in 1..1000 {
        let next = match ext {
            Some(e) => folder.join(format!("{stem} ({n}).{e}")),
            None => folder.join(format!("{stem} ({n})")),
        };
        if !next.exists() {
            return Some(next);
        }
    }
    Some(candidate)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}
