//! Fast, local-first address bar autocomplete engine.
//!
//! Combines a pre-aggregated frecency index (history + bookmarks + top sites + shortcuts +
//! direct-typed bonuses), open-tab matching ("Switch to tab"), instant calculator and unit
//! conversions, site search bangs (`!yt`, `!gh`, `!w`, ...), Firefox/Chrome-style scope
//! filters (`*`, `^`, `%`, `>`, `@bookmarks`, `@history`, `@tabs`, `@actions`), Tab-to-Search,
//! internal `terse://` pages, and non-hijacking inline domain completion.

use std::collections::{HashMap, HashSet};

use super::bookmarks::Bookmarks;
use super::history::History;
use super::omnibox::{display_url, host_of, looks_like_url, normalize_url, origin_of, resolve_input};
use super::session::Session;
use super::settings::{AutocompleteSettings, SearchEngine, SiteShortcut};
use super::tab::{
    BLOCKED_URL, BOOKMARKS_URL, CUSTOMIZE_URL, DIAGNOSTICS_URL, DOWNLOADS_URL, EDITOR_URL, HISTORY_URL,
    INCOGNITO_URL, PRIVACY_URL, Page, SETTINGS_URL, Tab,
};

/// Maximum suggestions shown in the dropdown.
pub const MAX_RESULTS: usize = 8;

/// Site-specific search shortcut (`!yt query`, `!gh query`, or Tab-to-Search on a host).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bang {
    pub tag: &'static str,
    pub aliases: &'static [&'static str],
    pub name: &'static str,
    pub host: &'static str,
    pub template: &'static str,
    pub icon_url: &'static str,
}

impl Bang {
    pub fn search_url(&self, query: &str) -> String {
        let q = query.trim();
        if q.is_empty() {
            format!("https://{}", self.host)
        } else {
            self.template.replace("{q}", &urlencoding::encode(q))
        }
    }
}

pub const BANGS: &[Bang] = &[
    Bang {
        tag: "!g",
        aliases: &["!google"],
        name: "Google",
        host: "google.com",
        template: "https://www.google.com/search?q={q}",
        icon_url: "https://www.google.com/favicon.ico",
    },
    Bang {
        tag: "!ddg",
        aliases: &["!d"],
        name: "DuckDuckGo",
        host: "duckduckgo.com",
        template: "https://duckduckgo.com/?q={q}",
        icon_url: "https://duckduckgo.com/favicon.ico",
    },
    Bang {
        tag: "!b",
        aliases: &["!bing"],
        name: "Bing",
        host: "bing.com",
        template: "https://www.bing.com/search?q={q}",
        icon_url: "https://www.bing.com/favicon.ico",
    },
    Bang {
        tag: "!brave",
        aliases: &["!br"],
        name: "Brave Search",
        host: "search.brave.com",
        template: "https://search.brave.com/search?q={q}",
        icon_url: "https://search.brave.com/favicon.ico",
    },
    Bang {
        tag: "!sp",
        aliases: &["!startpage"],
        name: "Startpage",
        host: "startpage.com",
        template: "https://www.startpage.com/do/search?q={q}",
        icon_url: "https://www.startpage.com/favicon.ico",
    },
    Bang {
        tag: "!yt",
        aliases: &["!youtube"],
        name: "YouTube",
        host: "youtube.com",
        template: "https://www.youtube.com/results?search_query={q}",
        icon_url: "https://www.youtube.com/favicon.ico",
    },
    Bang {
        tag: "!gh",
        aliases: &["!github"],
        name: "GitHub",
        host: "github.com",
        template: "https://github.com/search?q={q}",
        icon_url: "https://github.com/favicon.ico",
    },
    Bang {
        tag: "!w",
        aliases: &["!wiki", "!wikipedia"],
        name: "Wikipedia",
        host: "en.wikipedia.org",
        template: "https://en.wikipedia.org/w/index.php?search={q}",
        icon_url: "https://en.wikipedia.org/favicon.ico",
    },
    Bang {
        tag: "!mdn",
        aliases: &[],
        name: "MDN Web Docs",
        host: "developer.mozilla.org",
        template: "https://developer.mozilla.org/en-US/search?q={q}",
        icon_url: "https://developer.mozilla.org/favicon.ico",
    },
    Bang {
        tag: "!rs",
        aliases: &["!docs"],
        name: "docs.rs",
        host: "docs.rs",
        template: "https://docs.rs/releases/search?query={q}",
        icon_url: "https://docs.rs/favicon.ico",
    },
    Bang {
        tag: "!crates",
        aliases: &["!crate"],
        name: "crates.io",
        host: "crates.io",
        template: "https://crates.io/search?q={q}",
        icon_url: "https://crates.io/favicon.ico",
    },
    Bang {
        tag: "!r",
        aliases: &["!reddit"],
        name: "Reddit",
        host: "reddit.com",
        template: "https://www.reddit.com/search/?q={q}",
        icon_url: "https://www.reddit.com/favicon.ico",
    },
    Bang {
        tag: "!so",
        aliases: &["!stack"],
        name: "Stack Overflow",
        host: "stackoverflow.com",
        template: "https://stackoverflow.com/search?q={q}",
        icon_url: "https://stackoverflow.com/favicon.ico",
    },
    Bang {
        tag: "!npm",
        aliases: &[],
        name: "npm",
        host: "npmjs.com",
        template: "https://www.npmjs.com/search?q={q}",
        icon_url: "https://www.npmjs.com/favicon.ico",
    },
    Bang {
        tag: "!amz",
        aliases: &["!amazon"],
        name: "Amazon",
        host: "amazon.com",
        template: "https://www.amazon.com/s?k={q}",
        icon_url: "https://www.amazon.com/favicon.ico",
    },
];

pub fn find_bang_by_tag(token: &str) -> Option<&'static Bang> {
    let lower = token.to_ascii_lowercase();
    BANGS.iter().find(|b| {
        b.tag == lower || b.aliases.iter().any(|a| *a == lower)
    })
}

pub fn find_bang_by_host(host: &str) -> Option<&'static Bang> {
    let h = host.trim_start_matches("www.");
    BANGS.iter().find(|b| {
        b.host == h
            || b.host.strip_prefix("en.").is_some_and(|stripped| stripped == h)
            || h.ends_with(&format!(".{}", b.host))
    })
}

/// Built-in browser actions callable directly from the address bar (`> command`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAction {
    NewTab,
    NewIncognitoWindow,
    NewTorWindow,
    ReopenClosedTab,
    DuplicateTab,
    CloseTab,
    TogglePinTab,
    ToggleMuteTab,
    Reload,
    OpenSettings,
    OpenHistory,
    OpenDownloads,
    OpenBookmarks,
    OpenPrivacy,
    OpenDiagnostics,
    OpenCustomize,
    ToggleBookmarksBar,
    ToggleAdblock,
}

struct ActionSpec {
    action: QuickAction,
    title: &'static str,
    subtitle: &'static str,
    keywords: &'static str,
}

const QUICK_ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        action: QuickAction::NewTab,
        title: "New tab",
        subtitle: "Ctrl+T",
        keywords: "new tab open blank",
    },
    ActionSpec {
        action: QuickAction::NewIncognitoWindow,
        title: "New Incognito window",
        subtitle: "Ctrl+Shift+N",
        keywords: "incognito private window secret browse",
    },
    ActionSpec {
        action: QuickAction::NewTorWindow,
        title: "New Incognito window with Tor",
        subtitle: "Alt+Shift+N",
        keywords: "tor onion private incognito anonymous isp vpn",
    },
    ActionSpec {
        action: QuickAction::ReopenClosedTab,
        title: "Reopen closed tab",
        subtitle: "Ctrl+Shift+T",
        keywords: "reopen restore undo closed tab",
    },
    ActionSpec {
        action: QuickAction::DuplicateTab,
        title: "Duplicate current tab",
        subtitle: "Clone active tab",
        keywords: "duplicate clone copy tab",
    },
    ActionSpec {
        action: QuickAction::CloseTab,
        title: "Close current tab",
        subtitle: "Ctrl+W",
        keywords: "close tab exit",
    },
    ActionSpec {
        action: QuickAction::TogglePinTab,
        title: "Pin / unpin current tab",
        subtitle: "Toggle tab pin",
        keywords: "pin unpin tab",
    },
    ActionSpec {
        action: QuickAction::ToggleMuteTab,
        title: "Mute / unmute current tab",
        subtitle: "Toggle tab audio",
        keywords: "mute unmute audio sound tab",
    },
    ActionSpec {
        action: QuickAction::Reload,
        title: "Reload current page",
        subtitle: "Ctrl+R",
        keywords: "reload refresh page",
    },
    ActionSpec {
        action: QuickAction::OpenSettings,
        title: "Open Settings",
        subtitle: "terse://settings",
        keywords: "settings preferences options config",
    },
    ActionSpec {
        action: QuickAction::OpenHistory,
        title: "Open History",
        subtitle: "terse://history · Ctrl+H",
        keywords: "history visited pages",
    },
    ActionSpec {
        action: QuickAction::OpenDownloads,
        title: "Open Downloads",
        subtitle: "terse://downloads · Ctrl+J",
        keywords: "downloads files",
    },
    ActionSpec {
        action: QuickAction::OpenBookmarks,
        title: "Open Bookmarks",
        subtitle: "terse://bookmarks · Ctrl+Shift+O",
        keywords: "bookmarks favorites stars",
    },
    ActionSpec {
        action: QuickAction::OpenPrivacy,
        title: "Open Privacy & Adblock",
        subtitle: "terse://settings/privacy",
        keywords: "privacy adblock shield trackers security",
    },
    ActionSpec {
        action: QuickAction::OpenCustomize,
        title: "Customize Start Page & Theme",
        subtitle: "terse://settings/customize",
        keywords: "customize theme wallpaper appearance colors",
    },
    ActionSpec {
        action: QuickAction::OpenDiagnostics,
        title: "Open Diagnostics",
        subtitle: "terse://settings/diagnostics",
        keywords: "diagnostics telemetry perf logs debug",
    },
    ActionSpec {
        action: QuickAction::ToggleBookmarksBar,
        title: "Toggle Bookmarks Bar",
        subtitle: "Ctrl+Shift+B",
        keywords: "bookmarks bar show hide toggle",
    },
    ActionSpec {
        action: QuickAction::ToggleAdblock,
        title: "Toggle Adblock Shield",
        subtitle: "Enable or pause ad blocking",
        keywords: "adblock shield toggle pause disable enable",
    },
];

