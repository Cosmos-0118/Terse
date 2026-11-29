//! Neutral dark theme modelled on modern browser chrome (Chrome / Edge dark).

use crate::platform::gfx::Color;

/// Tab strip background (window frame).
pub const FRAME: Color = Color::rgb(28, 29, 32);
/// Toolbar and active tab.
pub const TOOLBAR: Color = Color::rgb(43, 44, 48);
/// Inactive tab on hover.
pub const TAB_HOVER: Color = Color::rgb(37, 38, 42);
/// Address bar field.
pub const FIELD: Color = Color::rgb(30, 31, 34);
pub const FIELD_HOVER: Color = Color::rgb(36, 37, 41);
/// Native pages (New Tab, Settings).
pub const PAGE: Color = Color::rgb(32, 33, 36);
pub const CARD: Color = Color::rgb(41, 42, 46);
/// Translucent white washes for hover / press.
pub const BUTTON_HOVER: Color = Color::rgba(255, 255, 255, 0.07);
pub const BUTTON_PRESS: Color = Color::rgba(255, 255, 255, 0.12);

pub const BORDER: Color = Color::rgb(60, 61, 66);
pub const DIVIDER: Color = Color::rgb(52, 53, 58);

pub const TEXT: Color = Color::rgb(232, 234, 237);
pub const TEXT_DIM: Color = Color::rgb(154, 160, 166);
pub const TEXT_FAINT: Color = Color::rgb(110, 115, 122);
/// Toolbar / caption icons at rest (brightens to `TEXT` on hover).
pub const ICON: Color = Color::rgb(199, 202, 207);

pub const ACCENT: Color = Color::rgb(138, 180, 248);
pub const ACCENT_STRONG: Color = Color::rgb(66, 133, 244);
pub const DANGER: Color = Color::rgb(242, 139, 130);
pub const SUCCESS: Color = Color::rgb(129, 201, 149);
