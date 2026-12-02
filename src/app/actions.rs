//! Requests the UI and window shell make of the browser controller.

use crate::model::permissions::PermKind;
use crate::model::settings::{DohProvider, SearchEngine, ThemeId};
use crate::platform::gfx::Pt;

/// Startup configuration parsed from the command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchConfig {
    pub incognito: bool,
    pub tor: bool,
    pub initial_url: Option<String>,
    /// Where to open, inherited from the window that spawned this one.
    pub window: Option<WindowPlacement>,
}

/// Screen rectangle (physical pixels) and state for a newly spawned window, so it opens on its
/// opener's monitor and is maximized when the opener is maximized or full screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
}

impl WindowPlacement {
    const FLAG: &str = "--window=";

    pub fn to_arg(self) -> String {
        let Self { x, y, w, h, maximized } = self;
        format!("{}{x},{y},{w},{h},{}", Self::FLAG, maximized as u8)
    }

    /// Parses `--window=x,y,w,h,maximized`; anything malformed is ignored.
    pub fn parse(arg: &str) -> Option<Self> {
        let mut it = arg.strip_prefix(Self::FLAG)?.split(',');
        let mut num = || it.next()?.trim().parse::<i32>().ok();
        let (x, y, w, h, max) = (num()?, num()?, num()?, num()?, num()?);
        if it.next().is_some() || !(200..=32_000).contains(&w) || !(200..=32_000).contains(&h) {
            return None;
        }
        let maximized = match max {
            0 => false,
            1 => true,
            _ => return None,
        };
        Some(Self { x, y, w, h, maximized })
    }
}

