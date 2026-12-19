//! Tabs and the internal pages they can show.

use super::omnibox::host_of;

pub const NEW_TAB_URL: &str = "terse://newtab";
pub const SETTINGS_URL: &str = "terse://settings";
pub const HISTORY_URL: &str = "terse://history";
pub const DOWNLOADS_URL: &str = "terse://downloads";
pub const BOOKMARKS_URL: &str = "terse://bookmarks";
pub const INCOGNITO_URL: &str = "terse://incognito";
/// Settings opened on Privacy and security (ad blocking and the activity log).
pub const PRIVACY_URL: &str = "terse://settings/privacy";
/// Settings opened on Blocked requests (what the shield stopped this session).
pub const BLOCKED_URL: &str = "terse://settings/blocked";
pub const EDITOR_URL: &str = "terse://editor";
/// Settings opened on Customize (Start Page themes, effects, top-bar colours).
pub const CUSTOMIZE_URL: &str = "terse://settings/customize";
/// Settings opened on Diagnostics (opt-in logging).
pub const DIAGNOSTICS_URL: &str = "terse://settings/diagnostics";
/// Pages that became Settings sections; old sessions may still hold them.
const LEGACY_SETTINGS_URLS: [&str; 2] = ["terse://adblock", "terse://diagnostics"];

/// What occupies a tab's content area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    NewTab,
    Settings,
    History,
    Downloads,
    Bookmarks,
    /// Incognito privacy details (`terse://incognito`).
    Incognito,
    /// The Start Page theme editor (shown by the shared Start Page web view).
    Editor,
    Web,
}

impl Page {
    pub fn of(url: &str) -> Page {
        match url {
            "" | NEW_TAB_URL | "about:blank" => Page::NewTab,
            SETTINGS_URL | PRIVACY_URL | BLOCKED_URL | DIAGNOSTICS_URL | CUSTOMIZE_URL => Page::Settings,
            u if LEGACY_SETTINGS_URLS.contains(&u) => Page::Settings,
            HISTORY_URL => Page::History,
            DOWNLOADS_URL => Page::Downloads,
            BOOKMARKS_URL => Page::Bookmarks,
            INCOGNITO_URL => Page::Incognito,
            EDITOR_URL => Page::Editor,
            _ => Page::Web,
        }
    }
}

/// Loading milestone reported by the web engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum LoadStage {
    #[default]
    Idle,
    /// Navigation requested / awaiting response (TTFB).
    Starting,
    /// Response bytes arrived and new document is committing.
    ContentLoading,
    /// HTML parsed and DOM is ready.
    DomReady,
    /// Load completed; bar sweeps smoothly to 100% and fades out.
    Finishing,
    /// Load stopped/cancelled; bar fades out smoothly from its current width.
    Stopping,
}

/// Per-tab smooth loading bar state (frame-rate-independent exponential easing).
#[derive(Debug, Clone, Copy, Default)]
pub struct LoadProgress {
    pub stage: LoadStage,
    /// Rendered fill fraction in `0.0..=1.0`.
    pub value: f32,
    /// Rendered opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Seconds elapsed since this navigation started (drives the active shimmer phase).
    pub elapsed: f32,
}

impl LoadProgress {
    pub fn start(&mut self) {
        // Avoid jerking back to 0 when `NavigationStarting` arrives right after `navigate()`.
        if self.stage == LoadStage::Starting && self.elapsed < 0.5 {
            self.opacity = 1.0;
            return;
        }
        self.stage = LoadStage::Starting;
        self.value = 0.03;
        self.opacity = 1.0;
        self.elapsed = 0.0;
    }

    pub fn content_loading(&mut self) {
        if self.stage == LoadStage::Idle {
            self.value = self.value.max(0.12);
            self.opacity = 1.0;
            self.elapsed = 0.0;
        }
        if self.stage < LoadStage::ContentLoading {
            self.stage = LoadStage::ContentLoading;
        }
    }

    pub fn dom_ready(&mut self) {
        if self.stage != LoadStage::Idle && self.stage < LoadStage::DomReady {
            self.stage = LoadStage::DomReady;
        }
    }

