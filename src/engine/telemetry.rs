//! Opt-in diagnostics, built to stay switched on: tiny, bounded and almost free on the disk.
//! Off by default; the Settings switch (`AppSettings::telemetry`) turns it on and off at runtime.
//!
//! While off, nothing is formatted, written or collected: no log file is open, no thread runs,
//! the page guard script is registered without its logging half, and the DevTools tap's extra
//! domains are disabled.
//!
//! While on, every record is sorted into one of three tiers (see [`tier`]):
//! - **Disk**: what a bug report needs (navigations, failures, exceptions, crashes, downloads).
//! - **Count**: blocked requests, folded into one summary line per minute with the top hosts.
//! - **Context**: the firehose (every request and response, page console, DevTools events). It
//!   lives only in a small in-memory ring and reaches the disk solely as a *context dump* around
//!   a problem: a load that never finishes ([`nav_started`]), a crashed renderer, a stuck gate or
//!   a failed DevTools call. Dumps are rate limited.
//!
//! The disk side is cheap by construction: lines are formatted once, URLs lose their query and
//! fragment, long lines are clipped, identical neighbours collapse into `^ xN more`, and a
//! background thread appends the batch with a single write every few seconds (never one write per
//! line). The file rotates at 1 MiB and keeps three older ones, so the log can never exceed 4 MiB.
//! `TERSE_TELEMETRY_VERBOSE=1` writes everything unredacted instead, still capped by the same
//! rotation. `TERSE_TELEMETRY_FILE` overrides the path; the log lives in `<data dir>/logs`.
//!
//! Line format: `+<ms since start> tab=<id> <KIND> <details>`.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often the background thread flushes, checks for stalled loads and writes summaries.
const TICK: Duration = Duration::from_secs(5);
/// Pending text is written early once it reaches this size.
const BATCH_BYTES: usize = 32 * 1024;
/// The active file rotates when a batch would push it past this.
const FILE_CAP: u64 = 1 << 20;
/// Rotated files kept next to the active one (`telemetry.1.log` .. `telemetry.3.log`).
const ROTATED: usize = 3;
/// Memory held by the context ring.
const RING_BYTES: usize = 384 * 1024;
/// Longest record on disk (clipped with an ellipsis).
const LINE_MAX: usize = 320;
/// Longest record in verbose mode.
const VERBOSE_LINE_MAX: usize = 2000;
/// A navigation still unfinished after this is reported as a stalled load.
const STALL_AFTER: Duration = Duration::from_secs(25);
/// Minimum gap between two context dumps, and the most dumps one run may write.
const DUMP_GAP: Duration = Duration::from_secs(30);
const DUMP_MAX: u32 = 16;
/// Ring lines written per dump.
const DUMP_LINES: usize = 160;
/// Blocked-request summaries and wall-clock stamps.
const SUMMARY_EVERY: Duration = Duration::from_secs(60);
const STAMP_EVERY: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tier {
    Disk,
    Count,
    Context,
}

/// Sorts a record by what it is worth. Unknown kinds default to `Disk`, so a new kind is never
/// silently lost (rotation still bounds it).
fn tier(kind: &str, body: &str) -> Tier {
    match kind {
        "NET-REQ" | "NET-RES" | "JS" | "CDP" | "CDP-TARGET" | "CDP-ATTACH" | "CDP-DETACH"
        | "LIFECYCLE" | "FRAME-ATTACHED" | "FRAME-SCHED-NAV" | "FRAME-REQ-NAV" | "FRAME-NAV"
        | "NAV-IN-DOC" | "CLICK" | "OVERLAY-FOCUS" | "SHIELD-EVT" | "SHIELD-HANDLER" => {
            Tier::Context
        }
        // One record per blocked request; the NET-FAIL / BROWSER-LOG echoes of the same
        // request are context only, so each block is counted once.
        "SHIELD-BLOCK" => Tier::Count,
        "NET-FAIL" | "BROWSER-LOG" if body.contains("ERR_BLOCKED_BY_CLIENT") => Tier::Context,
        "BROWSER-LOG" => Tier::Context,
        // Workers cannot take `Fetch.enable`; every worker would log this.
        "CDP-ERR" if body.contains("wasn't found") => Tier::Context,
        _ => Tier::Disk,
    }
}

