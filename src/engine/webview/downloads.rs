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

use super::controller::{Live, Shared, TabNav};
use super::guards::{risky_download, within};
use super::{EventTx, WebEvent};
use crate::engine::adblock::{AdblockShield, Verdict};
use crate::engine::telemetry;
use crate::model::blocklog::BlockKind;
use crate::model::downloads::{DownloadState, default_downloads_dir};

/// Throttle progress callbacks so fast local/CDN transfers don't flood the UI thread.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Cadence for authoritative COM state polling while any download is live.
const SYNC_INTERVAL: Duration = Duration::from_millis(250);
/// Maximum time to wait for WebView2 to honour `Cancel()` before reconciling locally.
const CANCEL_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long a live operation may sit at its full expected size on disk while WebView2 still
/// reports `InProgress` before it is reconciled as completed. Chromium keeps a finished transfer
/// `InProgress` while Windows attachment services / antivirus scan it (several seconds for a
/// large executable, and the scan may still quarantine the file), so this is only a last-resort
/// fallback for operations that never report their final state.
const DISK_COMPLETE_STABLE: Duration = Duration::from_secs(20);
/// How long a tab whose navigation was aborted into a download (`NavigationCompleted` with
/// `CONNECTION_ABORTED`) is kept alive while waiting for `DownloadStarting`. Chromium hands the
/// stream to the download subsystem and aborts the navigation first; `DownloadStarting` only
/// fires after the async download-target determination (path, collision, SmartScreen / Safe
/// Browsing), which takes from a few ms to several seconds on slow origins. Closing the
/// controller in that gap kills the download before it is ever reported.
pub(super) const PENDING_DOWNLOAD_GRACE: Duration = Duration::from_secs(15);

pub(super) struct LiveOp {
    pub(super) op: ICoreWebView2DownloadOperation,
    pub(super) tab: u64,
    pub(super) path: String,
    pub(super) last_received: u64,
    pub(super) last_total: Option<u64>,
    pub(super) last_state: DownloadState,
    pub(super) last_can_resume: bool,
    pub(super) cancel_requested_at: Option<Instant>,
    pub(super) disk_complete_seen: Option<(Instant, u64)>,
}

pub(super) struct DownloadStore {
    pub(super) next_id: u64,
    pub(super) ops: HashMap<u64, LiveOp>,
    /// Downloads explicitly paused by the user (some WebView2 builds report `USER_CANCELED`
    /// with `CanResume == true` when `Pause()` is called).
    pub(super) paused: HashSet<u64>,
    /// Originating tab controllers parked invisibly after their tab closed while a download
    /// from that tab was still live. Keeping the controller alive until the transfer finishes
    /// preserves WebView2's COM event sink (`BytesReceivedChanged` / `StateChanged`) and
    /// keeps `Pause`/`Resume`/`Cancel` responsive.
    pub(super) detached_views: HashMap<u64, Live>,
    /// Tabs whose navigation was aborted into a download that WebView2 has not reported yet
    /// (`DownloadStarting` pending): tab -> lease deadline. Such a tab's controller is parked
    /// instead of closed so the event can still fire.
    pub(super) pending_starts: HashMap<u64, Instant>,
    pub(super) default_dir: Option<String>,
    pub(super) last_sync: Option<Instant>,
}

impl DownloadStore {
    pub(super) fn new(next_id: u64, default_dir: Option<String>) -> Self {
        Self {
            next_id: next_id.max(1),
            ops: HashMap::new(),
            paused: HashSet::new(),
            detached_views: HashMap::new(),
            pending_starts: HashMap::new(),
            default_dir,
            last_sync: None,
        }
    }

    pub(super) fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    pub(super) fn has_live(&self) -> bool {
        self.ops.values().any(|o| o.last_state.is_live())
    }

    pub(super) fn has_live_for_tab(&self, tab: u64) -> bool {
        self.ops
            .values()
            .any(|o| o.tab == tab && o.last_state.is_live())
    }

