//! User settings and the search engines they can pick from.

use serde::{Deserialize, Serialize};

use super::omnibox::{host_of, looks_like_url, normalize_url, origin_of};
use super::storage::{load_json, save_json};

/// Most shortcuts a user can pin to the New Tab page.
pub const MAX_SHORTCUTS: usize = 10;

impl SiteShortcut {
    /// Default icon location, used until the site's own favicon is known.
    pub fn icon_url(&self) -> String {
        format!("{}/favicon.ico", self.url.trim_end_matches('/'))
    }
}

/// A site the user pinned to the New Tab page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteShortcut {
    pub url: String,
    pub title: String,
}

/// Colour theme of the browser chrome and native pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeId {
    /// Follows the Windows light / dark app mode.
    System,
    Light,
    #[default]
    Dark,
    CatppuccinMocha,
    Nord,
    TokyoNight,
    Gruvbox,
    RosePine,
    Dracula,
}

impl ThemeId {
    pub const ALL: [ThemeId; 9] = [
        ThemeId::System,
        ThemeId::Light,
        ThemeId::Dark,
        ThemeId::CatppuccinMocha,
        ThemeId::Nord,
        ThemeId::TokyoNight,
        ThemeId::Gruvbox,
        ThemeId::RosePine,
        ThemeId::Dracula,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ThemeId::System => "System",
            ThemeId::Light => "Light",
            ThemeId::Dark => "Dark",
            ThemeId::CatppuccinMocha => "Catppuccin",
            ThemeId::Nord => "Nord",
            ThemeId::TokyoNight => "Tokyo Night",
            ThemeId::Gruvbox => "Gruvbox",
            ThemeId::RosePine => "Rosé Pine",
            ThemeId::Dracula => "Dracula",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SearchEngine {
    Google,
    DuckDuckGo,
    Bing,
    Brave,
    Startpage,
}

impl SearchEngine {
    pub const ALL: [SearchEngine; 5] = [
        SearchEngine::Google,
        SearchEngine::DuckDuckGo,
        SearchEngine::Bing,
        SearchEngine::Brave,
        SearchEngine::Startpage,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SearchEngine::Google => "Google",
            SearchEngine::DuckDuckGo => "DuckDuckGo",
            SearchEngine::Bing => "Bing",
            SearchEngine::Brave => "Brave Search",
            SearchEngine::Startpage => "Startpage",
        }
    }

    /// Site shown under the engine's name in Settings.
    pub fn domain(self) -> &'static str {
        match self {
            SearchEngine::Google => "google.com",
            SearchEngine::DuckDuckGo => "duckduckgo.com",
            SearchEngine::Bing => "bing.com",
            SearchEngine::Brave => "search.brave.com",
            SearchEngine::Startpage => "startpage.com",
        }
    }

    /// Favicon shown as the engine's logo in Settings.
    pub fn icon_url(self) -> &'static str {
        match self {
            SearchEngine::Google => "https://www.google.com/favicon.ico",
            SearchEngine::DuckDuckGo => "https://duckduckgo.com/favicon.ico",
            SearchEngine::Bing => "https://www.bing.com/favicon.ico",
            SearchEngine::Brave => "https://search.brave.com/favicon.ico",
            SearchEngine::Startpage => "https://www.startpage.com/favicon.ico",
        }
    }

    pub fn template(self) -> &'static str {
        match self {
            SearchEngine::Google => "https://www.google.com/search?q={q}",
            SearchEngine::DuckDuckGo => "https://duckduckgo.com/?q={q}",
            SearchEngine::Bing => "https://www.bing.com/search?q={q}",
            SearchEngine::Brave => "https://search.brave.com/search?q={q}",
            SearchEngine::Startpage => "https://www.startpage.com/do/search?q={q}",
        }
    }

    pub fn search_url(self, query: &str) -> String {
        self.template()
            .replace("{q}", &urlencoding::encode(query.trim()))
    }
}

/// Per-source controls for address bar autocomplete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutocompleteSettings {
    /// Fetch live search suggestions from the chosen search engine (URLs & filters are never sent).
    pub search_suggestions: bool,
    /// Inline-complete high-confidence visited domains as you type (turn off for strict literal input).
    pub inline_autofill: bool,
    /// Suggest visited pages from browsing history, ranked by frecency.
    pub history: bool,
    /// Suggest saved bookmarks.
    pub bookmarks: bool,
    /// Offer "Switch to tab" for pages already open in another tab.
    pub open_tabs: bool,
    /// Instant calculator, unit conversions, site bangs (`!yt`, `!gh`), and `>` commands.
    pub quick_tools: bool,
}

