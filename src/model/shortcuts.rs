//! Browser keyboard shortcuts, shared by the native shell and web pages (WebView2 accelerator keys).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    NewTab,
    NewWindow,
    NewIncognitoWindow,
    NewTorWindow,
    CloseTab,
    ReopenClosedTab,
    FocusAddressBar,
    NextTab,
    PrevTab,
    /// Ctrl+1..Ctrl+8 select tab N (0-based); Ctrl+9 selects the last tab.
    SelectTab(usize),
    LastTab,
    Reload,
    HardReload,
    CopyUrl,
    Back,
    Forward,
    ToggleFullscreen,
    ToggleMute,
    ResetZoom,
    OpenSettings,
    OpenHistory,
    OpenDownloads,
    OpenBookmarks,
    ToggleBookmark,
    ToggleBookmarksBar,
    /// Ctrl+Shift+Alt+R: drop every Start Page and top-bar customization.
    ResetCustomization,
}
/// Map a Win32 virtual-key code + modifier state to a shortcut (used for keys pressed inside web pages).
/// Only keys the browser shell owns are listed; everything else stays with the page.
pub fn from_virtual_key(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<Shortcut> {
    const VK_TAB: u32 = 0x09;
    const VK_PRIOR: u32 = 0x21; // Page Up
    const VK_NEXT: u32 = 0x22; // Page Down
    const VK_NUMPAD0: u32 = 0x60;
    const VK_F4: u32 = 0x73;
    const VK_F5: u32 = 0x74;
    const VK_F6: u32 = 0x75;
    const VK_F11: u32 = 0x7A;
    const VK_OEM_COMMA: u32 = 0xBC;

    if ctrl && shift && alt && vk == b'R' as u32 {
        return Some(Shortcut::ResetCustomization);
    }
    if alt && shift && !ctrl && vk == b'N' as u32 {
        return Some(Shortcut::NewTorWindow);
    }
    if alt || (!ctrl && vk != VK_F11 && vk != VK_F6) {
        return None;
    }
    let letter = |c: u8| vk == c as u32;
    match () {
        _ if vk == VK_F11 && !ctrl && !shift => Some(Shortcut::ToggleFullscreen),
        _ if vk == VK_F6 && !ctrl && !shift => Some(Shortcut::FocusAddressBar),
        _ if !ctrl => None,
        _ if letter(b'T') && shift => Some(Shortcut::ReopenClosedTab),
        _ if letter(b'T') => Some(Shortcut::NewTab),
        _ if letter(b'N') && shift => Some(Shortcut::NewIncognitoWindow),
        _ if letter(b'N') => Some(Shortcut::NewWindow),
        _ if (letter(b'R') && shift) || (vk == VK_F5 && !shift) => Some(Shortcut::HardReload),
        _ if letter(b'C') && shift => Some(Shortcut::CopyUrl),
        // Ctrl+Shift+<these> belong to web apps (editors, DevTools), so only match unshifted.
        _ if (letter(b'W') || vk == VK_F4) && !shift => Some(Shortcut::CloseTab),
        _ if (letter(b'L') || letter(b'K') || letter(b'E')) && !shift => {
            Some(Shortcut::FocusAddressBar)
        }
        _ if vk == VK_TAB && shift => Some(Shortcut::PrevTab),
        _ if vk == VK_TAB => Some(Shortcut::NextTab),
        _ if vk == VK_NEXT && !shift => Some(Shortcut::NextTab),
        _ if vk == VK_PRIOR && !shift => Some(Shortcut::PrevTab),
        _ if vk == VK_OEM_COMMA && !shift => Some(Shortcut::OpenSettings),
        _ if letter(b'M') && !shift => Some(Shortcut::ToggleMute),
        _ if letter(b'D') && !shift => Some(Shortcut::ToggleBookmark),
        _ if letter(b'B') && shift => Some(Shortcut::ToggleBookmarksBar),
        _ if letter(b'O') && shift => Some(Shortcut::OpenBookmarks),
        _ if letter(b'H') && !shift => Some(Shortcut::OpenHistory),
        _ if letter(b'J') && !shift => Some(Shortcut::OpenDownloads),
        _ if (b'1' as u32..=b'8' as u32).contains(&vk) && !shift => {
            Some(Shortcut::SelectTab((vk - b'1' as u32) as usize))
        }
        _ if vk == b'9' as u32 && !shift => Some(Shortcut::LastTab),
        _ if (vk == b'0' as u32 || vk == VK_NUMPAD0) && !shift => Some(Shortcut::ResetZoom),
        _ => None,
    }
}

/// Shortcuts for keys pressed while the native shell (window or address bar) has focus.
/// Superset of [`from_virtual_key`]: also reload and Alt+arrow navigation, which a page
/// handles itself when it has focus.
pub fn from_shell_key(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<Shortcut> {
    const VK_LEFT: u32 = 0x25;
    const VK_RIGHT: u32 = 0x27;
    const VK_F5: u32 = 0x74;
    if alt && !ctrl && !shift {
        return match vk {
            VK_LEFT => Some(Shortcut::Back),
            VK_RIGHT => Some(Shortcut::Forward),
            _ => None,
        };
    }
    if !alt && !ctrl && !shift && vk == VK_F5 {
        return Some(Shortcut::Reload);
    }
    if ctrl && !shift && !alt && vk == b'R' as u32 {
        return Some(Shortcut::Reload);
    }
    from_virtual_key(vk, ctrl, shift, alt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_virtual_keys() {
        assert_eq!(
            from_virtual_key(b'T' as u32, true, false, false),
            Some(Shortcut::NewTab)
        );
        assert_eq!(
            from_virtual_key(b'N' as u32, true, true, false),
            Some(Shortcut::NewIncognitoWindow)
        );
        assert_eq!(
            from_virtual_key(b'N' as u32, false, true, true),
            Some(Shortcut::NewTorWindow)
        );
        assert_eq!(
            from_virtual_key(b'N' as u32, true, false, false),
            Some(Shortcut::NewWindow)
        );
        assert_eq!(
            from_virtual_key(b'T' as u32, true, true, false),
            Some(Shortcut::ReopenClosedTab)
        );
        assert_eq!(
            from_virtual_key(b'3' as u32, true, false, false),
            Some(Shortcut::SelectTab(2))
        );
        assert_eq!(
            from_virtual_key(0x09, true, true, false),
            Some(Shortcut::PrevTab)
        );
        assert_eq!(
            from_virtual_key(0x7A, false, false, false),
            Some(Shortcut::ToggleFullscreen)
        );
        assert_eq!(
            from_virtual_key(b'J' as u32, true, false, false),
            Some(Shortcut::OpenDownloads)
        );
        assert_eq!(
            from_virtual_key(b'M' as u32, true, false, false),
            Some(Shortcut::ToggleMute)
        );
        assert_eq!(
            from_virtual_key(b'0' as u32, true, false, false),
            Some(Shortcut::ResetZoom)
        );
        assert_eq!(
            from_virtual_key(0x60, true, false, false),
            Some(Shortcut::ResetZoom)
        );
        assert_eq!(
            from_virtual_key(b'R' as u32, true, true, false),
            Some(Shortcut::HardReload)
        );
        assert_eq!(
            from_virtual_key(0x74, true, false, false),
            Some(Shortcut::HardReload)
        );
        assert_eq!(
            from_virtual_key(b'C' as u32, true, true, false),
            Some(Shortcut::CopyUrl)
        );
        assert_eq!(
            from_virtual_key(b'D' as u32, true, false, false),
            Some(Shortcut::ToggleBookmark)
        );
        assert_eq!(
            from_virtual_key(b'B' as u32, true, true, false),
            Some(Shortcut::ToggleBookmarksBar)
        );
        assert_eq!(
            from_virtual_key(b'O' as u32, true, true, false),
            Some(Shortcut::OpenBookmarks)
        );
        assert_eq!(from_virtual_key(b'T' as u32, false, false, false), None);
        assert_eq!(from_virtual_key(b'C' as u32, true, false, false), None);
        assert_eq!(from_virtual_key(b'T' as u32, true, false, true), None);
        // Ctrl+Shift+L/W and Shift+F11 belong to web apps.
        assert_eq!(from_virtual_key(b'L' as u32, true, true, false), None);
        assert_eq!(from_virtual_key(b'W' as u32, true, true, false), None);
        assert_eq!(from_virtual_key(0x7A, false, true, false), None);
    }
}
