//! Opt-in UI-thread stall profiler, switched in Settings (`AppSettings::perf_log`). While on, any
//! scope slower than `MIN` is appended to `perf.log` in the logs folder. Off, a scope costs one
//! relaxed atomic load and writes nothing.

use std::fs::File;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MIN: Duration = Duration::from_millis(4);

static ON: AtomicBool = AtomicBool::new(false);
static SINK: Mutex<Option<File>> = Mutex::new(None);

/// Switches the profiler on (fresh `perf.log`) or off (file closed).
/// Always stays disabled in incognito mode.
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
    let Ok(mut file) = File::create(crate::model::storage::logs_dir().join("perf.log")) else {
        return;
    };
    let _ = writeln!(file, "# ms label detail (scopes slower than {} ms)", MIN.as_millis());
    *sink = Some(file);
    ON.store(true, Ordering::Relaxed);
}

pub struct Scope {
    label: &'static str,
    detail: u32,
    t0: Option<Instant>,
}

pub fn scope(label: &'static str, detail: u32) -> Scope {
    Scope { label, detail, t0: ON.load(Ordering::Relaxed).then(Instant::now) }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let Some(t0) = self.t0 else { return };
        let d = t0.elapsed();
        if d < MIN {
            return;
        }
        let mut sink = SINK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = sink.as_mut() {
            let _ = writeln!(f, "{:>8.2} {} {:#x}", d.as_secs_f64() * 1e3, self.label, self.detail);
        }
    }
}