struct InternalPageSpec {
    url: &'static str,
    title: &'static str,
    keywords: &'static str,
}

const INTERNAL_PAGES: &[InternalPageSpec] = &[
    InternalPageSpec {
        url: SETTINGS_URL,
        title: "Settings",
        keywords: "terse://settings preferences options",
    },
    InternalPageSpec {
        url: HISTORY_URL,
        title: "History",
        keywords: "terse://history visited",
    },
    InternalPageSpec {
        url: INCOGNITO_URL,
        title: "Incognito details",
        keywords: "terse://incognito private privacy details",
    },
    InternalPageSpec {
        url: DOWNLOADS_URL,
        title: "Downloads",
        keywords: "terse://downloads files",
    },
    InternalPageSpec {
        url: BOOKMARKS_URL,
        title: "Bookmarks",
        keywords: "terse://bookmarks favorites",
    },
    InternalPageSpec {
        url: PRIVACY_URL,
        title: "Privacy and security",
        keywords: "terse://settings/privacy adblock shield",
    },
    InternalPageSpec {
        url: BLOCKED_URL,
        title: "Blocked requests",
        keywords: "terse://settings/blocked blocked log trackers ads",
    },
    InternalPageSpec {
        url: CUSTOMIZE_URL,
        title: "Customize",
        keywords: "terse://settings/customize themes wallpaper",
    },
    InternalPageSpec {
        url: DIAGNOSTICS_URL,
        title: "Diagnostics",
        keywords: "terse://settings/diagnostics logs",
    },
    InternalPageSpec {
        url: EDITOR_URL,
        title: "Theme Editor",
        keywords: "terse://editor startpage code",
    },
];

/// Active filter scope detected from the query prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    Bookmarks,
    History,
    Tabs,
    Actions,
    Bang(&'static Bang),
}

impl Scope {
    pub fn label(self) -> Option<String> {
        match self {
            Scope::All => None,
            Scope::Bookmarks => Some("Bookmarks".into()),
            Scope::History => Some("History".into()),
            Scope::Tabs => Some("Open tabs".into()),
            Scope::Actions => Some("Commands".into()),
            Scope::Bang(b) => Some(b.name.into()),
        }
    }
}

/// Visual and behavioral category of a dropdown row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuggestionKind {
    Navigate,
    Search,
    BangSearch { engine_name: &'static str },
    History,
    Bookmark,
    OpenTab { tab_id: u64 },
    Calculator { copy_value: String },
    Action(QuickAction),
    InternalPage,
}

/// One row in the autocomplete dropdown.
#[derive(Debug, Clone)]
pub struct Suggestion {
    pub kind: SuggestionKind,
    /// Primary text (title, query, equation result, or display URL).
    pub primary: String,
    /// Secondary text (URL, search engine label, or shortcut hint).
    pub secondary: String,
    /// UTF-8 byte ranges in `primary` that matched the query (rendered SemiBold).
    pub primary_highlights: Vec<(usize, usize)>,
    /// UTF-8 byte ranges in `secondary` that matched the query (rendered SemiBold).
    pub secondary_highlights: Vec<(usize, usize)>,
    /// Text placed in the address bar when stepping onto this row with arrow keys.
    pub fill_text: String,
    /// Target URL to load if this suggestion navigates.
    pub target_url: Option<String>,
    /// Optional favicon URL (loaded via `FaviconCache`).
    pub favicon_url: Option<String>,
    /// If set, `Shift+Delete` or clicking `×` permanently removes this URL from history/top sites.
    pub removable_url: Option<String>,
    /// If set, pressing `Tab` activates a site search bang (e.g. `github.com` -> `!gh `).
    pub tab_to_search: Option<&'static Bang>,
    /// Right-aligned pill badge (e.g. "Switch to tab", "Copy", "Tab to search").
    pub badge: Option<String>,
    /// Internal ranking score (higher is better).
    pub score: f64,
}

/// High-confidence inline completion shown selected inside the edit box (`EM_SETSEL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineCompletion {
    /// Complete display text placed in the edit box (e.g. `github.com`).
    pub full_text: String,
    /// Byte length of the prefix the user actually typed (selection starts here).
    pub typed_bytes: usize,
    /// Normalized URL that Enter will load if accepted.
    pub url: String,
}

/// Output of querying the autocomplete engine.
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub scope_badge: Option<String>,
    pub items: Vec<Suggestion>,
    pub inline: Option<InlineCompletion>,
}

/// Pre-aggregated, lowercase-normalized entry in the in-memory frecency index.
#[derive(Debug, Clone)]
struct IndexedEntry {
    url: String,
    canonical: String,
    display: String,
    display_lower: String,
    host: String,
    host_lower: String,
    title: String,
    title_lower: String,
    favicon_url: Option<String>,
    visits: u32,
    typed_count: u32,
    is_bookmark: bool,
    is_shortcut: bool,
    is_origin: bool,
    base_frecency: f64,
}

/// Cached, pre-normalized frecency index rebuilt only when underlying data changes.
#[derive(Default)]
pub struct AutocompleteIndex {
    entries: Vec<IndexedEntry>,
    dirty: bool,
}