/// Records that trigger an immediate flush and a context dump.
fn is_urgent(kind: &str, body: &str) -> bool {
    matches!(kind, "GATE-TIMEOUT" | "PROCESS-FAILED" | "LOAD-STALL")
        || (kind == "CDP-ERR" && body.contains("dispatch failed"))
}

/// Drops the query and fragment of every quoted `http(s)` URL (they carry tokens and search
/// terms, and are most of the bytes): `"https://a.test/p?q=1"` becomes `"https://a.test/p?…"`.
fn redact(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find("\"http") {
        let (head, tail) = rest.split_at(i + 1);
        out.push_str(head);
        let end = tail.find('"').unwrap_or(tail.len());
        let (url, after) = tail.split_at(end);
        match url.find(['?', '#']) {
            Some(q) => {
                out.push_str(&url[..q]);
                out.push_str("?…");
            }
            None => out.push_str(url),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn clip(s: &mut String, max: usize) {
    if s.len() > max {
        let mut n = max;
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
        s.push('…');
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `telemetry.log` -> `telemetry.<n>.log`.
fn rotated_path(path: &Path, n: usize) -> PathBuf {
    path.with_extension(format!("{n}.log"))
}

struct Loading {
    since: Instant,
    url: String,
    reported: bool,
}

struct State {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    start: Instant,
    verbose: bool,
    generation: u64,
    /// Formatted text waiting for the next single write.
    pending: String,
    /// Newest context records, bounded by `RING_BYTES`.
    ring: VecDeque<(u64, String)>,
    ring_bytes: usize,
    /// The last disk record (without its timestamp) and how many identical ones followed it.
    last_tail: String,
    repeats: u32,
    blocked: u32,
    hosts: HashMap<String, u32>,
    loading: HashMap<u64, Loading>,
    dumps: u32,
    last_dump: Option<Instant>,
    last_summary: Instant,
    last_stamp: Instant,
}

impl State {
    fn open(path: &Path, verbose: bool) -> Option<State> {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let now = Instant::now();
        let mut state = State {
            path: path.to_path_buf(),
            file: None,
            size: 0,
            start: now,
            verbose,
            generation: 0,
            pending: String::new(),
            ring: VecDeque::new(),
            ring_bytes: 0,
            last_tail: String::new(),
            repeats: 0,
            blocked: 0,
            hosts: HashMap::new(),
            loading: HashMap::new(),
            dumps: 0,
            last_dump: None,
            last_summary: now,
            last_stamp: now,
        };
        state.reopen()?;
        if state.size >= FILE_CAP {
            state.rotate();
        }
        state.pending.push_str(&format!(
            "# terse telemetry run start, unix {} v{} verbose={verbose}\n",
            unix_now(),
            env!("CARGO_PKG_VERSION")
        ));
        Some(state)
    }

    /// Opens the active file for appending (no read or seek ever; the size is stat'ed once).
    fn reopen(&mut self) -> Option<()> {
        let file = OpenOptions::new().create(true).append(true).open(&self.path).ok()?;
        self.size = file.metadata().map_or(0, |m| m.len());
        self.file = Some(file);
        Some(())
    }

    fn rotate(&mut self) {
        self.file = None;
        let _ = fs::remove_file(rotated_path(&self.path, ROTATED));
        for n in (1..ROTATED).rev() {
            let _ = fs::rename(rotated_path(&self.path, n), rotated_path(&self.path, n + 1));
        }
        let _ = fs::rename(&self.path, rotated_path(&self.path, 1));
        if self.reopen().is_some() {
            self.pending.insert_str(0, &format!("# continued, unix {}\n", unix_now()));
        }
    }

    fn ring_push(&mut self, tab: u64, line: String) {
        self.ring_bytes += line.len();
        self.ring.push_back((tab, line));
        while self.ring_bytes > RING_BYTES {
            let Some((_, old)) = self.ring.pop_front() else { break };
            self.ring_bytes -= old.len();
        }
    }

    fn count(&mut self, body: &str) {
        self.blocked += 1;
        let Some(i) = body.find("url=\"") else { return };
        let url = &body[i + 5..];
        let url = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let host = url.split(['/', '"', ':', '?']).next().unwrap_or("");
        if !host.is_empty() && (self.hosts.len() < 64 || self.hosts.contains_key(host)) {
            *self.hosts.entry(host.to_string()).or_default() += 1;
        }
    }

    /// Files one record. Returns true when it is urgent (caller dumps context and flushes).
    fn record(&mut self, tab: u64, kind: &str, body: &str) -> bool {
        let urgent = is_urgent(kind, body);
        let tier = tier(kind, body);
        if tier == Tier::Count {
            self.count(body);
        }
        let ms = self.start.elapsed().as_millis();
        let mut line = format!("+{ms} tab={tab} {kind} {body}");
        if !self.verbose {
            line = redact(&line);
        }
        clip(&mut line, if self.verbose { VERBOSE_LINE_MAX } else { LINE_MAX });
        if tier != Tier::Disk && !self.verbose {
            self.ring_push(tab, line);
            return urgent;
        }
        let tail = line.split_once(' ').map_or("", |(_, t)| t);
        if !self.last_tail.is_empty() && self.last_tail == tail {
            self.repeats += 1;
            return urgent;
        }
        self.note_repeats();
        self.last_tail = tail.to_string();
        self.pending.push_str(&line);
        self.pending.push('\n');
        if self.pending.len() >= BATCH_BYTES {
            self.flush();
        }
        urgent
    }

    fn note_repeats(&mut self) {
        if self.repeats > 0 {
            self.pending.push_str(&format!("  ^ x{} more\n", self.repeats));
            self.repeats = 0;
        }
    }

    /// Appends the pending text with one write, rotating first when it would not fit.
    fn flush(&mut self) {
        self.note_repeats();
        if self.pending.is_empty() {
            return;
        }
        let len = self.pending.len() as u64;
        if self.size > 0 && self.size + len > FILE_CAP {
            self.rotate();
        }
        let len = self.pending.len() as u64;
        if let Some(file) = self.file.as_mut()
            && file.write_all(self.pending.as_bytes()).is_ok()
        {
            self.size += len;
        }
        self.pending.clear();
    }

    /// Writes the newest ring records of `tab` (and of the app itself) as a block, rate limited.
    fn dump(&mut self, tab: u64, reason: &str, now: Instant) {
        if self.verbose {
            return;
        }
        let gap_ok = self.last_dump.is_none_or(|t| now.duration_since(t) >= DUMP_GAP);
        if self.dumps >= DUMP_MAX || !gap_ok {
            return;
        }
        self.dumps += 1;
        self.last_dump = Some(now);
        let mut lines: Vec<&str> = self
            .ring
            .iter()
            .rev()
            .filter(|(t, _)| tab == 0 || *t == tab || *t == 0)
            .take(DUMP_LINES)
            .map(|(_, l)| l.as_str())
            .collect();
        lines.reverse();
        let mut block = format!("# context for tab {tab} ({reason}), {} records\n", lines.len());
        for l in lines {
            block.push_str(l);
            block.push('\n');
        }
        block.push_str("# end context\n");
        self.note_repeats();
        self.pending.push_str(&block);
    }

    fn summarize(&mut self) {
        if self.blocked == 0 {
            return;
        }
        let mut top: Vec<(&String, &u32)> = self.hosts.iter().collect();
        top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let top: Vec<String> = top.iter().take(5).map(|(h, n)| format!("{h}x{n}")).collect();
        let ms = self.start.elapsed().as_millis();
        self.note_repeats();
        self.pending
            .push_str(&format!("+{ms} tab=0 SHIELD-BLOCKS n={} top={}\n", self.blocked, top.join(",")));
        self.blocked = 0;
        self.hosts.clear();
    }

    fn nav_started(&mut self, tab: u64, url: &str, now: Instant) {
        let mut url = url.split(['?', '#']).next().unwrap_or("").to_string();
        clip(&mut url, 120);
        self.loading.insert(tab, Loading { since: now, url, reported: false });
    }

    /// The periodic work: stalled loads, summaries, stamps, then the batched write.
    fn tick(&mut self, now: Instant) {
        let stalled: Vec<(u64, u64, String)> = self
            .loading
            .iter_mut()
            .filter(|(_, l)| !l.reported && now.duration_since(l.since) >= STALL_AFTER)
            .map(|(&tab, l)| {
                l.reported = true;
                (tab, now.duration_since(l.since).as_secs(), l.url.clone())
            })
            .collect();
        for (tab, secs, url) in stalled {
            let ms = self.start.elapsed().as_millis();
            self.note_repeats();
            self.pending
                .push_str(&format!("+{ms} tab={tab} LOAD-STALL secs={secs} url={url:?}\n"));
            self.dump(tab, "load stalled", now);
        }
        if now.duration_since(self.last_summary) >= SUMMARY_EVERY {
            self.last_summary = now;
            self.summarize();
        }
        if !self.pending.is_empty() && now.duration_since(self.last_stamp) >= STAMP_EVERY {
            self.last_stamp = now;
            let ms = self.start.elapsed().as_millis();
            self.pending.push_str(&format!("# +{ms} unix {}\n", unix_now()));
        }
        self.flush();
    }

    /// Last write before the log closes.
    fn finish(&mut self) {
        self.summarize();
        self.flush();
    }
}

static ON: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static SINK: Mutex<Option<State>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();

fn log_path() -> PathBuf {
    if let Some(path) = std::env::var_os("TERSE_TELEMETRY_FILE") {
        return PathBuf::from(path);
    }
    crate::model::storage::logs_dir().join("telemetry.log")
}

fn sink() -> std::sync::MutexGuard<'static, Option<State>> {
    SINK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The background thread: one wake-up every `TICK`, gone as soon as telemetry is switched off.
fn worker(generation: u64) {
    let mut guard = sink();
    loop {
        guard = match WAKE.wait_timeout(guard, TICK) {
            Ok((g, _)) => g,
            Err(e) => e.into_inner().0,
        };
        match guard.as_mut() {
            Some(state) if state.generation == generation => state.tick(Instant::now()),
            _ => return,
        }
    }
}

/// Switches telemetry on or off. Off flushes and closes the log, stops the thread and all
/// collection. Always stays disabled in incognito mode so private URLs are never logged to disk.
pub fn set_enabled(on: bool) {
    let on = on && !crate::model::storage::is_incognito();
    let mut guard = sink();
    if !on {
        ON.store(false, Ordering::Relaxed);
        if let Some(mut state) = guard.take() {
            state.finish();
        }
        WAKE.notify_all();
        return;
    }
    if guard.is_some() {
        return;
    }
    let verbose = std::env::var_os("TERSE_TELEMETRY_VERBOSE").is_some_and(|v| v != "0");
    let Some(mut state) = State::open(&log_path(), verbose) else { return };
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    state.generation = generation;
    *guard = Some(state);
    ON.store(true, Ordering::Relaxed);
    drop(guard);
    let _ = std::thread::Builder::new()
        .name("terse-telemetry".into())
        .spawn(move || worker(generation));
}

/// True when records are being collected (lets callers skip building expensive details).
pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

/// `log!(tab, kind, format_args!(..))`: files one record. The arguments (including any calls
/// inside `format_args!`) are only evaluated while telemetry is on, so off costs one atomic load.
macro_rules! log {
    ($tab:expr, $kind:expr, $details:expr $(,)?) => {
        if $crate::engine::telemetry::enabled() {
            $crate::engine::telemetry::write($tab, $kind, $details);
        }
    };
}
pub(crate) use log;

/// Files one record (use `log!`, which skips building the details while off).
pub fn write(tab: u64, kind: &str, details: std::fmt::Arguments) {
    if !enabled() {
        return;
    }
    let body = details.to_string();
    let mut guard = sink();
    let Some(state) = guard.as_mut() else { return };
    if state.record(tab, kind, &body) {
        state.dump(tab, kind, Instant::now());
        state.flush();
    }
}

/// A navigation of `tab` was requested or has started. If [`nav_finished`] does not follow within
/// `STALL_AFTER`, a `LOAD-STALL` record and the tab's recent context reach the log.
pub fn nav_started(tab: u64, url: &str) {
    if !enabled() {
        return;
    }
    if let Some(state) = sink().as_mut() {
        state.nav_started(tab, url, Instant::now());
    }
}

/// The navigation of `tab` finished, failed, was stopped, or the tab went away.
pub fn nav_finished(tab: u64) {
    if !enabled() {
        return;
    }
    if let Some(state) = sink().as_mut() {
        state.loading.remove(&tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("terse-telemetry-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("telemetry.log")
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn redact_drops_query_and_fragment_only_inside_urls() {
        let line = r#"+5 tab=1 NAV uri="https://a.test/p?token=abc&x=1#frag" ok=1?2"#;
        assert_eq!(redact(line), r#"+5 tab=1 NAV uri="https://a.test/p?…" ok=1?2"#);
        assert_eq!(redact(r#"url="https://a.test/plain""#), r#"url="https://a.test/plain""#);
    }

    #[test]
    fn tiers_split_the_firehose_from_the_evidence() {
        assert_eq!(tier("NET-REQ", ""), Tier::Context);
        assert_eq!(tier("JS", ""), Tier::Context);
        assert_eq!(tier("SHIELD-BLOCK", "url=\"https://a/\""), Tier::Count);
        assert_eq!(tier("NET-FAIL", "error=net::ERR_BLOCKED_BY_CLIENT"), Tier::Context);
        assert_eq!(tier("NET-FAIL", "error=net::ERR_CONNECTION_RESET"), Tier::Disk);
        assert_eq!(tier("NAV", ""), Tier::Disk);
        assert_eq!(tier("EXCEPTION", ""), Tier::Disk);
        assert_eq!(tier("SOMETHING-NEW", ""), Tier::Disk);
        assert_eq!(tier("CDP-ERR", "Fetch.enable failed: 'Fetch.enable' wasn't found"), Tier::Context);
        assert!(is_urgent("GATE-TIMEOUT", ""));
        assert!(is_urgent("CDP-ERR", "x dispatch failed"));
        assert!(!is_urgent("CDP-ERR", "x failed"));
    }

    #[test]
    fn noisy_records_stay_in_memory_and_the_ring_is_bounded() {
        let path = temp("ring");
        let mut s = State::open(&path, false).unwrap();
        for i in 0..20_000 {
            s.record(1, "NET-REQ", &format!("GET url=\"https://a.test/{i}?secret=1\""));
            s.record(1, "JS", "console noise");
        }
        s.record(1, "NAV", "uri=\"https://a.test/?q=private\" => ALLOW");
        s.flush();
        let text = read(&path);
        assert!(text.contains("NAV uri=\"https://a.test/?…\" => ALLOW"), "{text}");
        assert!(!text.contains("NET-REQ") && !text.contains("secret") && !text.contains("private"));
        assert!(s.ring_bytes <= RING_BYTES);
        assert!(text.len() < 1024, "disk stayed tiny: {} bytes", text.len());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn identical_neighbours_collapse() {
        let path = temp("dedupe");
        let mut s = State::open(&path, false).unwrap();
        for _ in 0..50 {
            s.record(2, "NET-FAIL", "error=net::ERR_CONNECTION_RESET url=\"https://a.test/\"");
        }
        s.record(2, "NAV", "next");
        s.flush();
        let text = read(&path);
        assert_eq!(text.matches("NET-FAIL").count(), 1, "{text}");
        assert!(text.contains("^ x49 more"), "{text}");
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn blocked_requests_become_one_summary_line() {
        let path = temp("blocks");
        let mut s = State::open(&path, false).unwrap();
        for _ in 0..30 {
            s.record(1, "SHIELD-BLOCK", "GET type=Script url=\"https://ads.test/x.js?id=1\" page=\"p\"");
        }
        s.record(1, "SHIELD-BLOCK", "GET type=Ping url=\"https://trk.test/p\" page=\"p\"");
        s.finish();
        let text = read(&path);
        assert!(!text.contains("SHIELD-BLOCK "), "{text}");
        assert!(text.contains("SHIELD-BLOCKS n=31 top=ads.testx30,trk.testx1"), "{text}");
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn disk_use_is_hard_capped_by_rotation() {
        let path = temp("rotate");
        let mut s = State::open(&path, false).unwrap();
        for i in 0..60_000 {
            s.record(1, "EXCEPTION", &format!("unique failure number {i} {}", "x".repeat(200)));
        }
        s.flush();
        let dir = path.parent().unwrap();
        let files: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
        let total: u64 = files.iter().map(|f| f.metadata().unwrap().len()).sum();
        assert!(files.len() <= ROTATED + 1, "{} files", files.len());
        assert!(total <= (ROTATED as u64 + 1) * FILE_CAP, "{total} bytes");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stalled_load_dumps_its_recent_context_once() {
        let path = temp("stall");
        let mut s = State::open(&path, false).unwrap();
        let t0 = Instant::now();
        s.record(7, "NET-REQ", "GET url=\"https://a.test/doc\"");
        s.record(8, "NET-REQ", "GET url=\"https://other.test/\"");
        s.nav_started(7, "https://a.test/page?x=1", t0);
        s.nav_started(8, "https://b.test/", t0);
        s.loading.remove(&8);
        s.tick(t0 + Duration::from_secs(10));
        assert!(!read(&path).contains("LOAD-STALL"));
        s.tick(t0 + STALL_AFTER + Duration::from_secs(1));
        s.tick(t0 + STALL_AFTER + Duration::from_secs(6));
        let text = read(&path);
        assert_eq!(text.matches("LOAD-STALL").count(), 1, "{text}");
        assert!(text.contains("url=\"https://a.test/page\""), "{text}");
        assert!(text.contains("# context for tab 7 (load stalled), 1 records"), "{text}");
        assert!(text.contains("https://a.test/doc") && !text.contains("other.test"), "{text}");
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn context_dumps_are_rate_limited() {
        let path = temp("dumps");
        let mut s = State::open(&path, false).unwrap();
        let t0 = Instant::now();
        s.record(1, "NET-REQ", "GET url=\"https://a.test/\"");
        s.dump(1, "first", t0);
        s.dump(1, "too soon", t0 + Duration::from_secs(1));
        s.flush();
        let text = read(&path);
        assert!(text.contains("(first)") && !text.contains("too soon"), "{text}");
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn verbose_mode_keeps_everything_unredacted() {
        let path = temp("verbose");
        let mut s = State::open(&path, true).unwrap();
        s.record(1, "NET-REQ", "GET url=\"https://a.test/p?q=1\"");
        s.flush();
        assert!(read(&path).contains("NET-REQ GET url=\"https://a.test/p?q=1\""));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
