//! Which window owns `session.json`. Every normal window is its own process, so without an
//! owner a second window would restore the first one's tabs (duplicating them) and the last
//! window to close would overwrite everyone else's. The owner is whoever holds a named mutex
//! scoped to the data folder: it restores the session at launch and saves it. Other windows
//! start fresh and take over once the owner exits (Windows releases the mutex with the process,
//! even after a crash), so the session always reflects the last window still open.

use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

use windows::Win32::Foundation::{HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows_core::HSTRING;

thread_local! {
    // Mutex ownership belongs to the thread that acquired it: the UI thread.
    static MUTEX: Cell<Option<HANDLE>> = const { Cell::new(None) };
    static OWNED: Cell<bool> = const { Cell::new(false) };
}

/// Try to become (or confirm being) the session owner. Non-blocking; call on the UI thread.
pub fn try_claim() -> bool {
    if OWNED.get() {
        return true;
    }
    let handle = MUTEX.get().or_else(|| {
        let mut h = DefaultHasher::new();
        crate::model::storage::data_dir()
            .to_string_lossy()
            .to_lowercase()
            .hash(&mut h);
        let name = HSTRING::from(format!("Local\\Terse.Session.{:016x}", h.finish()));
        let handle = unsafe { CreateMutexW(None, false, &name) }.ok()?;
        MUTEX.set(Some(handle));
        Some(handle)
    });
    // Without a mutex (should not happen) behave as before: every window owns the session.
    let Some(handle) = handle else {
        OWNED.set(true);
        return true;
    };
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    let owned = wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED;
    OWNED.set(owned);
    owned
}