impl AutocompleteIndex {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            dirty: true,
        }
    }

    /// Mark the index stale so the next query rebuilds it from fresh data.
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn ensure_built(
        &mut self,
        history: &History,
        bookmarks: &Bookmarks,
        session: &Session,
        shortcuts: &[SiteShortcut],
        now: u64,
    ) {
        if !self.dirty {
            return;
        }
        self.rebuild(history, bookmarks, session, shortcuts, now);
    }

    pub fn rebuild(
        &mut self,
        history: &History,
        bookmarks: &Bookmarks,
        session: &Session,
        shortcuts: &[SiteShortcut],
        now: u64,
    ) {
        self.dirty = false;

        struct Accum {
            url: String,
            title: String,
            favicon_url: Option<String>,
            visits: u32,
            recency_sum: f64,
            typed_count: u32,
            last_visit: u64,
            is_bookmark: bool,
            is_shortcut: bool,
        }

        let mut by_key: HashMap<String, Accum> = HashMap::with_capacity(512);
        let mut host_visits: HashMap<String, (u32, f64, u64, Option<String>)> =
            HashMap::with_capacity(128);

        let recency_weight = |ts: u64| -> f64 {
            let age = now.saturating_sub(ts);
            if age < 4 * 3600 {
                100.0
            } else if age < 24 * 3600 {
                70.0
            } else if age < 7 * 86_400 {
                50.0
            } else if age < 30 * 86_400 {
                30.0
            } else if age < 90 * 86_400 {
                15.0
            } else {
                8.0
            }
        };

        // 1. Aggregate browsing history.
        for e in &history.entries {
            let key = canonical_key(&e.url);
            let w = recency_weight(e.time);
            let entry = by_key.entry(key).or_insert_with(|| Accum {
                url: e.url.clone(),
                title: String::new(),
                favicon_url: None,
                visits: 0,
                recency_sum: 0.0,
                typed_count: 0,
                last_visit: 0,
                is_bookmark: false,
                is_shortcut: false,
            });
            entry.visits = entry.visits.saturating_add(1);
            // Cap recency accumulation per URL to last ~25 visits' worth so frequent reloads don't blow up.
            if entry.visits <= 25 {
                entry.recency_sum += w;
            } else {
                entry.recency_sum += w * 0.15;
            }
            if e.time >= entry.last_visit {
                entry.last_visit = e.time;
                entry.url = e.url.clone();
                if !e.title.is_empty() {
                    entry.title = e.title.clone();
                }
            } else if entry.title.is_empty() && !e.title.is_empty() {
                entry.title = e.title.clone();
            }

            if let Some(host) = host_of(&e.url) {
                let hv = host_visits.entry(host).or_insert((0, 0.0, 0, None));
                hv.0 = hv.0.saturating_add(1);
                if hv.0 <= 30 {
                    hv.1 += w * 0.6;
                }
                hv.2 = hv.2.max(e.time);
            }
        }

        // Apply direct-typed bonuses.
        for (url, &count) in &history.typed_counts {
            let key = canonical_key(url);
            if let Some(acc) = by_key.get_mut(&key) {
                acc.typed_count = acc.typed_count.saturating_add(count);
            }
        }

        // 2. Merge Session top sites (carries favicon_url + aggregate visit counts).
        for (host, site) in &session.sites {
            if session.hidden_sites.contains(host) {
                continue;
            }
            if let Some(hv) = host_visits.get_mut(host) {
                if hv.3.is_none() {
                    hv.3 = site.favicon_url.clone();
                }
            }
            let key = canonical_key(&site.url);
            let entry = by_key.entry(key).or_insert_with(|| Accum {
                url: site.url.clone(),
                title: site.title.clone(),
                favicon_url: site.favicon_url.clone(),
                visits: 0,
                recency_sum: 35.0,
                typed_count: 0,
                last_visit: now.saturating_sub(86_400),
                is_bookmark: false,
                is_shortcut: false,
            });
            entry.visits = entry.visits.max(site.visits);
            if entry.title.is_empty() && !site.title.is_empty() {
                entry.title = site.title.clone();
            }
            if entry.favicon_url.is_none() && site.favicon_url.is_some() {
                entry.favicon_url = site.favicon_url.clone();
            }
        }

        // 3. Merge Bookmarks.
        for bm in &bookmarks.items {
            let key = canonical_key(&bm.url);
            let entry = by_key.entry(key).or_insert_with(|| Accum {
                url: bm.url.clone(),
                title: bm.title.clone(),
                favicon_url: bm.favicon_url.clone(),
                visits: 0,
                recency_sum: 25.0,
                typed_count: 0,
                last_visit: bm.created_at,
                is_bookmark: true,
                is_shortcut: false,
            });
            entry.is_bookmark = true;
            if !bm.title.is_empty() {
                entry.title = bm.title.clone();
            }
            if entry.favicon_url.is_none() && bm.favicon_url.is_some() {
                entry.favicon_url = bm.favicon_url.clone();
            }
        }
        // 4. Merge Pinned New-Tab Shortcuts.
        for sc in shortcuts {
            let key = canonical_key(&sc.url);
            let entry = by_key.entry(key).or_insert_with(|| Accum {
                url: sc.url.clone(),
                title: sc.title.clone(),
                favicon_url: Some(sc.icon_url()),
                visits: 1,
                recency_sum: 40.0,
                typed_count: 1,
                last_visit: now,
                is_bookmark: false,
                is_shortcut: true,
            });
            entry.is_shortcut = true;
            if entry.title.is_empty() && !sc.title.is_empty() {
                entry.title = sc.title.clone();
            }
            if entry.favicon_url.is_none() {
                entry.favicon_url = Some(sc.icon_url());
            }
        }

        // 5. Synthesize clean origin entries for frequently visited hosts so typing "git"
        //    inline-completes "github.com" rather than a one-off deep path.
        for (host, (visits, rsum, last_ts, fav)) in host_visits {
            if session.hidden_sites.contains(&host) {
                continue;
            }
            let origin_url = format!("https://{host}/");
            let key = canonical_key(&origin_url);
            let entry = by_key.entry(key).or_insert_with(|| Accum {
                url: origin_url,
                title: String::new(),
                favicon_url: fav.clone(),
                visits,
                recency_sum: rsum,
                typed_count: 0,
                last_visit: last_ts,
                is_bookmark: false,
                is_shortcut: false,
            });
            entry.visits = entry.visits.max(visits);
            entry.recency_sum = entry.recency_sum.max(rsum);
            entry.last_visit = entry.last_visit.max(last_ts);
            if entry.favicon_url.is_none() {
                entry.favicon_url = fav;
            }
        }

        // Build final flat index sorted descending by base frecency for fast prefix scanning.
        let mut entries: Vec<IndexedEntry> = Vec::with_capacity(by_key.len());
        for (canonical, acc) in by_key {
            let display = display_url(&acc.url);
            if display.is_empty() {
                continue;
            }
            let host = host_of(&acc.url).unwrap_or_default();
            let is_origin = is_origin_url(&acc.url);
            let freq_factor = 1.0 + (1.0 + acc.visits as f64).ln();
            let mut base = acc.recency_sum * freq_factor;
            base += acc.typed_count as f64 * 120.0;
            if acc.is_bookmark {
                base += 140.0;
            }
            if acc.is_shortcut {
                base += 180.0;
            }
            if is_origin {
                base += 45.0;
            }

            let favicon_url = acc.favicon_url.or_else(|| {
                if acc.url.starts_with("http://") || acc.url.starts_with("https://") {
                    Some(format!("{}/favicon.ico", origin_of(&acc.url)))
                } else {
                    None
                }
            });

            let title = if acc.title.is_empty() {
                display.clone()
            } else {
                acc.title
            };

            entries.push(IndexedEntry {
                url: acc.url,
                canonical,
                display_lower: display.to_ascii_lowercase(),
                display,
                host_lower: host.to_ascii_lowercase(),
                host,
                title_lower: title.to_ascii_lowercase(),
                title,
                favicon_url,
                visits: acc.visits,
                typed_count: acc.typed_count,
                is_bookmark: acc.is_bookmark,
                is_shortcut: acc.is_shortcut,
                is_origin,
                base_frecency: base,
            });
        }

        entries.sort_by(|a, b| {
            b.base_frecency
                .partial_cmp(&a.base_frecency)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.entries = entries;
    }

    /// Run a complete, local-first autocomplete query (< 0.2ms typical).
    #[allow(clippy::too_many_arguments)]
    pub fn query(
        &self,
        raw_input: &str,
        engine: SearchEngine,
        cfg: &AutocompleteSettings,
        tabs: &[Tab],
        active_tab: u64,
        remote_suggestions: &[String],
        allow_inline: bool,
    ) -> QueryResult {
        let trimmed = raw_input.trim();
        let (scope, q) = parse_scope(trimmed, cfg.quick_tools);

        // Zero-prefix mode: empty query shows top frecency sites / shortcuts (no spam/trending).
        if trimmed.is_empty() {
            return self.zero_prefix(cfg, tabs, active_tab);
        }

        let mut out = QueryResult {
            scope_badge: scope.label(),
            items: Vec::with_capacity(MAX_RESULTS),
            inline: None,
        };

        // 1. Dedicated scope modes (* bookmarks, ^ history, % tabs, > actions, !bang).
        match scope {
            Scope::Actions => {
                out.items = self.match_actions(q, MAX_RESULTS);
                return out;
            }
            Scope::Bang(bang) => {
                let target = bang.search_url(q);
                let primary = if q.is_empty() {
                    format!("Search {}", bang.name)
                } else {
                    q.to_string()
                };
                out.items.push(Suggestion {
                    kind: SuggestionKind::BangSearch {
                        engine_name: bang.name,
                    },
                    primary,
                    secondary: format!("Search {}", bang.name),
                    primary_highlights: Vec::new(),
                    secondary_highlights: Vec::new(),
                    fill_text: raw_input.to_string(),
                    target_url: Some(target),
                    favicon_url: Some(bang.icon_url.to_string()),
                    removable_url: None,
                    tab_to_search: None,
                    badge: Some(bang.tag.to_string()),
                    score: 10_000.0,
                });
                return out;
            }
            Scope::Tabs => {
                out.items = self.match_open_tabs(q, tabs, active_tab, MAX_RESULTS);
                return out;
            }
            Scope::Bookmarks => {
                out.items = self.match_index_filtered(q, tabs, active_tab, true, false, MAX_RESULTS);
                return out;
            }
            Scope::History => {
                out.items = self.match_index_filtered(q, tabs, active_tab, false, true, MAX_RESULTS);
                return out;
            }
            Scope::All => {}
        }

        // 2. Unified ("All") mode.
        let q_lower = q.to_ascii_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        let single_token = tokens.len() == 1 && !raw_input.ends_with(char::is_whitespace);

        // Compute non-hijacking inline autofill candidate first (only when enabled & typing forward).
        if cfg.inline_autofill && allow_inline && single_token && !q.is_empty() {
            out.inline = self.compute_inline(q, &q_lower, cfg);
        }

        // Build row 0: primary Enter action (inline URL, direct URL, or search query).
        let mut seen_urls: HashSet<String> = HashSet::with_capacity(16);
        let mut seen_queries: HashSet<String> = HashSet::with_capacity(12);

        if let Some(ref inl) = out.inline {
            let key = canonical_key(&inl.url);
            let meta = self.entries.iter().find(|e| e.canonical == key);
            let host = host_of(&inl.url).unwrap_or_default();
            let tab_bang = if cfg.quick_tools {
                find_bang_by_host(&host)
            } else {
                None
            };
            let title = meta
                .map(|m| m.title.clone())
                .filter(|t| !t.eq_ignore_ascii_case(&inl.full_text))
                .unwrap_or_default();
            let secondary = if title.is_empty() {
                "Visit site".to_string()
            } else {
                title
            };
            let primary_hl = vec![(0, inl.typed_bytes.min(inl.full_text.len()))];
            seen_urls.insert(key);
            out.items.push(Suggestion {
                kind: if meta.is_some_and(|m| m.is_bookmark) {
                    SuggestionKind::Bookmark
                } else {
                    SuggestionKind::Navigate
                },
                primary: inl.full_text.clone(),
                secondary,
                primary_highlights: primary_hl,
                secondary_highlights: Vec::new(),
                fill_text: inl.full_text.clone(),
                target_url: Some(inl.url.clone()),
                favicon_url: meta.and_then(|m| m.favicon_url.clone()),
                removable_url: meta
                    .filter(|m| !m.is_bookmark && !m.is_shortcut)
                    .map(|m| m.url.clone()),
                tab_to_search: tab_bang,
                badge: tab_bang.map(|_| "Tab to search".to_string()),
                score: 10_000.0,
            });
        } else if looks_like_url(q) || q_lower.starts_with("terse://") || q_lower.starts_with("about:") {
            let resolved = resolve_input(q, engine).unwrap_or_else(|| normalize_url(q));
            let key = canonical_key(&resolved);
            let host = host_of(&resolved).unwrap_or_default();
            let tab_bang = if cfg.quick_tools {
                find_bang_by_host(&host)
            } else {
                None
            };
            let fav = if resolved.starts_with("http://") || resolved.starts_with("https://") {
                Some(format!("{}/favicon.ico", origin_of(&resolved)))
            } else {
                None
            };
            seen_urls.insert(key);
            out.items.push(Suggestion {
                kind: if resolved.starts_with("terse://") {
                    SuggestionKind::InternalPage
                } else {
                    SuggestionKind::Navigate
                },
                primary: q.to_string(),
                secondary: "Go to address".to_string(),
                primary_highlights: Vec::new(),
                secondary_highlights: Vec::new(),
                fill_text: q.to_string(),
                target_url: Some(resolved),
                favicon_url: fav,
                removable_url: None,
                tab_to_search: tab_bang,
                badge: tab_bang.map(|_| "Tab to search".to_string()),
                score: 10_000.0,
            });
        } else {
            seen_queries.insert(q_lower.clone());
            out.items.push(Suggestion {
                kind: SuggestionKind::Search,
                primary: q.to_string(),
                secondary: format!("Search with {}", engine.name()),
                primary_highlights: Vec::new(),
                secondary_highlights: Vec::new(),
                fill_text: q.to_string(),
                target_url: Some(engine.search_url(q)),
                favicon_url: None,
                removable_url: None,
                tab_to_search: None,
                badge: None,
                score: 10_000.0,
            });
        }

        // 3. Instant Calculator / Unit Converter (pinned right beneath row 0!).
        if cfg.quick_tools {
            if let Some((display_ans, copy_val, expr_label)) = eval_quick_calc(q) {
                out.items.push(Suggestion {
                    kind: SuggestionKind::Calculator {
                        copy_value: copy_val,
                    },
                    primary: format!("= {display_ans}"),
                    secondary: expr_label,
                    primary_highlights: Vec::new(),
                    secondary_highlights: Vec::new(),
                    fill_text: display_ans,
                    target_url: None,
                    favicon_url: None,
                    removable_url: None,
                    tab_to_search: None,
                    badge: Some("Copy".into()),
                    score: 9_500.0,
                });
            }
        }

        // 4. Collect scored local candidates (open tabs, bookmarks, history, internal pages).
        let mut candidates: Vec<Suggestion> = Vec::with_capacity(24);

        // Open tabs (deduplicated against `seen_urls`, unless it's another tab we can switch to).
        let mut open_tab_by_key: HashMap<String, &Tab> = HashMap::new();
        if cfg.open_tabs {
            for t in tabs {
                if t.id == active_tab || t.url.is_empty() || t.page() == Page::NewTab {
                    continue;
                }
                open_tab_by_key.entry(canonical_key(&t.url)).or_insert(t);
            }
            for (key, t) in &open_tab_by_key {
                let disp = display_url(&t.url);
                let disp_l = disp.to_ascii_lowercase();
                let title_l = t.title.to_ascii_lowercase();
                if let Some((mscore, thl, uhl)) = match_tokens(&tokens, &title_l, &disp_l, false) {
                    if !seen_urls.contains(key) {
                        candidates.push(Suggestion {
                            kind: SuggestionKind::OpenTab { tab_id: t.id },
                            primary: if t.title.is_empty() {
                                disp.clone()
                            } else {
                                t.title.clone()
                            },
                            secondary: disp,
                            primary_highlights: thl,
                            secondary_highlights: uhl,
                            fill_text: t.url.clone(),
                            target_url: Some(t.url.clone()),
                            favicon_url: t.favicon_url.clone(),
                            removable_url: None,
                            tab_to_search: None,
                            badge: Some("Switch to tab".into()),
                            score: mscore + 520.0,
                        });
                    }
                }
            }
        }

        // Indexed history + bookmarks + top sites.
        if cfg.history || cfg.bookmarks {
            for entry in &self.entries {
                if seen_urls.contains(&entry.canonical) {
                    continue;
                }
                let allowed = (entry.is_bookmark && cfg.bookmarks)
                    || ((!entry.is_bookmark || cfg.history) && cfg.history)
                    || entry.is_shortcut;
                if !allowed {
                    continue;
                }
                if !cfg.history && !entry.is_bookmark && !entry.is_shortcut {
                    continue;
                }
                if !cfg.bookmarks && entry.is_bookmark && entry.visits == 0 {
                    continue;
                }
                let Some((mscore, thl, uhl)) =
                    match_tokens(&tokens, &entry.title_lower, &entry.display_lower, entry.is_origin)
                else {
                    continue;
                };

                // If this URL is already open in another tab, upgrade it to Switch-to-tab!
                if let Some(open_tab) = open_tab_by_key.get(&entry.canonical) {
                    // Already added above; skip duplicate.
                    let _ = open_tab;
                    continue;
                }

                // Scale base_frecency smoothly so match quality & frecency work in harmony.
                let frec_bonus = (1.0 + entry.base_frecency).ln() * 65.0;
                let kind = if entry.is_bookmark && cfg.bookmarks {
                    SuggestionKind::Bookmark
                } else {
                    SuggestionKind::History
                };
                let tab_bang = if cfg.quick_tools && entry.is_origin {
                    find_bang_by_host(&entry.host)
                } else {
                    None
                };
                let badge = if tab_bang.is_some() {
                    Some("Tab to search".into())
                } else if kind == SuggestionKind::Bookmark {
                    Some("Bookmark".into())
                } else {
                    None
                };

                candidates.push(Suggestion {
                    kind,
                    primary: entry.title.clone(),
                    secondary: entry.display.clone(),
                    primary_highlights: thl,
                    secondary_highlights: uhl,
                    fill_text: entry.display.clone(),
                    target_url: Some(entry.url.clone()),
                    favicon_url: entry.favicon_url.clone(),
                    removable_url: (!entry.is_bookmark && !entry.is_shortcut)
                        .then(|| entry.url.clone()),
                    tab_to_search: tab_bang,
                    badge,
                    score: mscore + frec_bonus,
                });
            }
        }

        // Internal `terse://` pages when query starts with `terse` or matches strongly.
        if q_lower.starts_with("terse") || q_lower.starts_with("about:") {
            for p in INTERNAL_PAGES {
                let key = canonical_key(p.url);
                if seen_urls.contains(&key) {
                    continue;
                }
                if let Some((mscore, thl, uhl)) =
                    match_tokens(&tokens, &p.title.to_ascii_lowercase(), p.keywords, false)
                {
                    candidates.push(Suggestion {
                        kind: SuggestionKind::InternalPage,
                        primary: p.title.to_string(),
                        secondary: p.url.to_string(),
                        primary_highlights: thl,
                        secondary_highlights: uhl,
                        fill_text: p.url.to_string(),
                        target_url: Some(p.url.to_string()),
                        favicon_url: None,
                        removable_url: None,
                        tab_to_search: None,
                        badge: Some("Terse".into()),
                        score: mscore + 200.0,
                    });
                }
            }
        }

        // Bang hint when user types `!` prefix (e.g. `!` or `!y` before space).
        if cfg.quick_tools && single_token && q_lower.starts_with('!') {
            for b in BANGS {
                if b.tag.starts_with(&q_lower)
                    || b.aliases.iter().any(|a| a.starts_with(&q_lower))
                    || b.name.to_ascii_lowercase().starts_with(q_lower.trim_start_matches('!'))
                {
                    candidates.push(Suggestion {
                        kind: SuggestionKind::BangSearch {
                            engine_name: b.name,
                        },
                        primary: format!("{}  —  Search {}", b.tag, b.name),
                        secondary: format!("Type `{} <query>`", b.tag),
                        primary_highlights: vec![(0, q_lower.len().min(b.tag.len()))],
                        secondary_highlights: Vec::new(),
                        fill_text: format!("{} ", b.tag),
                        target_url: Some(format!("https://{}", b.host)),
                        favicon_url: Some(b.icon_url.to_string()),
                        removable_url: None,
                        tab_to_search: Some(b),
                        badge: Some("Bang".into()),
                        score: 900.0,
                    });
                }
            }
        }

        // Sort local candidates by descending score and deduplicate by canonical URL.
        candidates.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let max_local = if cfg.search_suggestions && !remote_suggestions.is_empty() {
            // Reserve up to 3 slots for remote search suggestions while keeping top local hits!
            MAX_RESULTS.saturating_sub(3).max(4)
        } else {
            MAX_RESULTS
        };

        for c in candidates {
            if out.items.len() >= max_local {
                break;
            }
            if let Some(ref u) = c.target_url {
                let k = canonical_key(u);
                if !seen_urls.insert(k) {
                    continue;
                }
            }
            out.items.push(c);
        }

        // 5. Append live remote search suggestions into remaining slots.
        if cfg.search_suggestions {
            for s in remote_suggestions {
                if out.items.len() >= MAX_RESULTS {
                    break;
                }
                let st = s.trim();
                if st.is_empty() {
                    continue;
                }
                let sl = st.to_ascii_lowercase();
                if !seen_queries.insert(sl.clone()) {
                    continue;
                }
                // Highlight the completion suffix (Chrome/Firefox style: highlight what's *new* or matched).
                // Highlighting matched tokens keeps visual consistency across all rows.
                let hl = find_token_highlights(&sl, &tokens);
                out.items.push(Suggestion {
                    kind: SuggestionKind::Search,
                    primary: st.to_string(),
                    secondary: format!("Search with {}", engine.name()),
                    primary_highlights: hl,
                    secondary_highlights: Vec::new(),
                    fill_text: st.to_string(),
                    target_url: Some(engine.search_url(st)),
                    favicon_url: None,
                    removable_url: None,
                    tab_to_search: None,
                    badge: None,
                    score: 100.0,
                });
            }
        }

        out
    }

    fn zero_prefix(&self, cfg: &AutocompleteSettings, tabs: &[Tab], active_tab: u64) -> QueryResult {
        let mut out = QueryResult::default();
        if !cfg.history && !cfg.bookmarks && !cfg.open_tabs {
            return out;
        }
        let mut seen = HashSet::new();
        for entry in &self.entries {
            if out.items.len() >= 6 {
                break;
            }
            if !entry.is_origin && !entry.is_bookmark && !entry.is_shortcut {
                continue;
            }
            if !cfg.bookmarks && entry.is_bookmark && entry.visits == 0 {
                continue;
            }
            if !cfg.history && !entry.is_bookmark && !entry.is_shortcut {
                continue;
            }
            if !seen.insert(entry.canonical.clone()) {
                continue;
            }
            // Check if already open in another tab.
            let open_id = if cfg.open_tabs {
                tabs.iter()
                    .find(|t| t.id != active_tab && canonical_key(&t.url) == entry.canonical)
                    .map(|t| t.id)
            } else {
                None
            };
            let (kind, badge) = if let Some(id) = open_id {
                (SuggestionKind::OpenTab { tab_id: id }, Some("Switch to tab".into()))
            } else if entry.is_bookmark && cfg.bookmarks {
                (SuggestionKind::Bookmark, Some("Bookmark".into()))
            } else {
                (SuggestionKind::History, None)
            };
            out.items.push(Suggestion {
                kind,
                primary: entry.title.clone(),
                secondary: entry.display.clone(),
                primary_highlights: Vec::new(),
                secondary_highlights: Vec::new(),
                fill_text: entry.display.clone(),
                target_url: Some(entry.url.clone()),
                favicon_url: entry.favicon_url.clone(),
                removable_url: (!entry.is_bookmark && !entry.is_shortcut)
                    .then(|| entry.url.clone()),
                tab_to_search: if cfg.quick_tools && entry.is_origin {
                    find_bang_by_host(&entry.host)
                } else {
                    None
                },
                badge,
                score: entry.base_frecency,
            });
        }
        out
    }

    /// Strict, non-hijacking inline autofill:
    /// - Only matches clean host/origin prefixes (e.g. `git` -> `github.com`), OR
    ///   path prefixes once the user explicitly typed a `/` (e.g. `github.com/r` -> `github.com/rust-lang/rust`).
    /// - Never triggers on short 1-char queries unless the site was directly typed or pinned as a shortcut.
    /// - Preserves the exact typed prefix casing so the edit box text never jumps under the user's fingers.
    fn compute_inline(
        &self,
        raw_q: &str,
        q_lower: &str,
        cfg: &AutocompleteSettings,
    ) -> Option<InlineCompletion> {
        if q_lower.starts_with("http://")
            || q_lower.starts_with("https://")
            || q_lower.starts_with("terse://")
            || q_lower.starts_with('!')
        {
            return None;
        }
        let has_slash = q_lower.contains('/');
        let mut best: Option<(&IndexedEntry, f64)> = None;

        for e in &self.entries {
            if !cfg.history && !e.is_bookmark && !e.is_shortcut {
                continue;
            }
            if !cfg.bookmarks && e.is_bookmark && e.visits == 0 {
                continue;
            }
            // Don't inline-complete a single character unless it's a strong habit (typed, shortcut, or high visits).
            if q_lower.len() == 1 && e.typed_count == 0 && !e.is_shortcut && e.visits < 4 {
                continue;
            }

            let candidate_str = if has_slash {
                &e.display_lower
            } else if e.is_origin {
                &e.host_lower
            } else {
                continue;
            };

            if candidate_str.starts_with(q_lower) && candidate_str.len() > q_lower.len() {
                // Skip ugly query-string URLs for inline autofill.
                if has_slash && (e.display.contains('?') || e.display.contains('#')) {
                    continue;
                }
                let score = e.base_frecency
                    + if e.is_origin { 200.0 } else { 0.0 }
                    + (q_lower.len() as f64 / candidate_str.len() as f64) * 100.0;
                if best.is_none_or(|(_, bs)| score > bs) {
                    best = Some((e, score));
                }
            }
        }

        let (entry, _) = best?;
        let target_display = if has_slash {
            &entry.display
        } else {
            &entry.host
        };
        let suffix = target_display.get(raw_q.len()..)?;
        let full_text = format!("{raw_q}{suffix}");
        let url = if has_slash {
            entry.url.clone()
        } else {
            format!("https://{}/", entry.host)
        };
        Some(InlineCompletion {
            full_text,
            typed_bytes: raw_q.len(),
            url,
        })
    }

    fn match_actions(&self, q: &str, limit: usize) -> Vec<Suggestion> {
        let q_lower = q.to_ascii_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        let mut out = Vec::new();
        for a in QUICK_ACTIONS {
            let title_l = a.title.to_ascii_lowercase();
            let score = if tokens.is_empty() {
                100.0
            } else if let Some((s, _, _)) = match_tokens(&tokens, &title_l, a.keywords, false) {
                s
            } else {
                continue;
            };
            let hl = if tokens.is_empty() {
                Vec::new()
            } else {
                find_token_highlights(&title_l, &tokens)
            };
            out.push(Suggestion {
                kind: SuggestionKind::Action(a.action),
                primary: a.title.to_string(),
                secondary: a.subtitle.to_string(),
                primary_highlights: hl,
                secondary_highlights: Vec::new(),
                fill_text: format!("> {}", a.title),
                target_url: None,
                favicon_url: None,
                removable_url: None,
                tab_to_search: None,
                badge: Some("Action".into()),
                score,
            });
        }
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.truncate(limit);
        out
    }

    fn match_open_tabs(&self, q: &str, tabs: &[Tab], active_tab: u64, limit: usize) -> Vec<Suggestion> {
        let q_lower = q.to_ascii_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        let mut out = Vec::new();
        for t in tabs {
            if t.url.is_empty() || t.page() == Page::NewTab {
                continue;
            }
            let disp = display_url(&t.url);
            let disp_l = disp.to_ascii_lowercase();
            let title_l = t.title.to_ascii_lowercase();
            let (score, thl, uhl) = if tokens.is_empty() {
                (if t.id == active_tab { 50.0 } else { 100.0 }, Vec::new(), Vec::new())
            } else if let Some(m) = match_tokens(&tokens, &title_l, &disp_l, false) {
                m
            } else {
                continue;
            };
            out.push(Suggestion {
                kind: SuggestionKind::OpenTab { tab_id: t.id },
                primary: if t.title.is_empty() {
                    disp.clone()
                } else {
                    t.title.clone()
                },
                secondary: disp,
                primary_highlights: thl,
                secondary_highlights: uhl,
                fill_text: t.url.clone(),
                target_url: Some(t.url.clone()),
                favicon_url: t.favicon_url.clone(),
                removable_url: None,
                tab_to_search: None,
                badge: Some(if t.id == active_tab {
                    "Current tab".into()
                } else {
                    "Switch to tab".into()
                }),
                score,
            });
        }
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.truncate(limit);
        out
    }

    fn match_index_filtered(
        &self,
        q: &str,
        tabs: &[Tab],
        active_tab: u64,
        only_bookmarks: bool,
        only_history: bool,
        limit: usize,
    ) -> Vec<Suggestion> {
        let q_lower = q.to_ascii_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        let mut out = Vec::new();
        for e in &self.entries {
            if only_bookmarks && !e.is_bookmark {
                continue;
            }
            if only_history && e.visits == 0 {
                continue;
            }
            let (mscore, thl, uhl) = if tokens.is_empty() {
                (100.0, Vec::new(), Vec::new())
            } else if let Some(m) = match_tokens(&tokens, &e.title_lower, &e.display_lower, e.is_origin) {
                m
            } else {
                continue;
            };
            let frec_bonus = (1.0 + e.base_frecency).ln() * 60.0;
            let open_id = tabs
                .iter()
                .find(|t| t.id != active_tab && canonical_key(&t.url) == e.canonical)
                .map(|t| t.id);
            let (kind, badge) = if let Some(id) = open_id {
                (SuggestionKind::OpenTab { tab_id: id }, Some("Switch to tab".into()))
            } else if e.is_bookmark {
                (SuggestionKind::Bookmark, Some("Bookmark".into()))
            } else {
                (SuggestionKind::History, None)
            };
            out.push(Suggestion {
                kind,
                primary: e.title.clone(),
                secondary: e.display.clone(),
                primary_highlights: thl,
                secondary_highlights: uhl,
                fill_text: e.display.clone(),
                target_url: Some(e.url.clone()),
                favicon_url: e.favicon_url.clone(),
                removable_url: (!e.is_bookmark && !e.is_shortcut).then(|| e.url.clone()),
                tab_to_search: None,
                badge,
                score: mscore + frec_bonus,
            });
        }
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.truncate(limit);
        out
    }
}

/// Detect Firefox-style scope tokens (`*`, `^`, `%`, `>`), Chrome-style `@` scopes, and `!bangs`.
pub fn parse_scope(trimmed: &str, quick_tools: bool) -> (Scope, &str) {
    if let Some(rest) = trimmed.strip_prefix("* ").or_else(|| (trimmed == "*").then_some("")) {
        return (Scope::Bookmarks, rest.trim());
    }
    if let Some(rest) = trimmed.strip_prefix("^ ").or_else(|| (trimmed == "^").then_some("")) {
        return (Scope::History, rest.trim());
    }
    if let Some(rest) = trimmed.strip_prefix("% ").or_else(|| (trimmed == "%").then_some("")) {
        return (Scope::Tabs, rest.trim());
    }
    if quick_tools {
        if let Some(rest) = trimmed.strip_prefix("> ").or_else(|| (trimmed == ">").then_some("")) {
            return (Scope::Actions, rest.trim());
        }
    }
    if trimmed.starts_with('@') {
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let head = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();
        let hl = head.to_ascii_lowercase();
        if hl == "@bookmarks" || hl == "@bm" {
            return (Scope::Bookmarks, rest);
        }
        if hl == "@history" || hl == "@hist" {
            return (Scope::History, rest);
        }
        if hl == "@tabs" || hl == "@tab" {
            return (Scope::Tabs, rest);
        }
        if quick_tools && (hl == "@actions" || hl == "@cmd" || hl == "@commands") {
            return (Scope::Actions, rest);
        }
    }
    if quick_tools && trimmed.starts_with('!') {
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let head = parts.next().unwrap_or("");
        if let Some(rest) = parts.next() {
            if let Some(bang) = find_bang_by_tag(head) {
                return (Scope::Bang(bang), rest.trim());
            }
        }
    }
    (Scope::All, trimmed)
}

/// Privacy gate: returns `true` ONLY when `raw_input` is safe and useful to send to the
/// user's configured search engine for live search suggestions.
pub fn should_fetch_remote(raw_input: &str, cfg: &AutocompleteSettings) -> bool {
    if !cfg.search_suggestions {
        return false;
    }
    let q = raw_input.trim();
    if q.len() < 2 || q.len() > 120 {
        return false;
    }
    let (scope, _) = parse_scope(q, cfg.quick_tools);
    if scope != Scope::All {
        return false;
    }
    let lower = q.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("terse://")
        || lower.starts_with("about:")
        || lower.starts_with("file://")
        || lower.starts_with("localhost")
        || lower.starts_with('!')
        || lower.starts_with('@')
        || lower.contains("://")
    {
        return false;
    }
    if looks_like_url(q) {
        return false;
    }
    if cfg.quick_tools && eval_quick_calc(q).is_some() {
        return false;
    }
    true
}

/// Canonical deduplication key for URLs (lowercase scheme/host, drops `www.` and lone trailing `/`).
pub fn canonical_key(url: &str) -> String {
    let d = display_url(url);
    if d.is_empty() {
        url.to_ascii_lowercase()
    } else {
        d.to_ascii_lowercase()
    }
}

fn is_origin_url(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    (u.path().is_empty() || u.path() == "/") && u.query().is_none() && u.fragment().is_none()
}

/// Multi-token matcher: every token in `tokens` must match either `title_l` or `url_l`.
/// Returns `(score, title_highlights, url_highlights)`.
fn match_tokens(
    tokens: &[&str],
    title_l: &str,
    url_l: &str,
    is_origin: bool,
) -> Option<(f64, Vec<(usize, usize)>, Vec<(usize, usize)>)> {
    if tokens.is_empty() {
        return None;
    }
    let mut total_score = 0.0;
    let mut thl: Vec<(usize, usize)> = Vec::new();
    let mut uhl: Vec<(usize, usize)> = Vec::new();

    for &tok in tokens {
        let u_match = best_substring_match(url_l, tok);
        let t_match = best_substring_match(title_l, tok);

        if u_match.is_none() && t_match.is_none() {
            // Single-token short fuzzy subsequence fallback (e.g. `ghub` -> `github.com`).
            if tokens.len() == 1 && tok.len() >= 3 && tok.len() <= 16 {
                if let Some((fscore, franges)) = fuzzy_subsequence(url_l, tok) {
                    total_score += fscore;
                    uhl.extend(franges);
                    continue;
                }
                if let Some((fscore, franges)) = fuzzy_subsequence(title_l, tok) {
                    total_score += fscore * 0.9;
                    thl.extend(franges);
                    continue;
                }
            }
            return None;
        }

        let mut tok_best = 0.0f64;
        if let Some((pos, quality)) = u_match {
            let mut s = quality;
            if pos == 0 {
                s += if is_origin { 180.0 } else { 90.0 };
                if url_l == tok {
                    s += 350.0;
                }
            }
            tok_best = tok_best.max(s);
            uhl.push((pos, pos + tok.len()));
        }
        if let Some((pos, quality)) = t_match {
            let s = quality * 0.92;
            tok_best = tok_best.max(s);
            thl.push((pos, pos + tok.len()));
        }
        total_score += tok_best;
    }

    merge_ranges(&mut thl);
    merge_ranges(&mut uhl);
    Some((total_score, thl, uhl))
}

/// Find the highest-quality occurrence of `needle` inside `haystack` (both ASCII-lowercased).
fn best_substring_match(haystack: &str, needle: &str) -> Option<(usize, f64)> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let mut best: Option<(usize, f64)> = None;
    let mut start = 0;
    let bytes = haystack.as_bytes();
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let score = if pos == 0 {
            520.0
        } else if is_boundary(bytes[pos - 1]) {
            340.0
        } else {
            160.0
        };
        if best.is_none_or(|(_, bs)| score > bs) {
            best = Some((pos, score));
            if pos == 0 {
                break;
            }
        }
        let step = haystack[pos..].chars().next().map_or(1, char::len_utf8);
        start = pos + step;
    }
    best
}