impl Default for AutocompleteSettings {
    fn default() -> Self {
        Self {
            search_suggestions: true,
            inline_autofill: true,
            history: true,
            bookmarks: true,
            open_tabs: true,
            quick_tools: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub search_engine: SearchEngine,
    pub theme: ThemeId,
    /// Ask sites without their own dark mode to render dark (Chromium auto-dark).
    pub force_dark_pages: bool,
    pub adblock_enabled: bool,
    /// Write diagnostics to `telemetry.log`. Off by default; when off nothing is collected.
    pub telemetry: bool,
    /// Record UI stalls to `perf.log`. Off by default; when off nothing is measured.
    pub perf_log: bool,
    pub restore_session: bool,
    /// Show the most visited sites on the New Tab page.
    pub show_recent_sites: bool,
    /// Show the slim bookmarks bar below the toolbar.
    pub show_bookmarks_bar: bool,
    /// Sites pinned to the New Tab page by the user.
    pub shortcuts: Vec<SiteShortcut>,
    /// Sites where the user turned shields off (a host also covers its subdomains).
    pub shield_off_sites: Vec<String>,
    /// Id of the active Start Page theme under `<data dir>/themes`; `None` keeps the native page.
    pub start_page: Option<String>,
    /// Let the Start Page theme recolour the tab strip and toolbar (its `chrome` colours).
    /// Picking a built-in theme in Appearance turns this off so the pick actually shows.
    pub start_page_chrome: bool,
    /// Custom folder for downloads (`None` uses the system Downloads folder).
    pub download_dir: Option<String>,
    /// Enable Chromium's built-in multi-stream parallel downloading for large files.
    pub parallel_downloads: bool,
    /// Offer to save passwords in the WebView2 profile (off: use a password manager).
    pub save_passwords: bool,
    /// Fill addresses and other form fields from what was typed before.
    pub autofill_forms: bool,
    /// Let sites discover Chromecast / smart-TV receivers on the local network.
    pub casting: bool,
    /// Speculatively load pages a site hints you'll open next (Prerender2).
    pub preload_pages: bool,
    /// Force GPU rasterization and zero-copy raster uploads.
    pub gpu_rasterization: bool,
    /// Granular address-bar autocomplete preferences.
    pub autocomplete: AutocompleteSettings,
}

/// Settings baked into the WebView2 environment at launch; changing one takes a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineFlags {
    pub parallel_downloads: bool,
    pub casting: bool,
    pub preload_pages: bool,
    pub gpu_rasterization: bool,
}

impl EngineFlags {
    pub fn from_settings(s: &AppSettings) -> Self {
        Self {
            parallel_downloads: s.parallel_downloads,
            casting: s.casting,
            preload_pages: s.preload_pages,
            gpu_rasterization: s.gpu_rasterization,
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            search_engine: SearchEngine::Google,
            theme: ThemeId::Dark,
            force_dark_pages: false,
            adblock_enabled: true,
            telemetry: false,
            perf_log: false,
            restore_session: true,
            show_recent_sites: false,
            show_bookmarks_bar: false,
            shortcuts: Vec::new(),
            shield_off_sites: Vec::new(),
            start_page: None,
            start_page_chrome: true,
            download_dir: None,
            parallel_downloads: true,
            save_passwords: false,
            autofill_forms: false,
            casting: false,
            preload_pages: false,
            gpu_rasterization: false,
            autocomplete: AutocompleteSettings::default(),
        }
    }
}

impl AppSettings {
    pub fn load() -> Self {
        load_json("settings.json")
    }

    pub fn save(&self) {
        save_json("settings.json", self);
    }

    /// Pin the site typed by the user. Returns false if it isn't an address, is already
    /// pinned, or the list is full.
    pub fn add_shortcut(&mut self, raw: &str) -> bool {
        if !looks_like_url(raw) || self.shortcuts.len() >= MAX_SHORTCUTS {
            return false;
        }
        let url = origin_of(&normalize_url(raw));
        let Some(host) = host_of(&url) else { return false };
        if self.shortcuts.iter().any(|s| host_of(&s.url).as_deref() == Some(host.as_str())) {
            return false;
        }
        self.shortcuts.push(SiteShortcut { url, title: host });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_shortcuts_once() {
        let mut s = AppSettings::default();
        assert!(s.add_shortcut("github.com/rust-lang"));
        assert!(!s.add_shortcut("https://www.github.com"));
        assert!(!s.add_shortcut("not a site"));
        assert_eq!(s.shortcuts[0].url, "https://github.com");
        assert_eq!(s.shortcuts[0].title, "github.com");
    }

    #[test]
    fn builds_search_urls() {
        assert_eq!(
            SearchEngine::DuckDuckGo.search_url("rust egui"),
            "https://duckduckgo.com/?q=rust%20egui"
        );
    }

    #[test]
    fn old_settings_files_keep_the_dark_theme() {
        let s: AppSettings = serde_json::from_str(r#"{"adblock_enabled":false}"#).unwrap();
        assert_eq!(s.theme, ThemeId::Dark);
        assert!(!s.force_dark_pages);
        let s: AppSettings = serde_json::from_str(r#"{"theme":"Nord"}"#).unwrap();
        assert_eq!(s.theme, ThemeId::Nord);
    }

    #[test]
    fn start_page_colours_the_top_bar_unless_turned_off() {
        let s: AppSettings = serde_json::from_str(r#"{"start_page":"theme-1"}"#).unwrap();
        assert!(s.start_page_chrome);
        let s: AppSettings = serde_json::from_str(r#"{"start_page_chrome":false}"#).unwrap();
        assert!(!s.start_page_chrome);
    }
}