    /// Start (or extend) the grace lease for a download `tab` is about to report.
    pub(super) fn arm_pending_start(&mut self, tab: u64, now: Instant) {
        self.pending_starts.insert(tab, now + PENDING_DOWNLOAD_GRACE);
    }

    pub(super) fn clear_pending_start(&mut self, tab: u64) {
        self.pending_starts.remove(&tab);
    }

    pub(super) fn has_pending_for_tab(&self, tab: u64, now: Instant) -> bool {
        self.pending_starts
            .get(&tab)
            .is_some_and(|&deadline| now < deadline)
    }

    /// The tab owns a running download or is still expected to report one.
    pub(super) fn has_live_or_pending_for_tab(&self, tab: u64, now: Instant) -> bool {
        self.has_live_for_tab(tab) || self.has_pending_for_tab(tab, now)
    }

    /// Time until the next detached-controller cleanup is due (`Duration::ZERO` if an idle
    /// detached view or expired lease is already ready to reap).
    pub(super) fn next_pending_expiry(&self, now: Instant) -> Option<Duration> {
        if self
            .detached_views
            .keys()
            .any(|&tab| !self.has_live_or_pending_for_tab(tab, now))
        {
            return Some(Duration::ZERO);
        }
        self.pending_starts
            .values()
            .map(|&deadline| deadline.saturating_duration_since(now))
            .min()
    }
    pub(super) fn park_detached(&mut self, tab: u64, live: Live) -> Option<Live> {
        self.detached_views.insert(tab, live)
    }

    /// Drop expired leases and take the parked controllers that no longer have a live or
    /// pending download to serve.
    pub(super) fn take_idle_detached(&mut self, now: Instant) -> Vec<Live> {
        self.pending_starts.retain(|_, &mut deadline| now < deadline);
        let idle_tabs: Vec<u64> = self
            .detached_views
            .keys()
            .copied()
            .filter(|&tab| !self.has_live_or_pending_for_tab(tab, now))
            .collect();
        idle_tabs
            .into_iter()
            .filter_map(|tab| self.detached_views.remove(&tab))
            .collect()
    }

    pub(super) fn take_all_detached(&mut self) -> Vec<Live> {
        self.pending_starts.clear();
        self.detached_views.drain().map(|(_, live)| live).collect()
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
        // The navigation that was aborted into this download, if any (see `NavigationCompleted`).
        let handoff = nav.download_handoff.take();

        // 1. Adblock & drive-by download protection (only when shields are active on this site).
        if shield.is_enabled() && !shield.site_disabled(&page) {
            let asked = within(nav.last_gesture.get(), Duration::from_secs(5))
                || (within(nav.chain_started.get(), Duration::from_secs(10))
                    && (nav.chain_host.get()
                        || nav.chain_user.get()
                        || nav.popup_child.get()))
                || within(handoff, PENDING_DOWNLOAD_GRACE);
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
                // Nothing will be reported for this tab: drop the lease so `sync_ops` closes any
                // parked controller safely outside this WebView2 COM callback.
                shared.borrow_mut().downloads.clear_pending_start(tab);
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
        let initial_received = read_bytes_received(&op);

        let id = {
            let mut sh = shared.borrow_mut();
            let id = sh.downloads.alloc_id();
            // The live op now keeps any detached controller alive until the transfer ends.
            sh.downloads.clear_pending_start(tab);
            sh.downloads.ops.insert(
                id,
                LiveOp {
                    op: op.clone(),
                    tab,
                    path: path.clone(),
                    last_received: 0,
                    last_total: total_bytes,
                    last_state: DownloadState::InProgress,
                    last_can_resume: false,
                    cancel_requested_at: None,
                    disk_complete_seen: None,
                },
            );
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

        // Immediately inspect the operation after attaching handlers so fast/cached downloads
        // that already progressed or finished before registration never get stuck at 0%.
        if let Ok(snap) = snapshot_op(&op, false)
            && (snap.state != DownloadState::InProgress
                || snap.received > 0
                || initial_received > 0)
        {
            apply_snapshot(&shared, &tx, id, snap);
        }
        Ok(())
    }));