    pub fn finish(&mut self) {
        if !matches!(self.stage, LoadStage::Idle | LoadStage::Stopping) {
            self.stage = LoadStage::Finishing;
        }
    }

    pub fn stop(&mut self) {
        if self.stage != LoadStage::Idle {
            self.stage = LoadStage::Stopping;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_visible(&self) -> bool {
        self.stage != LoadStage::Idle && self.opacity > 0.004 && self.value > 0.0
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.stage,
            LoadStage::Starting | LoadStage::ContentLoading | LoadStage::DomReady
        )
    }

    /// Advance the bar by `dt` seconds. Returns `true` while still animating.
    pub fn advance(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        let ease = |cur: f32, target: f32, rate: f32| -> f32 {
            cur + (target - cur) * (1.0 - (-rate * dt).exp())
        };
        match self.stage {
            LoadStage::Idle => false,
            LoadStage::Starting => {
                self.elapsed += dt;
                self.opacity = ease(self.opacity, 1.0, 18.0);
                if self.value < 0.24 {
                    self.value = ease(self.value, 0.26, 4.8);
                } else {
                    self.value = ease(self.value, 0.42, 0.45);
                }
                true
            }
            LoadStage::ContentLoading => {
                self.elapsed += dt;
                self.opacity = ease(self.opacity, 1.0, 18.0);
                if self.value < 0.64 {
                    self.value = ease(self.value, 0.68, 5.5);
                } else {
                    self.value = ease(self.value, 0.84, 0.55);
                }
                true
            }
            LoadStage::DomReady => {
                self.elapsed += dt;
                self.opacity = ease(self.opacity, 1.0, 18.0);
                if self.value < 0.88 {
                    self.value = ease(self.value, 0.90, 7.5);
                } else {
                    self.value = ease(self.value, 0.96, 0.6);
                }
                true
            }
            LoadStage::Finishing => {
                self.elapsed += dt;
                self.value = ease(self.value, 1.0, 16.0);
                if self.value >= 0.994 {
                    self.value = 1.0;
                }
                if self.value >= 0.96 {
                    self.opacity = ease(self.opacity, 0.0, 11.0);
                    if self.opacity <= 0.008 {
                        self.reset();
                        return false;
                    }
                }
                true
            }
            LoadStage::Stopping => {
                self.opacity = ease(self.opacity, 0.0, 14.0);
                if self.opacity <= 0.008 {
                    self.reset();
                    return false;
                }
                true
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub load: LoadProgress,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub web_can_go_back: bool,
    pub web_can_go_forward: bool,
    /// Native-page navigation history across transitions to/from internal pages.
    pub back_stack: Vec<String>,
    pub fwd_stack: Vec<String>,
    pub favicon_url: Option<String>,
    pub blocked: u64,
    /// Opened by a page with `window.open`; stays a web page even while it is `about:blank`.
    pub popup: bool,
    pub pinned: bool,
    pub playing_audio: bool,
    pub muted: bool,
    pub zoom: f64,
    /// Where the page's main video was (seconds) when last reported; 0 = nothing to resume.
    pub media_time: f64,
    /// Text typed in the address bar and left unsubmitted when focus moved away (tab switch);
    /// put back when this tab is selected again. Memory only.
    pub draft: Option<String>,
    /// The tab whose page opened this window; closing this tab while it is still the one
    /// selected from birth returns there. Cleared once the user switches away from it.
    pub opener: Option<u64>,
}

impl Tab {
    pub fn new(id: u64, url: &str) -> Self {
        let mut tab = Self {
            id,
            url: url.to_string(),
            title: String::new(),
            loading: false,
            load: LoadProgress::default(),
            can_go_back: false,
            can_go_forward: false,
            web_can_go_back: false,
            web_can_go_forward: false,
            back_stack: Vec::new(),
            fwd_stack: Vec::new(),
            favicon_url: None,
            blocked: 0,
            popup: false,
            pinned: false,
            playing_audio: false,
            muted: false,
            zoom: 1.0,
            media_time: 0.0,
            draft: None,
            opener: None,
        };
        tab.title = tab.fallback_title();
        tab
    }
    pub fn page(&self) -> Page {
        if self.popup && self.url == "about:blank" {
            return Page::Web;
        }
        Page::of(&self.url)
    }

    pub fn fallback_title(&self) -> String {
        match self.page() {
            Page::NewTab => "New Tab".to_string(),
            Page::Settings => "Settings".to_string(),
            Page::History => "History".to_string(),
            Page::Downloads => "Downloads".to_string(),
            Page::Bookmarks => "Bookmarks".to_string(),
            Page::Incognito => "Incognito details".to_string(),
            Page::Editor => "Edit theme".to_string(),
            Page::Web => host_of(&self.url).unwrap_or_else(|| self.url.clone()),
        }
    }

    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            "Untitled"
        } else {
            &self.title
        }
    }

    pub fn zoom_percent(&self) -> u32 {
        (self.zoom * 100.0).round() as u32
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoom_percent() != 100
    }

    pub fn sync_nav_flags(&mut self) {
        let web = self.page() == Page::Web;
        self.can_go_back = (web && self.web_can_go_back) || !self.back_stack.is_empty();
        self.can_go_forward = (web && self.web_can_go_forward) || !self.fwd_stack.is_empty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_internal_pages() {
        assert_eq!(Page::of(NEW_TAB_URL), Page::NewTab);
        assert_eq!(Page::of(SETTINGS_URL), Page::Settings);
        assert_eq!(Page::of(HISTORY_URL), Page::History);
        assert_eq!(Page::of(DOWNLOADS_URL), Page::Downloads);
        assert_eq!(Page::of(BOOKMARKS_URL), Page::Bookmarks);
        assert_eq!(Page::of(INCOGNITO_URL), Page::Incognito);
        assert_eq!(Page::of(PRIVACY_URL), Page::Settings);
        assert_eq!(Page::of(BLOCKED_URL), Page::Settings);
        assert_eq!(Page::of("terse://adblock"), Page::Settings);
        assert_eq!(Page::of(DIAGNOSTICS_URL), Page::Settings);
        assert_eq!(Page::of("terse://diagnostics"), Page::Settings);
        assert_eq!(Page::of("https://example.com"), Page::Web);
    }
    #[test]
    fn load_progress_reaches_completion_and_idles() {
        let mut p = LoadProgress::default();
        assert!(!p.is_visible());

        p.start();
        assert!(p.is_visible());
        assert!(p.is_active());
        let v0 = p.value;
        for _ in 0..10 {
            assert!(p.advance(0.016));
        }
        assert!(p.value > v0);

        // Duplicate start right away does not jump backward.
        let v_before_dup = p.value;
        p.start();
        assert!(p.value >= v_before_dup);

        p.content_loading();
        for _ in 0..15 {
            assert!(p.advance(0.016));
        }
        assert!(p.value > 0.45);

        p.dom_ready();
        for _ in 0..15 {
            assert!(p.advance(0.016));
        }
        assert!(p.value > 0.75);

        p.finish();
        let mut steps = 0;
        while p.advance(0.016) && steps < 120 {
            steps += 1;
        }
        assert_eq!(p.stage, LoadStage::Idle);
        assert!(!p.is_visible());
    }

    #[test]
    fn zoom_and_nav_flags_behave() {
        let mut t = Tab::new(1, "https://example.com");
        assert!(!t.is_zoomed());
        assert_eq!(t.zoom_percent(), 100);
        t.zoom = 1.25;
        assert!(t.is_zoomed());
        assert_eq!(t.zoom_percent(), 125);

        t.back_stack.push(NEW_TAB_URL.into());
        t.sync_nav_flags();
        assert!(t.can_go_back);
        assert!(!t.can_go_forward);

        t.back_stack.clear();
        t.web_can_go_forward = true;
        t.sync_nav_flags();
        assert!(!t.can_go_back);
        assert!(t.can_go_forward);
    }
}