/// UI -> controller requests.
#[derive(Debug, Clone)]
pub enum AppAction {
    NewTab,
    NewWindow,
    NewIncognitoWindow,
    NewTorWindow,
    OpenInIncognito(String),
    OpenInTor(String),
    IncognitoMenu {
        pos: Pt,
    },
    IncognitoLauncherMenu {
        pos: Pt,
    },
    NewTorCircuit,
    RetryTor,
    RemoveTorBundle,
    UpdateTorBundle,
    /// Ask GitHub whether a newer Terse has been released.
    CheckForUpdates,
    /// Download and install the release the last check found (or open its page when this copy
    /// can't update itself).
    InstallUpdate,
    /// Open the latest release's page in a new tab.
    OpenReleasePage,
    SetIncognitoDoh(DohProvider),
    SetIncognitoDohStrict(bool),
    SetIncognitoHttpsFirst(bool),
    SetIncognitoStrictTracking(bool),
    SetIncognitoWebRtcBlock(bool),
    SetIncognitoGpcReferer(bool),
    SetIncognitoAntiFingerprint(bool),
    SetIncognitoProxyPrompt,
    ClearIncognitoProxy,
    CloseTab(u64),
    CloseTabForce(u64),
    CloseOtherTabs(u64),
    CloseTabsToRight(u64),
    ReopenClosedTab,
    SelectTab(u64),
    TogglePinTab(u64),
    ToggleMuteTab(u64),
    DuplicateTabById(u64),
    ReloadTab(u64),
    TabContextMenu {
        id: u64,
        pos: Pt,
    },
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
    BackInNewTab,
    ForwardInNewTab,
    Reload,
    DuplicateTab,
    Stop,
    OpenSettings,
    ResetZoom,
    OpenHistory,
    OpenDownloads,
    OpenBookmarks,
    ToggleBookmark,
    SetShowBookmarksBar(bool),
    RemoveBookmark(u64),
    BeginRenameBookmark(u64),
    RenameBookmark {
        id: u64,
        title: String,
    },
    CopyBookmarkUrl(u64),
    AddBookmarkFolder(String),
    RemoveBookmarkFolder(String),
    MoveBookmarkToFolder {
        id: u64,
        folder: Option<String>,
    },
    OpenBookmarkFolderMenu {
        folder: String,
        pos: Pt,
    },
    OpenBookmarkOverflowMenu {
        skip_folders: usize,
        skip_items: usize,
        pos: Pt,
    },
    BookmarkContextMenu {
        id: u64,
        pos: Pt,
    },
    BookmarksBarContextMenu {
        pos: Pt,
    },
    OpenAllInFolder(String),
    ToggleAdblock,
    AllowBlocked,
    /// Turn shields off (or back on) for the current site.
    ToggleSiteTrust,
    /// The padlock was clicked: what this site may do, and the shield for it.
    SiteMenu {
        pos: Pt,
    },
    /// Answer the permission question in the toolbar.
    AnswerPermission(bool),
    /// Allow, block, or (`None`) ask again for one permission on the active site.
    SetSitePermission {
        kind: PermKind,
        allow: Option<bool>,
    },
    /// Forget every permission saved for the active site.
    ResetSitePermissions,
    UpdateFilterLists,
    SetSearchEngine(SearchEngine),
    SetTheme(ThemeId),
    /// Let the Start Page theme colour the top bar (or hand it back to the Appearance theme).
    SetStartPageChrome(bool),
    SetForceDarkPages(bool),
    /// Windows switched between light and dark mode.
    SystemThemeChanged,
    SetRestoreSession(bool),
    SetTelemetry(bool),
    SetPerfLog(bool),
    HideTopSite(String),
    SetShowRecentSites(bool),
    /// Settings: ask for a site to pin, typed into the address bar.
    AddShortcutPrompt,
    /// Unpin the shortcut with this URL.
    RemoveShortcut(String),
    ClearTopSites,
    /// Open a URL in a new tab next to the current one.
    OpenNewTab(String),
    /// History page: remove one visit.
    RemoveHistory { url: String, time: u64 },
    ClearHistory,
    /// History page: clear cookies/site data and/or cached files, optionally only since a
    /// Unix time.
    ClearBrowsingData { cookies: bool, cache: bool, since: Option<u64> },
    ClearBlockLog,
    /// Give keyboard focus back to the page (e.g. Escape in the address bar).
    FocusPage,
    /// Start editing the address bar (clicked the field or the New Tab search box).
    BeginEdit,
    Minimize,
    ToggleMaximize,
    CloseWindow,
    /// Open Settings on the Customize section.
    OpenCustomize,
    /// Use this Start Page theme for New Tab (`None`: the built-in page).
    SetStartPage(Option<String>),
    /// Create a theme from the starter template and use it.
    NewTheme,
    /// Restore the active theme's starter files (the old ones are snapshotted first).
    ResetTheme,
    /// Restore the active theme's last snapshot.
    UndoTheme,
    ReloadStartPage,
    OpenThemeFolder,
    OpenEffectsFolder,
    /// Show the diagnostics log folder in Explorer.
    OpenLogsFolder,
    /// Drop every Start Page and top-bar customization.
    ResetCustomization,
    /// Permanently delete a theme folder.
    DeleteTheme(String),
    /// Copy the briefing for AI coding agents to the clipboard.
    CopyAgentPrompt,
    /// Pick an image, GIF or video wallpaper for the active theme.
    ChooseWallpaper,
    RemoveWallpaper,
    /// Colour the top bar from the wallpaper's palette.
    MatchTopBar,
    /// Open the theme code editor in its own tab.
    OpenEditor,
    /// Downloads page and transfer controls.
    OpenDownload(u64),
    ShowDownloadInFolder(u64),
    PauseDownload(u64),
    ResumeDownload(u64),
    CancelDownload(u64),
    RetryDownload(u64),
    CopyDownloadUrl(u64),
    RemoveDownload(u64),
    ClearFinishedDownloads,
    ChooseDownloadFolder,
    ResetDownloadFolder,
    OpenDownloadFolder,
    SetParallelDownloads(bool),
    SetSavePasswords(bool),
    SetAutofillForms(bool),
    SetCasting(bool),
    SetPreloadPages(bool),
    SetGpuRasterization(bool),
    SetAcSearchSuggestions(bool),
    SetAcInlineAutofill(bool),
    SetAcHistory(bool),
    SetAcBookmarks(bool),
    SetAcOpenTabs(bool),
    SetAcQuickTools(bool),
}
/// An entry in a native Win32 popup menu requested by the controller.
#[derive(Debug, Clone)]
pub enum ContextMenuEntry {
    Item {
        label: String,
        enabled: bool,
        checked: bool,
        action: AppAction,
    },
    Separator,
}

/// Window operations the controller asks the shell to perform.
pub enum WinCmd {
    Minimize,
    ToggleMaximize,
    Close,
    Fullscreen(bool),
    /// Bring the browser window to the front (restoring it if minimized).
    Activate,
    /// Show a notification card.
    Toast(Box<crate::platform::toast::ToastData>),
    /// Take a notification card down.
    ToastClose(u64),
    Title(String),
    PopupMenu {
        pos: Pt,
        entries: Vec<ContextMenuEntry>,
    },
}