fn is_boundary(b: u8) -> bool {
    matches!(b, b' ' | b'/' | b'.' | b'-' | b'_' | b'?' | b'&' | b'=' | b':')
}

/// Ordered character subsequence match with tight gap penalty (only used as fallback).
fn fuzzy_subsequence(haystack: &str, needle: &str) -> Option<(f64, Vec<(usize, usize)>)> {
    if !haystack.is_ascii() || !needle.is_ascii() {
        return None;
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let mut hi = 0;
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut gaps = 0usize;
    let mut first_pos = None;
    let mut prev_pos = 0usize;

    for &nc in nb {
        let mut found = None;
        while hi < hb.len() {
            if hb[hi] == nc {
                found = Some(hi);
                hi += 1;
                break;
            }
            hi += 1;
        }
        let pos = found?;
        if let Some(_) = first_pos {
            gaps += pos.saturating_sub(prev_pos + 1);
        } else {
            first_pos = Some(pos);
        }
        prev_pos = pos;
        ranges.push((pos, pos + 1));
    }

    // Reject overly scattered accidental matches (e.g. matching 4 letters across a 90-char URL).
    if gaps > needle.len() * 3 {
        return None;
    }
    let first = first_pos.unwrap_or(0);
    let score = (110.0 - gaps as f64 * 6.0 - (first as f64).min(20.0) * 1.5).max(25.0);
    merge_ranges(&mut ranges);
    Some((score, ranges))
}

fn find_token_highlights(text_lower: &str, tokens: &[&str]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for &tok in tokens {
        if let Some((pos, _)) = best_substring_match(text_lower, tok) {
            ranges.push((pos, pos + tok.len()));
        }
    }
    merge_ranges(&mut ranges);
    ranges
}

fn merge_ranges(ranges: &mut Vec<(usize, usize)>) {
    if ranges.len() <= 1 {
        return;
    }
    ranges.sort_by_key(|r| r.0);
    let mut write = 0;
    for i in 1..ranges.len() {
        if ranges[i].0 <= ranges[write].1 {
            ranges[write].1 = ranges[write].1.max(ranges[i].1);
        } else {
            write += 1;
            ranges[write] = ranges[i];
        }
    }
    ranges.truncate(write + 1);
}

// =========================================================================
// Instant local calculator & unit converter (zero network, zero panics)
// =========================================================================

/// Evaluates math expressions (`45 * 12 + 8`, `sqrt(144)`, `15% of 240`, `0xff`) and
/// everyday unit/base conversions (`100 km to mi`, `72 f to c`, `255 to hex`, `24 px to rem`).
/// Returns `(display_result, copy_value, subtitle)`.
pub fn eval_quick_calc(input: &str) -> Option<(String, String, String)> {
    let s = input.trim();
    if s.is_empty() || s.len() > 100 {
        return None;
    }
    if let Some(conv) = eval_conversion(s) {
        return Some(conv);
    }
    eval_math(s)
}

fn eval_conversion(s: &str) -> Option<(String, String, String)> {
    let lower = s.to_ascii_lowercase();
    let (lhs, rhs) = lower
        .split_once(" to ")
        .or_else(|| lower.split_once(" in "))?;
    let lhs = lhs.trim();
    let target = rhs.trim();
    if lhs.is_empty() || target.is_empty() || target.contains(char::is_whitespace) {
        return None;
    }

    // Integer base conversions: `255 to hex`, `0xff to dec`, `0b1010 to dec`, `42 to bin`.
    if matches!(target, "hex" | "bin" | "oct" | "dec") {
        let val = parse_int_literal(lhs)?;
        let (disp, copy) = match target {
            "hex" => {
                let h = if val < 0 {
                    format!("-0x{:X}", val.unsigned_abs())
                } else {
                    format!("0x{:X}", val)
                };
                (h.clone(), h)
            }
            "bin" => {
                let b = if val < 0 {
                    format!("-0b{:b}", val.unsigned_abs())
                } else {
                    format!("0b{:b}", val)
                };
                (b.clone(), b)
            }
            "oct" => {
                let o = if val < 0 {
                    format!("-0o{:o}", val.unsigned_abs())
                } else {
                    format!("0o{:o}", val)
                };
                (o.clone(), o)
            }
            _ => {
                let d = val.to_string();
                (d.clone(), d)
            }
        };
        return Some((disp, copy, format!("Base conversion ({s})")));
    }

    // Split `<number><optional space><unit>`
    let (num_str, from_unit) = split_num_unit(lhs)?;
    let val: f64 = num_str.parse().ok()?;
    if !val.is_finite() {
        return None;
    }

    // Temperature
    if let (Some(f), Some(t)) = (temp_unit(from_unit), temp_unit(target)) {
        if f == t {
            return None;
        }
        let c = match f {
            'c' => val,
            'f' => (val - 32.0) * 5.0 / 9.0,
            _ => val - 273.15,
        };
        let out = match t {
            'c' => c,
            'f' => c * 9.0 / 5.0 + 32.0,
            _ => c + 273.15,
        };
        let sym = match t {
            'c' => "°C",
            'f' => "°F",
            _ => "K",
        };
        let num = format_number(out);
        return Some((format!("{num} {sym}"), num, format!("Unit conversion ({s})")));
    }

    // Linear unit families
    let (f_cat, f_scale) = linear_unit(from_unit)?;
    let (t_cat, t_scale) = linear_unit(target)?;
    if f_cat != t_cat || from_unit == target {
        return None;
    }
    let out = val * f_scale / t_scale;
    if !out.is_finite() {
        return None;
    }
    let num = format_number(out);
    Some((format!("{num} {target}"), num, format!("Unit conversion ({s})")))
}

fn parse_int_literal(s: &str) -> Option<i128> {
    let s = s.trim().replace('_', "");
    let (neg, body) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else {
        (false, s.as_str())
    };
    let u = if let Some(h) = body.strip_prefix("0x") {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(b) = body.strip_prefix("0b") {
        i128::from_str_radix(b, 2).ok()?
    } else if let Some(o) = body.strip_prefix("0o") {
        i128::from_str_radix(o, 8).ok()?
    } else {
        body.parse::<i128>().ok()?
    };
    Some(if neg { -u } else { u })
}

fn split_num_unit(s: &str) -> Option<(&str, &str)> {
    let mut split = 0;
    for (i, c) in s.char_indices() {
        if c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+')) {
            split = i + c.len_utf8();
        } else {
            break;
        }
    }
    if split == 0 {
        return None;
    }
    let num = s[..split].trim();
    let unit = s[split..].trim();
    if num.is_empty() || unit.is_empty() || unit.contains(char::is_whitespace) {
        return None;
    }
    Some((num, unit))
}

fn temp_unit(u: &str) -> Option<char> {
    match u {
        "c" | "°c" | "celsius" => Some('c'),
        "f" | "°f" | "fahrenheit" => Some('f'),
        "k" | "kelvin" => Some('k'),
        _ => None,
    }
}

fn linear_unit(u: &str) -> Option<(u8, f64)> {
    // 1: length (meters), 2: mass (grams), 3: data (bytes), 4: css (px), 5: time (seconds)
    Some(match u {
        "mm" => (1, 0.001),
        "cm" => (1, 0.01),
        "m" | "meter" | "meters" => (1, 1.0),
        "km" => (1, 1000.0),
        "in" | "inch" | "inches" => (1, 0.0254),
        "ft" | "foot" | "feet" => (1, 0.3048),
        "yd" | "yard" | "yards" => (1, 0.9144),
        "mi" | "mile" | "miles" => (1, 1609.344),

        "mg" => (2, 0.001),
        "g" | "gram" | "grams" => (2, 1.0),
        "kg" => (2, 1000.0),
        "oz" => (2, 28.349523125),
        "lb" | "lbs" => (2, 453.59237),

        "b" | "byte" | "bytes" => (3, 1.0),
        "kb" => (3, 1_000.0),
        "mb" => (3, 1_000_000.0),
        "gb" => (3, 1_000_000_000.0),
        "tb" => (3, 1_000_000_000_000.0),
        "kib" => (3, 1024.0),
        "mib" => (3, 1_048_576.0),
        "gib" => (3, 1_073_741_824.0),
        "tib" => (3, 1_099_511_627_776.0),

        "px" => (4, 1.0),
        "rem" | "em" => (4, 16.0),
        "pt" => (4, 4.0 / 3.0),

        "ms" => (5, 0.001),
        "s" | "sec" | "secs" | "second" | "seconds" => (5, 1.0),
        "min" | "mins" | "minute" | "minutes" => (5, 60.0),
        "h" | "hr" | "hrs" | "hour" | "hours" => (5, 3600.0),
        "d" | "day" | "days" => (5, 86_400.0),
        _ => return None,
    })
}

fn eval_math(raw: &str) -> Option<(String, String, String)> {
    let lower = raw.to_ascii_lowercase();
    // Handle `15% of 240` shorthand cleanly.
    if let Some((pct, base)) = lower.split_once("% of ") {
        let p: f64 = pct.trim().parse().ok()?;
        let b: f64 = base.trim().parse().ok()?;
        let res = (p / 100.0) * b;
        if !res.is_finite() {
            return None;
        }
        let f = format_number(res);
        return Some((f.clone(), f, format!("Calculator ({raw})")));
    }

    // Fast reject: must contain at least one digit or known math constant/fn, and at least one
    // operator, parens, percent, or hex/bin prefix (so plain `2026` doesn't trigger calculator).
    let has_trigger = lower.contains(['+', '-', '*', '/', '^', '%', '('])
        || lower.starts_with("0x")
        || lower.starts_with("0b")
        || lower.starts_with("0o");
    if !has_trigger {
        return None;
    }
    // Reject dates or version numbers like `2026-11-30`? Wait: `2026-11-30` is valid math,
    // keep it allowed, but reject URLs/IPs/words.
    let mut parser = MathParser {
        bytes: lower.as_bytes(),
        pos: 0,
        ops: 0,
    };
    let val = parser.parse_expr()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() || !val.is_finite() {
        return None;
    }
    if parser.ops == 0 {
        return None;
    }
    let formatted = format_number(val);
    Some((formatted.clone(), formatted, format!("Calculator ({raw})")))
}

struct MathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    ops: usize,
}

