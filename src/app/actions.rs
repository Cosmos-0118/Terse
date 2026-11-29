//! Requests the UI and window shell make of the browser controller.

use crate::model::settings::SearchEngine;

/// UI -> controller requests.
#[derive(Debug, Clone)]
pub enum AppAction {
    NewTab,
    CloseTab(u64),
    SelectTab(u64),
    MoveTab {
        id: u64,
        to: usize,
    },
    /// Text typed into the address bar (URL or search terms).
    Submit(String),
    /// Open a URL in the current tab.
    Open(String),
    Back,
    Forward,
    Reload,
    Stop,
    OpenSettings,
    ToggleAdblock,
    /// Open the popup / follow the redirect the shield just blocked.
    AllowBlocked,
    /// Turn shields off (or back on) for the current site.
    ToggleSiteTrust,
    UpdateFilterLists,
    SetSearchEngine(SearchEngine),
    SetRestoreSession(bool),
    SetTelemetry(bool),
    HideTopSite(String),
    SetShowRecentSites(bool),
    /// Settings: ask for a site to pin, typed into the address bar.
    AddShortcutPrompt,
    /// Unpin the shortcut with this URL.
    RemoveShortcut(String),
    ClearTopSites,
    /// Give keyboard focus back to the page (e.g. Escape in the address bar).
    FocusPage,
    /// Start editing the address bar (clicked the field or the New Tab search box).
    BeginEdit,
    Minimize,
    ToggleMaximize,
    CloseWindow,
}

/// Window operations the controller asks the shell to perform.
pub enum WinCmd {
    Minimize,
    ToggleMaximize,
    Close,
    Fullscreen(bool),
    Title(String),
}
