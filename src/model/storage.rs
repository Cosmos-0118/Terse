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

fn save_json_unconditional<T: Serialize>(name: &str, value: &T) {
    let Ok(json) = serde_json::to_string_pretty(value) else {
        return;
    };
    let _guard = write_lock();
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
