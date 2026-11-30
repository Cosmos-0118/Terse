//! Opt-in diagnostics: one line per guard decision, written to `telemetry.log`. Off by default;
//! the Settings switch (`AppSettings::telemetry`) turns it on and off at runtime.
//!
//! While off, nothing is formatted, written or collected: no log file is open, the page guard
//! script is registered without its logging half, and the DevTools tap's extra domains are
//! disabled. The log lives in `<data dir>/logs` (in every build, never the repository);
//! `TERSE_TELEMETRY_FILE` overrides the path. Each time telemetry is switched on the previous log
//! is kept as `telemetry-<unix time>.log` (the newest 8 are retained) and a fresh
//! `telemetry.log` begins.
//!
//! Line format: `+<ms since start> tab=<id> <KIND> <details>`.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Sink {
    file: File,
    start: Instant,
}

static ON: AtomicBool = AtomicBool::new(false);
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

fn log_path() -> PathBuf {
    if let Some(path) = std::env::var_os("TERSE_TELEMETRY_FILE") {
        return PathBuf::from(path);
    }
    crate::model::storage::logs_dir().join("telemetry.log")
}

/// Switches telemetry on or off. Off closes the log file and stops all collection.
/// Always stays disabled in incognito mode so private URLs are never logged to disk.
pub fn set_enabled(on: bool) {
    let on = on && !crate::model::storage::is_incognito();
    let mut sink = SINK.lock().unwrap_or_else(|e| e.into_inner());
    if !on {
        ON.store(false, Ordering::Relaxed);
        *sink = None;
        return;
    }
    if sink.is_some() {
        return;
    }
    let path = log_path();
    archive_previous(&path);
    let Ok(mut file) = File::create(path) else { return };
    let epoch = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let _ = writeln!(file, "# terse telemetry, started at unix time {epoch}");
    *sink = Some(Sink { file, start: Instant::now() });
    ON.store(true, Ordering::Relaxed);
}

/// True when records are being written (lets callers skip building expensive details).
pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

/// `log!(tab, kind, format_args!(..))`: appends one record. The arguments (including any calls
/// inside `format_args!`) are only evaluated while telemetry is on, so off costs one atomic load.
macro_rules! log {
    ($tab:expr, $kind:expr, $details:expr $(,)?) => {
        if $crate::engine::telemetry::enabled() {
            $crate::engine::telemetry::write($tab, $kind, $details);
        }
    };
}
pub(crate) use log;

/// Appends one record (use `log!`, which skips building the details while off).
pub fn write(tab: u64, kind: &str, details: std::fmt::Arguments) {
    if !enabled() {
        return;
    }
    let Ok(mut guard) = SINK.lock() else { return };
    let Some(sink) = guard.as_mut() else { return };
    let ms = sink.start.elapsed().as_millis();
    let _ = writeln!(sink.file, "+{ms} tab={tab} {kind} {details}");
}

/// Moves the last run's log aside so a restart never destroys data, keeping the newest 8.
fn archive_previous(path: &std::path::Path) {
    const KEEP: usize = 8;
    let (Some(dir), Ok(meta)) = (path.parent(), std::fs::metadata(path)) else { return };
    if meta.len() > 0 {
        let stamp = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let _ = std::fs::rename(path, dir.join(format!("telemetry-{stamp}.log")));
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut old: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("telemetry-") && n.ends_with(".log"))
        })
        .collect();
    old.sort();
    let excess = old.len().saturating_sub(KEEP);
    for stale in old.into_iter().take(excess) {
        let _ = std::fs::remove_file(stale);
    }
}
