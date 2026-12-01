//! Everything that talks to Win32 / Direct2D / DirectWrite directly.

pub mod autocomplete_popup;
pub mod clipboard;
pub mod clock;
pub mod edit_box;
pub mod filedialog;
pub mod gfx;
pub mod menu;
pub mod session_owner;
pub mod shell_icon;
pub mod toast;
pub mod tooltip;
pub mod wake;
pub mod window;

/// False when the user turned off "Animation effects" in Windows (Accessibility > Visual
/// effects); motion that is only decorative should then be skipped.
pub fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows_core::BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || on.as_bool()
}
