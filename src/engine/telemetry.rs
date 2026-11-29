//! Temporary diagnostics: one line per guard decision, written to `telemetry.log` in the
//! repository root (debug builds), or to `TERSE_TELEMETRY_FILE` in any build. Set
//! `TERSE_TELEMETRY=0` to turn it off. On every start the previous log is kept as
//! `telemetry-<unix time>.log` (the newest 8 are retained) and a fresh `telemetry.log` begins.
//!
//! Line format: `+<ms since start> tab=<id> <KIND> <details>`.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Sink {
    file: File,
    start: Instant,
}

static SINK: OnceLock<Option<Mutex<Sink>>> = OnceLock::new();

fn sink() -> Option<&'static Mutex<Sink>> {
    SINK.get_or_init(|| {
        if std::env::var("TERSE_TELEMETRY").is_ok_and(|v| v == "0") {
            return None;
        }
        let path = std::env::var_os("TERSE_TELEMETRY_FILE").map(PathBuf::from).or_else(|| {
            cfg!(debug_assertions)
                .then(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/telemetry.log")))
        })?;
        archive_previous(&path);
        let mut file = File::create(path).ok()?;
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let _ = writeln!(file, "# terse telemetry, started at unix time {epoch}");
        Some(Mutex::new(Sink { file, start: Instant::now() }))
    })
    .as_ref()
}

/// True when records are being written (lets callers skip building expensive details).
pub fn enabled() -> bool {
    sink().is_some()
}

/// Appends one record. Details are only formatted when telemetry is on.
pub fn log(tab: u64, kind: &str, details: std::fmt::Arguments) {
    let Some(sink) = sink() else { return };
    let Ok(mut sink) = sink.lock() else { return };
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