impl<'a> MathParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    self.ops += 1;
                    let rhs = self.parse_term()?;
                    lhs += rhs;
                }
                Some(b'-') => {
                    self.pos += 1;
                    self.ops += 1;
                    let rhs = self.parse_term()?;
                    lhs -= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut lhs = self.parse_power()?;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    self.ops += 1;
                    lhs *= self.parse_power()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    self.ops += 1;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Some(b'%') => {
                    self.pos += 1;
                    self.ops += 1;
                    // Postfix percent if next is not a factor, otherwise modulo.
                    let next = self.peek();
                    if matches!(next, None | Some(b'+') | Some(b'-') | Some(b')') | Some(b'*') | Some(b'/')) {
                        lhs /= 100.0;
                    } else {
                        let rhs = self.parse_power()?;
                        if rhs == 0.0 {
                            return None;
                        }
                        lhs %= rhs;
                    }
                }
                // Implicit multiplication like `2(3+4)` or `2pi`.
                Some(b'(') => {
                    self.ops += 1;
                    lhs *= self.parse_power()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_power(&mut self) -> Option<f64> {
        let base = self.parse_unary()?;
        if self.peek() == Some(b'^') {
            self.pos += 1;
            self.ops += 1;
            let exp = self.parse_power()?;
            Some(base.powf(exp))
        } else {
            Some(base)
        }
    }

    fn parse_unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(b'-') => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<f64> {
        self.skip_ws();
        let b = *self.bytes.get(self.pos)?;
        if b == b'(' {
            self.pos += 1;
            let v = self.parse_expr()?;
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            return Some(v);
        }
        if b.is_ascii_digit() || b == b'.' {
            return self.parse_number();
        }
        if b.is_ascii_alphabetic() {
            let start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphanumeric() {
                self.pos += 1;
            }
            let ident = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
            match ident {
                "pi" => return Some(std::f64::consts::PI),
                "e" => return Some(std::f64::consts::E),
                _ => {}
            }
            if self.peek() != Some(b'(') {
                return None;
            }
            self.pos += 1;
            let arg = self.parse_expr()?;
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            self.ops += 1;
            return match ident {
                "sqrt" if arg >= 0.0 => Some(arg.sqrt()),
                "abs" => Some(arg.abs()),
                "sin" => Some(arg.sin()),
                "cos" => Some(arg.cos()),
                "tan" => Some(arg.tan()),
                "ln" if arg > 0.0 => Some(arg.ln()),
                "log" | "log10" if arg > 0.0 => Some(arg.log10()),
                "log2" if arg > 0.0 => Some(arg.log2()),
                "round" => Some(arg.round()),
                "floor" => Some(arg.floor()),
                "ceil" => Some(arg.ceil()),
                _ => None,
            };
        }
        None
    }

    fn parse_number(&mut self) -> Option<f64> {
        let start = self.pos;
        if self.bytes[start..].starts_with(b"0x") {
            self.pos += 2;
            let hex_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_hexdigit() {
                self.pos += 1;
            }
            if self.pos == hex_start {
                return None;
            }
            self.ops += 1;
            let s = std::str::from_utf8(&self.bytes[hex_start..self.pos]).ok()?;
            return u64::from_str_radix(s, 16).ok().map(|v| v as f64);
        }
        if self.bytes[start..].starts_with(b"0b") {
            self.pos += 2;
            let bin_start = self.pos;
            while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'0' | b'1') {
                self.pos += 1;
            }
            if self.pos == bin_start {
                return None;
            }
            self.ops += 1;
            let s = std::str::from_utf8(&self.bytes[bin_start..self.pos]).ok()?;
            return u64::from_str_radix(s, 2).ok().map(|v| v as f64);
        }
        if self.bytes[start..].starts_with(b"0o") {
            self.pos += 2;
            let oct_start = self.pos;
            while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'0'..=b'7') {
                self.pos += 1;
            }
            if self.pos == oct_start {
                return None;
            }
            self.ops += 1;
            let s = std::str::from_utf8(&self.bytes[oct_start..self.pos]).ok()?;
            return u64::from_str_radix(s, 8).ok().map(|v| v as f64);
        }
        let mut dots = 0;
        while self.pos < self.bytes.len() {
            let c = self.bytes[self.pos];
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == b'.' && dots == 0 {
                dots += 1;
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        s.parse::<f64>().ok()
    }
}

fn format_number(v: f64) -> String {
    let v = if v.abs() < 1e-12 { 0.0 } else { v };
    if v.fract().abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::bookmarks::Bookmarks;
    use crate::model::history::History;
    use crate::model::session::Session;

    fn sample_index() -> AutocompleteIndex {
        let mut hist = History::default();
        let now = 1_700_000_000;
        // Frequently & recently visited github.
        for i in 0..8 {
            hist.record("https://github.com/rust-lang/rust", now - i * 100);
        }
        hist.set_title("https://github.com/rust-lang/rust", "GitHub - rust-lang/rust");
        hist.record_typed("https://github.com/");
        hist.record_typed("https://github.com/");

        // Older single visit to another site.
        hist.record("https://example.org/old-page", now - 40 * 86_400);
        hist.set_title("https://example.org/old-page", "Old Example Page");

        // Bookmark with zero history visits.
        let mut bm = Bookmarks::default();
        bm.add(
            "https://doc.rust-lang.org/std/collections/struct.HashMap.html",
            "HashMap in std::collections - Rust",
            None,
            None,
            now,
        );

        let session = Session::default();
        let mut idx = AutocompleteIndex::new();
        idx.rebuild(&hist, &bm, &session, &[], now);
        idx
    }

    #[test]
    fn frecency_and_origin_inline_autofill() {
        let idx = sample_index();
        let cfg = AutocompleteSettings::default();
        let res = idx.query("git", SearchEngine::Google, &cfg, &[], 0, &[], true);
        let inl = res.inline.expect("should inline-complete github.com");
        assert_eq!(inl.full_text, "github.com");
        assert_eq!(inl.typed_bytes, 3);
        assert_eq!(inl.url, "https://github.com/");
        assert_eq!(res.items[0].primary, "github.com");
        assert_eq!(res.items[0].tab_to_search.map(|b| b.tag), Some("!gh"));
    }

    #[test]
    fn inline_autofill_disabled_when_backspacing_or_toggled_off() {
        let idx = sample_index();
        let mut cfg = AutocompleteSettings::default();
        // Backspace / destructive edit -> allow_inline = false.
        let res = idx.query("git", SearchEngine::Google, &cfg, &[], 0, &[], false);
        assert!(res.inline.is_none());
        assert_eq!(res.items[0].kind, SuggestionKind::Search);

        // User turned off inline_autofill for strict literal input.
        cfg.inline_autofill = false;
        let res2 = idx.query("git", SearchEngine::Google, &cfg, &[], 0, &[], true);
        assert!(res2.inline.is_none());
    }

    #[test]
    fn multi_token_matches_bookmarks_and_history() {
        let idx = sample_index();
        let cfg = AutocompleteSettings::default();
        let res = idx.query("rust hash", SearchEngine::Google, &cfg, &[], 0, &[], true);
        assert!(res.items.iter().any(|i| {
            i.kind == SuggestionKind::Bookmark && i.primary.contains("HashMap")
        }));
    }

    #[test]
    fn scope_filters_and_bangs_work() {
        let idx = sample_index();
        let cfg = AutocompleteSettings::default();

        let bm = idx.query("* hash", SearchEngine::Google, &cfg, &[], 0, &[], true);
        assert_eq!(bm.scope_badge.as_deref(), Some("Bookmarks"));
        assert_eq!(bm.items.len(), 1);
        assert_eq!(bm.items[0].kind, SuggestionKind::Bookmark);

        let bang = idx.query("!yt lo-fi beats", SearchEngine::Google, &cfg, &[], 0, &[], true);
        assert_eq!(bang.scope_badge.as_deref(), Some("YouTube"));
        assert_eq!(
            bang.items[0].target_url.as_deref(),
            Some("https://www.youtube.com/results?search_query=lo-fi%20beats")
        );

        let act = idx.query("> mute", SearchEngine::Google, &cfg, &[], 0, &[], true);
        assert_eq!(act.scope_badge.as_deref(), Some("Commands"));
        assert!(act.items.iter().any(|i| i.kind == SuggestionKind::Action(QuickAction::ToggleMuteTab)));
    }

    #[test]
    fn open_tabs_surface_switch_to_tab() {
        let idx = sample_index();
        let cfg = AutocompleteSettings::default();
        let mut t1 = Tab::new(1, "https://news.ycombinator.com/");
        t1.title = "Hacker News".into();
        let t2 = Tab::new(2, crate::model::tab::NEW_TAB_URL);
        let res = idx.query("hacker", SearchEngine::Google, &cfg, &[t1, t2], 2, &[], true);
        assert!(res.items.iter().any(|i| {
            i.kind == SuggestionKind::OpenTab { tab_id: 1 }
                && i.badge.as_deref() == Some("Switch to tab")
        }));
    }

    #[test]
    fn calculator_and_unit_conversions() {
        assert_eq!(eval_quick_calc("45 * 12 + 8").unwrap().0, "548");
        assert_eq!(eval_quick_calc("sqrt(144)").unwrap().0, "12");
        assert_eq!(eval_quick_calc("2^10").unwrap().0, "1024");
        assert_eq!(eval_quick_calc("15% of 240").unwrap().0, "36");
        assert_eq!(eval_quick_calc("0xff").unwrap().0, "255");
        assert_eq!(eval_quick_calc("255 to hex").unwrap().0, "0xFF");
        assert_eq!(eval_quick_calc("32 px to rem").unwrap().0, "2 rem");
        assert_eq!(eval_quick_calc("32 f to c").unwrap().0, "0 °C");
        assert!(eval_quick_calc("2026").is_none());
    }

    #[test]
    fn privacy_gate_blocks_urls_and_scopes() {
        let cfg = AutocompleteSettings::default();
        assert!(should_fetch_remote("rust async", &cfg));
        assert!(!should_fetch_remote("a", &cfg));
        assert!(!should_fetch_remote("https://secret.internal/token", &cfg));
        assert!(!should_fetch_remote("github.com", &cfg));
        assert!(!should_fetch_remote("localhost:3000", &cfg));
        assert!(!should_fetch_remote("* bookmarks", &cfg));
        assert!(!should_fetch_remote("!gh tokio", &cfg));
        assert!(!should_fetch_remote("45 * 12", &cfg));
    }

    #[test]
    fn fuzzy_match_deep_path_inline_and_remote_merge() {
        let idx = sample_index();
        let cfg = AutocompleteSettings::default();

        // Fuzzy subsequence match (`ghub` -> `github.com`).
        let fuzzy = idx.query("ghub", SearchEngine::Google, &cfg, &[], 0, &[], false);
        assert!(fuzzy.items.iter().any(|i| i.secondary.contains("github.com") || i.primary.contains("github.com")));

        // Deep path inline completion once user types past `/`.
        let deep = idx.query("github.com/rust", SearchEngine::Google, &cfg, &[], 0, &[], true);
        let inl = deep.inline.expect("should inline-complete deep path");
        assert_eq!(inl.full_text, "github.com/rust-lang/rust");

        // Remote suggestions merge cleanly, skip exact duplicates, and respect MAX_RESULTS.
        let remote = vec![
            "rust".into(),
            "rust async".into(),
            "rust book".into(),
            "rustlings".into(),
            "rust hashmap".into(),
        ];
        let merged = idx.query("rust", SearchEngine::Google, &cfg, &[], 0, &remote, false);
        assert!(merged.items.len() <= MAX_RESULTS);
        // Should not duplicate row 0 ("rust").
        assert_eq!(
            merged
                .items
                .iter()
                .filter(|i| i.kind == SuggestionKind::Search && i.primary.eq_ignore_ascii_case("rust"))
                .count(),
            1
        );
        assert!(merged.items.iter().any(|i| i.primary == "rust async"));
    }

    #[test]
    fn handles_5000_history_entries_fast() {
        let mut hist = History::default();
        let now = 1_700_000_000;
        for i in 0..5000u64 {
            let url = format!("https://site{}.example.com/page/{}", i % 250, i);
            hist.record(&url, now - i * 60);
        }
        let mut idx = AutocompleteIndex::new();
        idx.rebuild(&hist, &Bookmarks::default(), &Session::default(), &[], now);
        let cfg = AutocompleteSettings::default();
        let res = idx.query("site42", SearchEngine::Google, &cfg, &[], 0, &[], true);
        assert!(res.inline.is_some());
        assert!(!res.items.is_empty());
        assert!(res.items.len() <= MAX_RESULTS);
    }

    #[test]
    fn action_scope_offers_new_incognito_window() {
        let mut idx = AutocompleteIndex::new();
        idx.rebuild(
            &History::default(),
            &Bookmarks::default(),
            &Session::default(),
            &[],
            1_700_000_000,
        );
        let cfg = AutocompleteSettings::default();
        let res = idx.query("> incognito", SearchEngine::Google, &cfg, &[], 0, &[], false);
        assert!(
            res.items
                .iter()
                .any(|item| item.kind == SuggestionKind::Action(QuickAction::NewIncognitoWindow)),
            "expected > incognito to surface NewIncognitoWindow action"
        );
        let tor_res = idx.query("> tor", SearchEngine::Google, &cfg, &[], 0, &[], false);
        assert!(
            tor_res
                .items
                .iter()
                .any(|item| item.kind == SuggestionKind::Action(QuickAction::NewTorWindow)),
            "expected > tor to surface NewTorWindow action"
        );
    }
}
