//! On-disk persistence: the data directory and atomic JSON load/save helpers.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// Process-wide incognito flag. Once enabled at startup, defense-in-depth guards across
/// persistence, logging, and OS integration refuse to write browsing traces to the normal profile.
static INCOGNITO: AtomicBool = AtomicBool::new(false);

pub fn set_incognito(on: bool) {
    INCOGNITO.store(on, Ordering::SeqCst);
}

pub fn is_incognito() -> bool {
    INCOGNITO.load(Ordering::Relaxed)
}

pub fn data_dir() -> PathBuf {
    // `TERSE_DATA_DIR` points the whole app (settings, session, WebView2 profile, logs) at a
    // throwaway folder so automated runs never touch the real profile.
    if let Some(dir) = std::env::var_os("TERSE_DATA_DIR").filter(|d| !d.is_empty()) {
        let dir = PathBuf::from(dir);
        if !is_incognito() {
            let _ = std::fs::create_dir_all(&dir);
        }
        return dir;
    }
    if let Some(proj) = directories::ProjectDirs::from("dev", "terse", "Terse") {
        let dir = proj.data_local_dir().to_path_buf();
        if !is_incognito() {
            let _ = std::fs::create_dir_all(&dir);
        }
        return dir;
    }
    let fallback = PathBuf::from(".terse-data");
    if !is_incognito() {
        let _ = std::fs::create_dir_all(&fallback);
    }
    fallback
}

/// Where diagnostic logs (`telemetry.log`, `perf.log`) live: `<data dir>/logs`, never the repo.
pub fn logs_dir() -> PathBuf {
    let dir = data_dir().join("logs");
    if !is_incognito() {
        let _ = std::fs::create_dir_all(&dir);
    }
    dir
}

pub fn load_json<T: for<'de> Deserialize<'de> + Default>(name: &str) -> T {
    std::fs::read_to_string(data_dir().join(name))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Write via a PID-unique temp file + rename so a crash or concurrent process can't leave a
/// truncated JSON file. Refuses to write in incognito mode (defense-in-depth).
pub fn save_json<T: Serialize>(name: &str, value: &T) {
    if is_incognito() {
        return;
    }
    save_json_unconditional(name, value);
}

/// Explicit persistence path for deliberate user actions allowed from incognito (bookmarks only).
pub fn save_json_explicit<T: Serialize>(name: &str, value: &T) {
    save_json_unconditional(name, value);
}

/// Like [`save_json`] / [`save_json_explicit`], but the write happens on a blocking worker, so
/// disk, NTFS and antivirus latency (10-30 ms spikes) never lands on the UI thread. The value
/// is snapshotted now; if writers finish out of order, an older snapshot never replaces a newer
/// one, and a later synchronous save (shutdown flush) supersedes any still pending.
pub fn save_json_in_background<T>(rt: &tokio::runtime::Handle, name: &'static str, value: &T, explicit: bool)
where
    T: Serialize + Clone + Send + 'static,
{
    if !explicit && is_incognito() {
        return;
    }
    let generation = next_generation(name);
    let value = value.clone();
    rt.spawn_blocking(move || write_generation(name, &value, generation));
}

fn save_json_unconditional<T: Serialize>(name: &str, value: &T) {
    write_generation(name, value, next_generation(name));
}

/// Per file: `(newest generation issued, newest generation written)`.
fn generations() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, (u64, u64)>> {
    static GENERATIONS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (u64, u64)>>,
    > = std::sync::OnceLock::new();
    GENERATIONS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn next_generation(name: &str) -> u64 {
    let mut map = generations();
    let entry = map.entry(name.to_string()).or_default();
    entry.0 += 1;
    entry.0
}

/// Records that `generation` is being written; false if a newer snapshot already was.
fn claim_generation(name: &str, generation: u64) -> bool {
    let mut map = generations();
    let entry = map.entry(name.to_string()).or_default();
    if generation <= entry.1 {
        return false;
    }
    entry.1 = generation;
    true
}

fn write_generation<T: Serialize>(name: &str, value: &T, generation: u64) {
    let Ok(json) = serde_json::to_string_pretty(value) else {
        return;
    };
    let _guard = write_lock();
    if !claim_generation(name, generation) {
        return;
    }
    let _ = write_atomic_locked(name, json.as_bytes(), false);
}

/// Serializes every write to the data directory, so background and shutdown saves never
/// interleave on a temp file.
pub fn write_lock() -> std::sync::MutexGuard<'static, ()> {
    static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Replace `<data dir>/<name>` with `bytes` via a PID-unique temp file + rename, so readers see
/// either the old or the new file, never a truncated one. `durable` also flushes the data to
/// disk before the rename, so a power cut or OS crash cannot leave the renamed file empty or
/// zero-filled (NTFS journals the rename, not the data). Caller must hold [`write_lock`] when
/// other writers of `name` may run concurrently; `save_json*` take it themselves.
pub fn write_atomic_locked(name: &str, bytes: &[u8], durable: bool) -> std::io::Result<()> {
    use std::io::Write;
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(name);
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        Ok(())
    })();
    let result = written.and_then(|()| std::fs::rename(&tmp, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_snapshot_never_replaces_a_newer_one() {
        let name = "ordering-test.json";
        let older = next_generation(name);
        let newer = next_generation(name);
        assert!(newer > older);
        assert!(claim_generation(name, newer));
        assert!(!claim_generation(name, older), "stale background write is dropped");
        assert!(!claim_generation(name, newer), "the same snapshot is not written twice");
        let latest = next_generation(name);
        assert!(claim_generation(name, latest));
    }

    #[test]
    fn files_are_ordered_independently() {
        let a = next_generation("order-a.json");
        let b = next_generation("order-b.json");
        assert!(claim_generation("order-b.json", b));
        assert!(claim_generation("order-a.json", a));
    }
}