    let mut token = 0i64;
    unsafe {
        let _ = wv4.add_DownloadStarting(&handler, &mut token);
    }
}

struct OpSnapshot {
    state: DownloadState,
    reason: Option<String>,
    received: u64,
    total: Option<u64>,
    can_resume: bool,
    path: Option<String>,
}

fn snapshot_op(
    op: &ICoreWebView2DownloadOperation,
    user_paused: bool,
) -> windows_core::Result<OpSnapshot> {
    let mut raw_state = COREWEBVIEW2_DOWNLOAD_STATE::default();
    unsafe { op.State(&mut raw_state) }?;

    let mut received = read_bytes_received(op);
    let total = read_total_bytes(op);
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

    let (state, reason) = map_state(raw_state, raw_reason, can_resume, user_paused);
    if state == DownloadState::Completed && received == 0 {
        if let Some(p) = path.as_deref()
            && let Ok(meta) = std::fs::metadata(p)
            && meta.len() > 0
        {
            received = meta.len();
        } else if let Some(t) = total {
            received = t;
        }
    }

    Ok(OpSnapshot {
        state,
        reason,
        received,
        total,
        can_resume,
        path,
    })
}

pub(super) fn close_live_views(views: Vec<Live>) {
    for live in views {
        unsafe {
            let _ = live.controller.SetIsVisible(false);
            let _ = live.controller.Close();
        }
    }
}

fn apply_snapshot(shared: &Rc<RefCell<Shared>>, tx: &EventTx, id: u64, snap: OpSnapshot) {
    enum Emit {
        None,
        Progress {
            received: u64,
            total: Option<u64>,
        },
        State(OpSnapshot),
    }

    let (emit, idle_views) = {
        let mut sh = shared.borrow_mut();
        let Some(entry) = sh.downloads.ops.get_mut(&id) else {
            return;
        };

        if let Some(ref p) = snap.path
            && !p.is_empty()
        {
            entry.path = p.clone();
        }
        let prev_state = entry.last_state;
        let prev_received = entry.last_received;
        let prev_total = entry.last_total;
        let prev_can_resume = entry.last_can_resume;

        let effective_received = snap.received.max(prev_received);
        let effective_total = snap.total.or(prev_total);

        if snap.state == DownloadState::InProgress && prev_state == DownloadState::InProgress {
            entry.last_received = effective_received;
            entry.last_total = effective_total;
            entry.last_can_resume = snap.can_resume;
            if effective_received > prev_received {
                entry.disk_complete_seen = None;
            }
            sh.downloads.paused.remove(&id);
            let changed = effective_received != prev_received || effective_total != prev_total;
            let emit = if changed {
                Emit::Progress {
                    received: effective_received,
                    total: effective_total,
                }
            } else {
                Emit::None
            };
            (emit, Vec::new())
        } else {
            let changed = snap.state != prev_state
                || snap.can_resume != prev_can_resume
                || snap.state.is_finished();
            entry.last_state = snap.state;
            entry.last_received = effective_received;
            entry.last_total = effective_total;
            entry.last_can_resume = snap.can_resume;
            entry.disk_complete_seen = None;

            if snap.state == DownloadState::InProgress {
                entry.cancel_requested_at = None;
                sh.downloads.paused.remove(&id);
            } else if snap.state.is_finished() {
                sh.downloads.paused.remove(&id);
                if !snap.can_resume || snap.state != DownloadState::Failed {
                    sh.downloads.ops.remove(&id);
                }
            }
            let idle = sh.downloads.take_idle_detached(Instant::now());
            let emit = if changed {
                Emit::State(OpSnapshot {
                    received: effective_received,
                    total: effective_total,
                    ..snap
                })
            } else {
                Emit::None
            };
            (emit, idle)
        }
    };

    // Always close detached WebView2 controllers outside the RefCell borrow.
    close_live_views(idle_views);

    match emit {
        Emit::None => {}
        Emit::Progress { received, total } => {
            let _ = tx.send(WebEvent::DownloadProgress {
                id,
                received,
                total,
            });
        }
        Emit::State(s) => {
            let _ = tx.send(WebEvent::DownloadState {
                id,
                state: s.state,
                received: s.received,
                total: s.total,
                can_resume: s.can_resume,
                reason: s.reason,
                path: s.path,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn force_finalize(
    shared: &Rc<RefCell<Shared>>,
    tx: &EventTx,
    id: u64,
    state: DownloadState,
    received: u64,
    total: Option<u64>,
    reason: Option<String>,
    path: Option<String>,
) {
    let idle_views = {
        let mut sh = shared.borrow_mut();
        sh.downloads.paused.remove(&id);
        sh.downloads.ops.remove(&id);
        sh.downloads.take_idle_detached(Instant::now())
    };
    close_live_views(idle_views);
    let _ = tx.send(WebEvent::DownloadState {
        id,
        state,
        received,
        total,
        can_resume: false,
        reason,
        path,
    });
}

/// Returns the file's byte length if the target file is already present on disk, has no
/// `.crdownload` sibling, and (when `expected_total` is known) matches the full size.
///
/// Runs on the UI thread, so it only reads metadata and never opens the file for reading: opening
/// a freshly written executable makes on-access antivirus scan it synchronously, which froze the
/// whole browser for hundreds of milliseconds per poll while a large `.exe` was finishing.
pub(super) fn disk_completed_size(path: &str, expected_total: Option<u64>) -> Option<u64> {
    if path.is_empty() {
        return None;
    }
    let p = Path::new(path);
    let cr = PathBuf::from(format!("{path}.crdownload"));
    if cr.exists() {
        return None;
    }
    let meta = std::fs::metadata(p).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    if let Some(expected) = expected_total
        && expected > 0
        && meta.len() != expected
    {
        return None;
    }
    Some(meta.len())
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
        let shared = Rc::clone(shared);
        let fallback = op.clone();
        let last_emit = Cell::new(Option::<Instant>::None);
        let handler = BytesReceivedChangedEventHandler::create(Box::new(move |sender, _| {
            let op = sender.unwrap_or_else(|| fallback.clone());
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
            {
                let mut sh = shared.borrow_mut();
                if let Some(entry) = sh.downloads.ops.get_mut(&id) {
                    if !entry.last_state.is_live() {
                        return Ok(());
                    }
                    entry.last_received = received.max(entry.last_received);
                    if total.is_some() {
                        entry.last_total = total;
                    }
                    entry.disk_complete_seen = None;
                }
            }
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
        let fallback = op.clone();
        let handler = StateChangedEventHandler::create(Box::new(move |sender, _| {
            let op = sender.unwrap_or_else(|| fallback.clone());
            let user_paused = shared.borrow().downloads.paused.contains(&id);
            if let Ok(snap) = snapshot_op(&op, user_paused) {
                apply_snapshot(&shared, &tx, id, snap);
            }
            Ok(())
        }));
        unsafe {
            let _ = op.add_StateChanged(&handler, &mut token);
        }
    }
}

/// Authoritatively polls every live `ICoreWebView2DownloadOperation` so missed WebView2
/// progress/state callbacks, stalled cancels, or already-finished files on disk are always
/// reconciled promptly.
pub(super) fn sync_ops(shared: &Rc<RefCell<Shared>>, tx: &EventTx) {
    let now = Instant::now();
    // Reap expired pending-download leases and the controllers they were holding.
    let reaped = {
        let mut sh = shared.borrow_mut();
        if sh.downloads.pending_starts.is_empty() && sh.downloads.detached_views.is_empty() {
            Vec::new()
        } else {
            sh.downloads.take_idle_detached(now)
        }
    };
    close_live_views(reaped);
    let live_batch = {
        let mut sh = shared.borrow_mut();
        if !sh.downloads.has_live() {
            return;
        }
        if let Some(prev) = sh.downloads.last_sync
            && now.duration_since(prev) < SYNC_INTERVAL
        {
            return;
        }
        sh.downloads.last_sync = Some(now);
        let paused = sh.downloads.paused.clone();
        sh.downloads
            .ops
            .iter()
            .filter(|(_, o)| o.last_state.is_live())
            .map(|(&id, o)| {
                (
                    id,
                    o.op.clone(),
                    o.path.clone(),
                    o.last_received,
                    o.last_total,
                    o.cancel_requested_at,
                    paused.contains(&id),
                )
            })
            .collect::<Vec<_>>()
    };

    for (id, op, path, last_received, last_total, cancel_requested_at, user_paused) in live_batch {
        match snapshot_op(&op, user_paused) {
            Ok(mut snap) => {
                if snap.state == DownloadState::InProgress {
                    // Enforce a hard upper bound on cancel responsiveness.
                    if let Some(req_at) = cancel_requested_at
                        && now.duration_since(req_at) >= CANCEL_TIMEOUT
                    {
                        force_finalize(
                            shared,
                            tx,
                            id,
                            DownloadState::Canceled,
                            snap.received.max(last_received),
                            snap.total.or(last_total),
                            None,
                            snap.path.or(Some(path)),
                        );
                        continue;
                    }

                    // If WebView2 stopped advancing bytes even though the complete file is
                    // already sitting cleanly on disk, reconcile it as Completed after brief
                    // stability confirmation.
                    let eff_path = snap.path.as_deref().unwrap_or(&path);
                    let eff_total = snap.total.or(last_total);
                    if snap.received == last_received
                        && eff_total.is_some()
                        && let Some(disk_len) = disk_completed_size(eff_path, eff_total)
                    {
                        let ready = {
                            let mut sh = shared.borrow_mut();
                            if let Some(entry) = sh.downloads.ops.get_mut(&id) {
                                match entry.disk_complete_seen {
                                    Some((since, prev_len)) if prev_len == disk_len => {
                                        now.duration_since(since) >= DISK_COMPLETE_STABLE
                                    }
                                    _ => {
                                        entry.disk_complete_seen = Some((now, disk_len));
                                        false
                                    }
                                }
                            } else {
                                false
                            }
                        };
                        if ready {
                            snap.state = DownloadState::Completed;
                            snap.received = disk_len;
                            snap.total = Some(disk_len);
                            snap.can_resume = false;
                            snap.reason = None;
                        }
                    } else if let Some(entry) = shared.borrow_mut().downloads.ops.get_mut(&id) {
                        entry.disk_complete_seen = None;
                    }
                }
                apply_snapshot(shared, tx, id, snap);
            }
            Err(_) => {
                // The COM operation handle is disconnected/closed. Reconcile from disk or
                // finalize cleanly so the UI can never stay stuck.
                if let Some(disk_len) = disk_completed_size(&path, last_total) {
                    force_finalize(
                        shared,
                        tx,
                        id,
                        DownloadState::Completed,
                        disk_len,
                        Some(disk_len),
                        None,
                        Some(path),
                    );
                } else if cancel_requested_at.is_some() {
                    force_finalize(
                        shared,
                        tx,
                        id,
                        DownloadState::Canceled,
                        last_received,
                        last_total,
                        None,
                        Some(path),
                    );
                } else {
                    force_finalize(
                        shared,
                        tx,
                        id,
                        DownloadState::Failed,
                        last_received,
                        last_total,
                        Some("Download interrupted".to_string()),
                        Some(path),
                    );
                }
            }
        }
    }
}

pub(super) fn pause_op(shared: &Rc<RefCell<Shared>>, tx: &EventTx, id: u64) {
    let info = {
        let sh = shared.borrow();
        sh.downloads
            .ops
            .get(&id)
            .map(|o| (o.op.clone(), o.path.clone(), o.last_received, o.last_total))
    };
    let Some((op, path, last_received, last_total)) = info else {
        // Orphaned entry with no live COM handle: reconcile from disk or fail cleanly.
        force_finalize(
            shared,
            tx,
            id,
            DownloadState::Failed,
            0,
            None,
            Some("Download handle unavailable".to_string()),
            None,
        );
        return;
    };

    if let Ok(snap) = snapshot_op(&op, false)
        && snap.state != DownloadState::InProgress
    {
        apply_snapshot(shared, tx, id, snap);
        return;
    }

    shared.borrow_mut().downloads.paused.insert(id);
    let res = unsafe { op.Pause() };
    if res.is_err() {
        shared.borrow_mut().downloads.paused.remove(&id);
    }
    match snapshot_op(&op, res.is_ok()) {
        Ok(snap) => apply_snapshot(shared, tx, id, snap),
        Err(_) => {
            if let Some(disk_len) = disk_completed_size(&path, last_total) {
                force_finalize(
                    shared,
                    tx,
                    id,
                    DownloadState::Completed,
                    disk_len,
                    Some(disk_len),
                    None,
                    Some(path),
                );
            } else {
                force_finalize(
                    shared,
                    tx,
                    id,
                    DownloadState::Failed,
                    last_received,
                    last_total,
                    Some("Download interrupted".to_string()),
                    Some(path),
                );
            }
        }
    }
}

pub(super) fn resume_op(shared: &Rc<RefCell<Shared>>, tx: &EventTx, id: u64) {
    let info = {
        let mut sh = shared.borrow_mut();
        sh.downloads.paused.remove(&id);
        sh.downloads
            .ops
            .get(&id)
            .map(|o| (o.op.clone(), o.path.clone(), o.last_received, o.last_total))
    };
    let Some((op, path, last_received, last_total)) = info else {
        force_finalize(
            shared,
            tx,
            id,
            DownloadState::Failed,
            0,
            None,
            Some("Resume unavailable — retry download".to_string()),
            None,
        );
        return;
    };

    if let Ok(snap) = snapshot_op(&op, false)
        && snap.state == DownloadState::Completed
    {
        apply_snapshot(shared, tx, id, snap);
        return;
    }

    let mut can = BOOL(0);
    let can_resume = unsafe { op.CanResume(&mut can) }.is_ok() && can.as_bool();
    if !can_resume {
        force_finalize(
            shared,
            tx,
            id,
            DownloadState::Failed,
            last_received,
            last_total,
            Some("Resume not supported".to_string()),
            Some(path),
        );
        return;
    }

    let res = unsafe { op.Resume() };
    match snapshot_op(&op, false) {
        Ok(snap) => apply_snapshot(shared, tx, id, snap),
        Err(_) if res.is_err() => force_finalize(
            shared,
            tx,
            id,
            DownloadState::Failed,
            last_received,
            last_total,
            Some("Resume failed".to_string()),
            Some(path),
        ),
        Err(_) => {}
    }
}

pub(super) fn cancel_op(shared: &Rc<RefCell<Shared>>, tx: &EventTx, id: u64) {
    let info = {
        let mut sh = shared.borrow_mut();
        sh.downloads.paused.remove(&id);
        if let Some(entry) = sh.downloads.ops.get_mut(&id) {
            entry.cancel_requested_at = Some(Instant::now());
            Some((
                entry.op.clone(),
                entry.path.clone(),
                entry.last_received,
                entry.last_total,
            ))
        } else {
            None
        }
    };
    let Some((op, path, last_received, last_total)) = info else {
        // Orphaned live entry in UI with no live COM handle: cancel immediately.
        force_finalize(shared, tx, id, DownloadState::Canceled, 0, None, None, None);
        return;
    };

    // If WebView2 already finished the transfer, reflect its true finished state instead of
    // leaving a dead cancel button.
    if let Ok(snap) = snapshot_op(&op, false)
        && snap.state.is_finished()
    {
        apply_snapshot(shared, tx, id, snap);
        return;
    }

    let res = unsafe { op.Cancel() };
    match snapshot_op(&op, false) {
        Ok(snap) if snap.state.is_finished() => {
            apply_snapshot(shared, tx, id, snap);
        }
        Ok(_) if res.is_err() => {
            // `Cancel()` rejected by COM even though state didn't transition: reconcile cleanly.
            if let Some(disk_len) = disk_completed_size(&path, last_total) {
                force_finalize(
                    shared,
                    tx,
                    id,
                    DownloadState::Completed,
                    disk_len,
                    Some(disk_len),
                    None,
                    Some(path),
                );
            } else {
                force_finalize(
                    shared,
                    tx,
                    id,
                    DownloadState::Canceled,
                    last_received,
                    last_total,
                    None,
                    Some(path),
                );
            }
        }
        Ok(_) => {
            // Async transition in flight; `StateChanged` or `sync_ops` (<= 1.5s) will complete it.
        }
        Err(_) => {
            if let Some(disk_len) = disk_completed_size(&path, last_total) {
                force_finalize(
                    shared,
                    tx,
                    id,
                    DownloadState::Completed,
                    disk_len,
                    Some(disk_len),
                    None,
                    Some(path),
                );
            } else {
                force_finalize(
                    shared,
                    tx,
                    id,
                    DownloadState::Canceled,
                    last_received,
                    last_total,
                    None,
                    Some(path),
                );
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> DownloadStore {
        DownloadStore::new(1, None)
    }

    #[test]
    fn pending_start_is_active_until_its_deadline() {
        let mut s = store();
        let t0 = Instant::now();
        assert!(!s.has_pending_for_tab(7, t0));
        s.arm_pending_start(7, t0);
        assert!(s.has_pending_for_tab(7, t0));
        assert!(s.has_live_or_pending_for_tab(7, t0));
        assert!(!s.has_pending_for_tab(8, t0));
        let almost = t0 + PENDING_DOWNLOAD_GRACE - Duration::from_millis(1);
        assert!(s.has_pending_for_tab(7, almost));
        // Expired at, and after, the deadline.
        assert!(!s.has_pending_for_tab(7, t0 + PENDING_DOWNLOAD_GRACE));
        assert!(!s.has_pending_for_tab(7, t0 + PENDING_DOWNLOAD_GRACE * 2));
    }

    #[test]
    fn clearing_ends_the_lease() {
        let mut s = store();
        let t0 = Instant::now();
        s.arm_pending_start(7, t0);
        s.clear_pending_start(7);
        assert!(!s.has_pending_for_tab(7, t0));
        assert!(s.next_pending_expiry(t0).is_none());
    }

    #[test]
    fn rearming_extends_the_lease() {
        let mut s = store();
        let t0 = Instant::now();
        s.arm_pending_start(7, t0);
        let later = t0 + Duration::from_secs(10);
        s.arm_pending_start(7, later);
        assert!(s.has_pending_for_tab(7, t0 + PENDING_DOWNLOAD_GRACE));
    }

    #[test]
    fn next_pending_expiry_is_the_soonest_lease() {
        let mut s = store();
        let t0 = Instant::now();
        assert!(s.next_pending_expiry(t0).is_none());
        s.arm_pending_start(1, t0 + Duration::from_secs(5));
        s.arm_pending_start(2, t0);
        assert_eq!(s.next_pending_expiry(t0), Some(PENDING_DOWNLOAD_GRACE));
        assert_eq!(
            s.next_pending_expiry(t0 + Duration::from_secs(4)),
            Some(PENDING_DOWNLOAD_GRACE - Duration::from_secs(4))
        );
        // Already expired leases report zero rather than underflowing.
        assert_eq!(
            s.next_pending_expiry(t0 + PENDING_DOWNLOAD_GRACE * 3),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn take_idle_detached_prunes_expired_leases() {
        let mut s = store();
        let t0 = Instant::now();
        s.arm_pending_start(1, t0);
        s.arm_pending_start(2, t0 + Duration::from_secs(10));
        assert!(s.take_idle_detached(t0).is_empty());
        assert_eq!(s.pending_starts.len(), 2);
        let after = t0 + PENDING_DOWNLOAD_GRACE;
        assert!(s.take_idle_detached(after).is_empty());
        assert_eq!(s.pending_starts.len(), 1);
        assert!(s.pending_starts.contains_key(&2));
        s.take_all_detached();
        assert!(s.pending_starts.is_empty());
    }
}
