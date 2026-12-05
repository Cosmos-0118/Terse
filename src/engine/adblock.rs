//! Ad and tracker blocking powered by Brave's `adblock-rust`.
//!
//! - Network rules run in WebView2's `WebResourceRequested`: ad/tracker requests are answered
//!   locally (a `$redirect` surrogate when the rule has one, otherwise an error) and never hit
//!   the network. `$removeparam` is applied to top-level navigations.
//! - Cosmetic rules and `##+js()` scriptlets become a per-navigation bootstrap script
//!   (see [`AdblockShield::cosmetic_page`]).

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions, RuleTypes};
use adblock::request::Request;
use adblock::resources::{MimeType, Resource, ResourceType};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::model::storage::data_dir;
use crate::platform::wake::Waker;

/// Built-in ruleset covering common ad networks, pop-unders, and trackers.
/// Full community lists can be downloaded from Settings.
const BUILTIN_RULES: &str = include_str!("../../assets/filters/builtin.txt");

/// Cached MPL-2.0 redirect/scriptlet resources fetched on demand alongside community lists.
const RESOURCES_FILE: &str = "resources.json";
const RESOURCES_URL: &str =
    "https://raw.githubusercontent.com/brave/adblock-resources/master/dist/resources.json";

/// Cosmetic bootstrap; `__DATA__` is replaced by the per-page rules.
const COSMETIC_JS: &str = include_str!("../../assets/filters/cosmetic.js");

/// Community lists fetched by [`AdblockShield::download_community_lists`]. The uBlock lists
/// are the `.min` builds (preprocessor directives already resolved).
const LISTS: [(&str, &str); 10] = [
    // Pop-ups, overlays and redirect traps (heavy on `$popup` rules).
    ("ubo-annoyances.txt", "https://ublockorigin.github.io/uAssets/filters/annoyances.min.txt"),
    ("adguard-popups.txt", "https://filters.adtidy.org/extension/ublock/filters/19.txt"),
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    ("easyprivacy.txt", "https://easylist.to/easylist/easyprivacy.txt"),
    ("ubo-filters.txt", "https://ublockorigin.github.io/uAssets/filters/filters.min.txt"),
    ("ubo-quick-fixes.txt", "https://ublockorigin.github.io/uAssets/filters/quick-fixes.min.txt"),
    ("ubo-unbreak.txt", "https://ublockorigin.github.io/uAssets/filters/unbreak.min.txt"),
    ("ubo-privacy.txt", "https://ublockorigin.github.io/uAssets/filters/privacy.min.txt"),
    ("ubo-badware.txt", "https://ublockorigin.github.io/uAssets/filters/badware.min.txt"),
    (
        "peterlowe.txt",
        "https://pgl.yoyo.org/adservers/serverlist.php?hostformat=adblockplus&showintro=0&mimetype=plaintext",
    ),
];

/// What to do with a network request.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Fail the request.
    Block,
    /// Answer with a neutered stand-in (`$redirect=noop.js` and friends).
    Redirect { mime: String, body: Vec<u8> },
}

/// Cosmetic filtering for one top-level page.
pub struct CosmeticPage {
    /// Script to register with `AddScriptToExecuteOnDocumentCreated`.
    pub script: String,
    /// Passed back to [`AdblockShield::generic_selectors`] for the page's lifetime.
    pub exceptions: HashSet<String>,
}

/// Result of checking a page-initiated cross-site navigation or redirect hop.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum RedirectHit {
    None,
    /// A domain-level block rule (`||ad.example^`) matches the target. Safe to cancel only
    /// when the navigation was not a deliberate click.
    Loose,
    /// A `$popup` rule (ad/scam redirect list) matches the target.
    Strict,
}

/// What a `$csp=sandbox ...` rule denies a document. WebView2 can't rewrite response headers,
/// so the guards enforce these two bits themselves (no popups, no cross-site top navigation).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SandboxPolicy {
    pub no_popups: bool,
    pub no_top_nav: bool,
}

/// The `sandbox` directive of a (comma-joined) CSP header value, if any.
fn parse_sandbox(csp: &str) -> Option<SandboxPolicy> {
    let mut found: Option<SandboxPolicy> = None;
    for directive in csp.split([',', ';']) {
        let mut parts = directive.split_whitespace();
        if !parts.next().is_some_and(|d| d.eq_ignore_ascii_case("sandbox")) {
            continue;
        }
        let tokens: Vec<String> = parts.map(str::to_ascii_lowercase).collect();
        let has = |t: &str| tokens.iter().any(|x| x == t);
        let policy = SandboxPolicy {
            no_popups: !has("allow-popups"),
            no_top_nav: !has("allow-top-navigation") && !has("allow-top-navigation-by-user-activation"),
        };
        found = Some(match found {
            Some(prev) => SandboxPolicy {
                no_popups: prev.no_popups || policy.no_popups,
                no_top_nav: prev.no_top_nav || policy.no_top_nav,
            },
            None => policy,
        });
    }
    found
}

pub struct AdblockShield {
    /// Sites where the user turned shields off (host or any parent domain).
    disabled_sites: RefCell<HashSet<String>>,
    /// Only touched on the UI thread (WebView2 callbacks run there).
    engine: RefCell<Engine>,
    /// `$popup` rules (rewritten to document rules; `adblock` itself rejects `popup`). Kept
    /// apart so unrelated `@@` exceptions in the main engine can never allow a popup.
    popup: RefCell<Engine>,
    /// Result of the background list compile, applied from the `WM_APP_WAKE` handler
    /// (never inside a network request callback).
    pending: RefCell<Option<mpsc::Receiver<Loaded>>>,
    waker: Waker,
    enabled: AtomicBool,
    total_blocked: AtomicU64,
    rule_count: AtomicU64,
}

/// A finished background compile.
struct Loaded {
    bytes: Vec<u8>,
    popup_bytes: Vec<u8>,
    count: u64,
    resources: Vec<Resource>,
}

/// Network and cosmetic rules are both kept: cosmetic filtering needs them, and with
/// adblock 0.13's flatbuffer engine the extra memory is small.
fn parse_options() -> ParseOptions {
    ParseOptions {
        rule_types: RuleTypes::All,
        ..ParseOptions::default()
    }
}

/// Minimal built-in MPL-2.0 no-op redirect surrogates so `$redirect=` rules work even
/// before community resources are downloaded.
fn builtin_resources() -> Vec<Resource> {
    let text = |name: &str, aliases: &[&str], mime: MimeType, body: &str| Resource {
        name: name.to_string(),
        aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
        kind: ResourceType::Mime(mime),
        content: BASE64.encode(body),
        dependencies: Vec::new(),
        permission: Default::default(),
    };
    let raw_b64 = |name: &str, aliases: &[&str], mime: MimeType, content: &str| Resource {
        name: name.to_string(),
        aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
        kind: ResourceType::Mime(mime),
        content: content.to_string(),
        dependencies: Vec::new(),
        permission: Default::default(),
    };
    vec![
        text(
            "noop.js",
            &["noopjs", "noopjs.js"],
            MimeType::ApplicationJavascript,
            "(function(){})();",
        ),
        text("noop.txt", &["nooptext", "empty"], MimeType::TextPlain, ""),
        text("noop.css", &["noopcss"], MimeType::TextCss, ""),
        text(
            "noop.html",
            &["noopframe", "subdocument"],
            MimeType::TextHtml,
            "<!DOCTYPE html><html><head><title></title></head><body></body></html>",
        ),
        text("noop.json", &[], MimeType::ApplicationJson, "{}"),
        text("noop.xml", &[], MimeType::TextXml, "<noop/>"),
        // Minimal 1x1 transparent GIF89a.
        raw_b64(
            "1x1.gif",
            &["1x1-transparent.gif"],
            MimeType::ImageGif,
            "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7",
        ),
        // Minimal 1x1 transparent PNG.
        raw_b64(
            "2x2.png",
            &[
                "2x2-transparent.png",
                "3x2.png",
                "3x2-transparent.png",
                "32x32.png",
                "32x32-transparent.png",
            ],
            MimeType::ImagePng,
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGMAAQAABQABDQottAAAAABJRU5ErkJggg==",
        ),
    ]
}

fn merge_resources(primary: Vec<Resource>, fallbacks: Vec<Resource>) -> Vec<Resource> {
    let mut taken: HashSet<String> = HashSet::new();
    for r in &primary {
        taken.insert(r.name.clone());
        for a in &r.aliases {
            taken.insert(a.clone());
        }
    }
    let mut out = primary;
    for mut r in fallbacks {
        if taken.contains(&r.name) {
            continue;
        }
        r.aliases.retain(|a| !taken.contains(a));
        taken.insert(r.name.clone());
        for a in &r.aliases {
            taken.insert(a.clone());
        }
        out.push(r);
    }
    out
}

fn load_resources() -> Vec<Resource> {
    let cached = std::fs::read_to_string(AdblockShield::cache_dir().join(RESOURCES_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<Resource>>(&s).ok())
        .unwrap_or_default();
    merge_resources(cached, builtin_resources())
}

/// Resource-type options: a `$popup` rule that also carries one of these has a second,
/// independent meaning for that type, which stays in the main engine.
const TYPE_OPTIONS: [&str; 17] = [
    "script", "image", "stylesheet", "css", "xhr", "xmlhttprequest", "subdocument", "frame",
    "media", "font", "ping", "websocket", "other", "object", "document", "doc", "all",
];

/// Options that keep their meaning when a `$popup` rule is turned into a `$document` rule.
/// Anything else (`denyallow`, `csp`, `redirect`, ...) would change what the rule matches, so
/// such rules are skipped rather than approximated.
fn popup_safe_option(opt: &str) -> bool {
    matches!(
        opt,
        "third-party"
            | "3p"
            | "~third-party"
            | "~3p"
            | "first-party"
            | "1p"
            | "~first-party"
            | "~1p"
            | "important"
            | "match-case"
            | "badfilter"
    ) || opt.starts_with("domain=")
        || opt.starts_with("from=")
}

/// Splits one network rule that mentions `popup`. `None` when the line is unaffected;
/// otherwise `(rule for the main engine, rule for the popup engine)`.
///
/// - `$~popup` is dropped from the main rule (adblock rejects it, losing the whole rule).
/// - `$popup` becomes `$document` in the popup engine; the main engine only keeps the rule
///   when it also has a resource-type option.
fn split_popup_rule(line: &str) -> Option<(Option<String>, Option<String>)> {
    let t = line.trim();
    if t.is_empty()
        || t.starts_with('!')
        || t.starts_with('[')
        || ["##", "#@#", "#?#", "#$#", "#%#", "#@$#"].iter().any(|m| t.contains(m))
    {
        return None;
    }
    let (pattern, opts) = t.rsplit_once('$')?;
    // `$popunder` is the same thing as `$popup` for a guard that sees the window open.
    let tokens: Vec<&str> = opts
        .split(',')
        .map(str::trim)
        .map(|o| if o == "popunder" { "popup" } else { o })
        .collect();
    let has_popup = tokens.contains(&"popup");
    let has_not_popup = tokens.contains(&"~popup");
    if !has_popup && !has_not_popup {
        return None;
    }
    let others: Vec<&str> = tokens
        .iter()
        .copied()
        .filter(|o| *o != "popup" && *o != "~popup")
        .collect();
    let join = |opts: &[&str]| {
        if opts.is_empty() {
            pattern.to_string()
        } else {
            format!("{pattern}${}", opts.join(","))
        }
    };

    let main = if has_not_popup && !has_popup {
        Some(join(&others))
    } else if others.iter().any(|o| TYPE_OPTIONS.contains(o)) {
        Some(join(&others))
    } else {
        None
    };
    let popup = if has_popup && others.iter().all(|o| TYPE_OPTIONS.contains(o) || popup_safe_option(o)) {
        let mut opts = vec!["document"];
        opts.extend(others.iter().copied().filter(|o| !TYPE_OPTIONS.contains(o)));
        Some(format!("{pattern}${}", opts.join(",")))
    } else {
        None
    };
    Some((main, popup))
}

/// Rewrites a list for the two engines: `(main list, popup rules)`.
fn split_popup_list(text: &str) -> (std::borrow::Cow<'_, str>, String) {
    if !text.contains("popup") && !text.contains("popunder") {
        return (std::borrow::Cow::Borrowed(text), String::new());
    }
    let mut main = String::with_capacity(text.len());
    let mut popup = String::new();
    for line in text.lines() {
        match split_popup_rule(line) {
            None => {
                main.push_str(line);
                main.push('\n');
            }
            Some((m, p)) => {
                if let Some(m) = m {
                    main.push_str(&m);
                    main.push('\n');
                }
                if let Some(p) = p {
                    popup.push_str(&p);
                    popup.push('\n');
                }
            }
        }
    }
    (std::borrow::Cow::Owned(main), popup)
}

fn popup_parse_options() -> ParseOptions {
    ParseOptions {
        rule_types: RuleTypes::NetworkOnly,
        ..ParseOptions::default()
    }
}

/// Compiles lists into the main engine and the `$popup` engine.
fn compile<'a>(lists: impl IntoIterator<Item = &'a str>) -> (Engine, Engine) {
    let mut main = FilterSet::new(false);
    let mut popup = FilterSet::new(false);
    for text in lists {
        let (rest, popup_rules) = split_popup_list(text);
        main.add_filter_list(rest.into_owned(), parse_options());
        if !popup_rules.is_empty() {
            popup.add_filter_list(popup_rules, popup_parse_options());
        }
    }
    (
        Engine::new_with_filter_set(main),
        Engine::new_with_filter_set(popup),
    )
}

/// Compile the built-in rules, plus every cached `.txt` list when `with_lists` is set.
fn build_engine(with_lists: bool) -> (Engine, Engine, u64) {
    let mut count = count_valid_lines(BUILTIN_RULES);
    let mut texts: Vec<String> = Vec::new();

    if with_lists && let Ok(entries) = std::fs::read_dir(AdblockShield::cache_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "txt")
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                count += count_valid_lines(&text);
                texts.push(text);
            }
        }
    }
    let (main, popup) = compile(
        std::iter::once(BUILTIN_RULES).chain(texts.iter().map(String::as_str)),
    );
    (main, popup, count)
}

/// Bumped whenever the compiled rule set changes shape (v2: cosmetic rules are kept; v3: a
/// second `$popup` engine), so an older snapshot is never reused.
const SNAPSHOT_FILE: &str = "engine-v3.dat";
const LEGACY_SNAPSHOT_FILES: [&str; 2] = ["engine.dat", "engine-v2.dat"];

/// The lists are re-checked in the background once the last successful check is this old.
/// Checks are conditional (ETag), so an unchanged list costs a `304` and no recompile.
const LIST_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Touched after every successful check, including ones where every list was unchanged. Not a
/// `.txt`, so it never invalidates the compiled snapshot.
const CHECKED_FILE: &str = "last-check.stamp";

fn last_check_time() -> Option<std::time::SystemTime> {
    std::fs::metadata(AdblockShield::cache_dir().join(CHECKED_FILE))
        .ok()?
        .modified()
        .ok()
        .or_else(newest_list_mtime)
}

fn newest_list_mtime() -> Option<std::time::SystemTime> {
    std::fs::read_dir(AdblockShield::cache_dir())
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "txt"))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()
}

/// Both engines, serialized.
struct Snapshot {
    main: Vec<u8>,
    popup: Vec<u8>,
    count: u64,
}

/// Snapshot layout: little-endian rule count (8), main engine length (8), then the main and
/// popup `Engine::serialize()` bytes. Only used when it is at least as new as every cached list.
fn read_snapshot() -> Option<Snapshot> {
    let path = AdblockShield::cache_dir().join(SNAPSHOT_FILE);
    let snap_time = std::fs::metadata(&path).ok()?.modified().ok()?;
    if newest_list_mtime()? > snap_time {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.len() < 16 {
        return None;
    }
    let count = u64::from_le_bytes(bytes[..8].try_into().ok()?);
    let main_len = usize::try_from(u64::from_le_bytes(bytes[8..16].try_into().ok()?)).ok()?;
    let body = &bytes[16..];
    if main_len > body.len() {
        return None;
    }
    let (main, popup) = body.split_at(main_len);
    // Reject snapshots from an incompatible adblock version instead of loading nothing.
    Engine::default().deserialize(main).ok()?;
    Engine::default().deserialize(popup).ok()?;
    Some(Snapshot {
        main: main.to_vec(),
        popup: popup.to_vec(),
        count,
    })
}

fn write_snapshot(snap: &Snapshot) {
    let dir = AdblockShield::cache_dir();
    let tmp = dir.join("engine.dat.tmp");
    let mut out = Vec::with_capacity(snap.main.len() + snap.popup.len() + 16);
    out.extend_from_slice(&snap.count.to_le_bytes());
    out.extend_from_slice(&(snap.main.len() as u64).to_le_bytes());
    out.extend_from_slice(&snap.main);
    out.extend_from_slice(&snap.popup);
    if std::fs::write(&tmp, out).is_ok()
        && std::fs::rename(&tmp, dir.join(SNAPSHOT_FILE)).is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
    for legacy in LEGACY_SNAPSHOT_FILES {
        let _ = std::fs::remove_file(dir.join(legacy));
    }
}

fn has_cached_lists() -> bool {
    std::fs::read_dir(AdblockShield::cache_dir())
        .map(|rd| {
            rd.flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "txt"))
        })
        .unwrap_or(false)
}

/// `data:<mime>[;base64],<payload>` as produced by the engine for `$redirect` resources.
fn parse_data_uri(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    Some((mime.to_string(), BASE64.decode(payload).ok()?))
}

/// `scheme://host/` of a web URL, for domain-level rule matching.
fn site_root(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    Some(format!("{}://{}/", parsed.scheme(), parsed.host_str()?))
}

/// Only plain web pages get cosmetic filtering.
fn web_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    Some(parsed.host_str()?.to_ascii_lowercase())
}

impl AdblockShield {
    /// Starts with the small built-in ruleset; cached full lists compile on a background
    /// thread and are swapped in when ready, so startup never waits on them.
    pub fn new(enabled: bool, waker: Waker) -> Self {
        let (engine, popup, count) = build_engine(false);
        let shield = Self {
            disabled_sites: RefCell::new(HashSet::new()),
            engine: RefCell::new(engine),
            popup: RefCell::new(popup),
            pending: RefCell::new(None),
            waker,
            enabled: AtomicBool::new(enabled),
            total_blocked: AtomicU64::new(0),
            rule_count: AtomicU64::new(count),
        };
        if has_cached_lists() {
            shield.spawn_load();
        }
        shield
    }

    /// No community lists cached yet, or the last successful check is older than [`LIST_MAX_AGE`].
    pub fn lists_stale() -> bool {
        !has_cached_lists()
            || last_check_time()
                .and_then(|t| t.elapsed().ok())
                .is_none_or(|age| age > LIST_MAX_AGE)
    }

    pub fn cache_dir() -> PathBuf {
        let dir = data_dir().join("adblock");
        if !crate::model::storage::is_incognito() {
            let _ = std::fs::create_dir_all(&dir);
        }
        dir
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Replace the set of sites with shields turned off.
    pub fn set_disabled_sites(&self, sites: impl IntoIterator<Item = String>) {
        *self.disabled_sites.borrow_mut() = sites.into_iter().map(|s| s.to_ascii_lowercase()).collect();
    }

    /// Shields are off for this page's site (the host or one of its parent domains).
    pub fn site_disabled(&self, url: &str) -> bool {
        let sites = self.disabled_sites.borrow();
        if sites.is_empty() {
            return false;
        }
        let Some(mut host) = web_host(url) else {
            return false;
        };
        loop {
            if sites.contains(&host) {
                return true;
            }
            match host.split_once('.') {
                Some((_, rest)) if rest.contains('.') => host = rest.to_string(),
                _ => return false,
            }
        }
    }

    /// Blocking is on globally and not turned off for the page at `url`.
    fn active_for(&self, url: &str) -> bool {
        self.is_enabled() && !self.site_disabled(url)
    }

    /// `a` and `b` belong to different sites (registrable domains).
    pub fn cross_site(&self, a: &str, b: &str) -> bool {
        web_host(a).is_some()
            && web_host(b).is_some()
            && Request::new(a, b, "document", "GET").is_ok_and(|r| r.is_third_party)
    }

    /// `$csp=sandbox` rules for a document or subframe at `url` shown on `source`.
    pub fn sandbox_policy(&self, url: &str, source: &str, frame: bool) -> Option<SandboxPolicy> {
        if !self.active_for(source) || web_host(url).is_none() {
            return None;
        }
        let kind = if frame { "subdocument" } else { "document" };
        let req = Request::new(url, source, kind, "GET").ok()?;
        let csp = self.engine.borrow().get_csp_directives(&req)?;
        parse_sandbox(&csp)
    }

    pub fn total_blocked(&self) -> u64 {
        self.total_blocked.load(Ordering::Relaxed)
    }

    pub fn rule_count(&self) -> u64 {
        self.rule_count.load(Ordering::Relaxed)
    }

    /// Page-initiated top-level navigation (or one redirect hop of it) from `origin` to
    /// `target`. Only cross-site targets are ever flagged. `Loose` matches domain-level block
    /// rules only (never path patterns), so a generic `/ads/` rule can't hit a real page.
    pub fn check_navigation(&self, target: &str, origin: &str) -> RedirectHit {
        if !self.active_for(origin) || web_host(target).is_none() || web_host(origin).is_none() {
            return RedirectHit::None;
        }
        let Ok(req) = Request::new(target, origin, "document", "GET") else {
            return RedirectHit::None;
        };
        if !req.is_third_party {
            return RedirectHit::None;
        }
        if self.popup.borrow().check_network_request(&req).should_block() {
            return RedirectHit::Strict;
        }
        let Some(root) = site_root(target) else {
            return RedirectHit::None;
        };
        match Request::new(&root, origin, "document", "GET") {
            Ok(root_req) if self.engine.borrow().check_network_request(&root_req).should_block() => {
                RedirectHit::Loose
            }
            _ => RedirectHit::None,
        }
    }

    /// A script-opened window (`target`) matches a `$popup` rule. The opener is checked as
    /// both the top-level page and the frame that called `window.open`: an ad iframe on
    /// `site.com` opening its own domain looks first-party from the frame alone.
    pub fn check_popup(&self, target: &str, openers: &[&str]) -> bool {
        if web_host(target).is_none() || !openers.first().is_some_and(|o| self.active_for(o)) {
            return false;
        }
        let popup = self.popup.borrow();
        openers.iter().any(|opener| {
            web_host(opener).is_some()
                && Request::new(target, opener, "document", "GET")
                    .is_ok_and(|req| popup.check_network_request(&req).should_block())
        })
    }

    /// A script-opened window whose site is blocked by a plain domain rule (`||popads.net^`),
    /// not only by a `$popup` rule. Callers must exempt a click on a link to that very site.
    pub fn check_popup_domain(&self, target: &str, opener: &str) -> bool {
        if web_host(target).is_none() || web_host(opener).is_none() || !self.active_for(opener) {
            return false;
        }
        let Ok(req) = Request::new(target, opener, "document", "GET") else {
            return false;
        };
        if !req.is_third_party {
            return false;
        }
        let Some(root) = site_root(target) else {
            return false;
        };
        Request::new(&root, opener, "document", "GET")
            .is_ok_and(|r| self.engine.borrow().check_network_request(&r).should_block())
    }

    /// Evaluates a WebView2 network request before it reaches the network.
    pub fn check(
        &self,
        url: &str,
        source_url: &str,
        resource_type: &str,
        method: &str,
    ) -> Verdict {
        if !self.active_for(source_url) {
            return Verdict::Allow;
        }
        // WebView2 reports iframes as "document" too. The top-level navigation is the
        // request for the page itself (never blocked, so typed URLs always load); any other
        // document request is a subframe.
        let resource_type = if resource_type == "document" {
            if url == source_url {
                return Verdict::Allow;
            }
            "subdocument"
        } else {
            resource_type
        };
        let Ok(req) = Request::new(url, source_url, resource_type, method) else {
            return Verdict::Allow;
        };
        let result = self.engine.borrow().check_network_request(&req);
        if !result.should_block() {
            return Verdict::Allow;
        }
        self.total_blocked.fetch_add(1, Ordering::Relaxed);
        match result.redirect.as_deref().and_then(parse_data_uri) {
            Some((mime, body)) => Verdict::Redirect { mime, body },
            None => Verdict::Block,
        }
    }

    /// `$removeparam`: the same URL without tracking parameters, if any rule strips some.
    pub fn strip_tracking_params(&self, url: &str) -> Option<String> {
        if !self.active_for(url) || web_host(url).is_none() {
            return None;
        }
        let req = Request::new(url, url, "document", "GET").ok()?;
        let rewritten = self.engine.borrow().check_network_request(&req).rewritten_url?;
        (rewritten != url).then_some(rewritten)
    }

    /// Cosmetic rules and scriptlets for a top-level page, or `None` when there is nothing
    /// to do for it (non-web URL, blocking off, or no rules and generic hiding disabled).
    /// With `frame`, the script is for an embedded frame of that host (it runs only inside
    /// frames, never generic hiding), otherwise for the top-level page (top frame only).
    pub fn cosmetic_page(&self, url: &str, frame: bool) -> Option<CosmeticPage> {
        if !self.active_for(url) {
            return None;
        }
        let host = web_host(url)?;
        let res = self.engine.borrow().url_cosmetic_resources(url);
        if res.hide_selectors.is_empty()
            && res.procedural_actions.is_empty()
            && res.injected_script.is_empty()
            && (res.generichide || frame)
        {
            return None;
        }

        let host_json = serde_json::to_string(&host).ok()?;
        let mut hide: Vec<&String> = res.hide_selectors.iter().collect();
        hide.sort();
        let proc: Vec<&String> = res.procedural_actions.iter().collect();
        let data = serde_json::json!({
            "h": host,
            "g": res.generichide || frame,
            "f": frame,
            "hide": hide,
            "proc": proc,
        });

        let mut script = String::new();
        if !res.injected_script.is_empty() {
            // Scriptlets share `scriptletGlobals` (uBO convention) and run in the page's world.
            script.push_str(&format!(
                "(function(){{'use strict';if((window.top!==window)!=={frame}||location.hostname!=={host_json})return;\
                 const scriptletGlobals={{}};\n{}\n}})();\n",
                res.injected_script
            ));
        }
        script.push_str(&COSMETIC_JS.replacen("__DATA__", &data.to_string(), 1));
        Some(CosmeticPage {
            script,
            exceptions: res.exceptions,
        })
    }

    /// Stage two of generic cosmetic filtering: selectors for the classes/ids a page uses.
    pub fn generic_selectors(
        &self,
        classes: &[String],
        ids: &[String],
        exceptions: &HashSet<String>,
    ) -> Vec<String> {
        if !self.is_enabled() {
            return Vec::new();
        }
        self.engine
            .borrow()
            .hidden_class_id_selectors(classes, ids, exceptions)
    }

    /// Recompiles built-in rules plus all cached `.txt` lists in the background.
    pub fn reload_from_disk(&self) {
        // Free the old (large) engine right away so two full engines are never resident.
        let (small, small_popup, n) = build_engine(false);
        *self.engine.borrow_mut() = small;
        *self.popup.borrow_mut() = small_popup;
        self.rule_count.store(n, Ordering::Relaxed);
        self.spawn_load();
    }

    /// `Engine` isn't `Send`, so the worker produces serialized bytes (from the on-disk
    /// snapshot when it is fresh, otherwise by parsing the lists and refreshing the snapshot)
    /// and the UI thread deserializes them when woken.
    fn spawn_load(&self) {
        let (tx, rx) = mpsc::channel();
        *self.pending.borrow_mut() = Some(rx);
        let waker = self.waker;
        let _ = std::thread::Builder::new()
            .name("adblock-load".into())
            .spawn(move || {
                let snap = read_snapshot().unwrap_or_else(|| {
                    let (engine, popup, count) = build_engine(true);
                    let snap = Snapshot {
                        main: engine.serialize(),
                        popup: popup.serialize(),
                        count,
                    };
                    if !crate::model::storage::is_incognito() {
                        write_snapshot(&snap);
                    }
                    snap
                });
                let _ = tx.send(Loaded {
                    bytes: snap.main,
                    popup_bytes: snap.popup,
                    count: snap.count,
                    resources: load_resources(),
                });
                waker.wake();
            });
    }

    /// Swap in a finished background compile. Call from the UI thread, outside any request.
    pub fn apply_pending(&self) {
        let ready = self
            .pending
            .borrow()
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(loaded) = ready {
            let mut engine = self.engine.borrow_mut();
            if engine.deserialize(&loaded.bytes).is_ok() {
                engine.use_resources(loaded.resources);
                self.rule_count.store(loaded.count, Ordering::Relaxed);
                // The popup rules belong to the same compile; a failure only loses them.
                let _ = self.popup.borrow_mut().deserialize(&loaded.popup_bytes);
            }
            drop(engine);
            *self.pending.borrow_mut() = None;
        }
    }

    /// Async fetch of the community lists into `%LOCALAPPDATA%\Terse\adblock\`. A list that
    /// fails is skipped; the call only fails when none could be fetched. Returns how many lists
    /// actually changed (unchanged ones answer `304` and are left untouched).
    pub async fn download_community_lists() -> Result<usize, String> {
        let client = reqwest::Client::builder()
            .user_agent("TerseBrowser/0.1")
            .build()
            .map_err(|e| e.to_string())?;

        let dir = Self::cache_dir();
        let mut downloaded = 0usize;
        let mut checked = 0usize;
        let mut first_error = None;
        for (filename, url) in LISTS {
            match Self::fetch_list(&client, &dir, filename, url).await {
                Ok((None, _)) => checked += 1,
                Ok((Some(text), etag)) => match tokio::fs::write(dir.join(filename), text).await {
                    Ok(()) => {
                        let tag = dir.join(format!("{filename}.etag"));
                        match etag {
                            Some(t) => {
                                let _ = tokio::fs::write(tag, t).await;
                            }
                            None => {
                                let _ = tokio::fs::remove_file(tag).await;
                            }
                        }
                        downloaded += 1;
                        checked += 1;
                    }
                    Err(e) => {
                        first_error.get_or_insert(format!("Failed writing {filename}: {e}"));
                    }
                },
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        // Also refresh the optional MPL-2.0 scriptlet/redirect resources bundle.
        if let Ok((Some(text), etag)) = Self::fetch_resources(&client, &dir).await {
            if tokio::fs::write(dir.join(RESOURCES_FILE), text).await.is_ok() {
                let tag = dir.join(format!("{RESOURCES_FILE}.etag"));
                match etag {
                    Some(t) => {
                        let _ = tokio::fs::write(tag, t).await;
                    }
                    None => {
                        let _ = tokio::fs::remove_file(tag).await;
                    }
                }
                downloaded += 1;
                checked += 1;
            }
        }
        if checked == 0 {
            return Err(first_error.unwrap_or_else(|| "no filter lists configured".into()));
        }
        let _ = tokio::fs::write(dir.join(CHECKED_FILE), b"").await;
        Ok(downloaded)
    }

    async fn fetch_resources(
        client: &reqwest::Client,
        dir: &std::path::Path,
    ) -> Result<(Option<String>, Option<String>), String> {
        let mut req = client.get(RESOURCES_URL);
        if dir.join(RESOURCES_FILE).exists() {
            if let Ok(tag) =
                tokio::fs::read_to_string(dir.join(format!("{RESOURCES_FILE}.etag"))).await
            {
                let tag = tag.trim();
                if !tag.is_empty() {
                    req = req.header(reqwest::header::IF_NONE_MATCH, tag);
                }
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Failed fetching {RESOURCES_FILE}: {e}"))?;
        if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok((None, None));
        }
        if !resp.status().is_success() {
            return Err(format!("HTTP {} fetching {RESOURCES_FILE}", resp.status()));
        }
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = resp.text().await.map_err(|e| e.to_string())?;
        if serde_json::from_str::<Vec<Resource>>(&text).is_err() {
            return Err(format!("{RESOURCES_FILE} is not a valid resource list"));
        }
        Ok((Some(text), etag))
    }

    /// `Ok((None, _))` means the server says our cached copy is current.
    async fn fetch_list(
        client: &reqwest::Client,
        dir: &std::path::Path,
        filename: &str,
        url: &str,
    ) -> Result<(Option<String>, Option<String>), String> {
        let mut req = client.get(url);
        // Only revalidate when the list and its ETag are both on disk.
        if dir.join(filename).exists() {
            if let Ok(tag) = tokio::fs::read_to_string(dir.join(format!("{filename}.etag"))).await {
                let tag = tag.trim();
                if !tag.is_empty() {
                    req = req.header(reqwest::header::IF_NONE_MATCH, tag);
                }
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Failed fetching {filename}: {e}"))?;
        if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok((None, None));
        }
        if !resp.status().is_success() {
            return Err(format!("HTTP {} fetching {filename}", resp.status()));
        }
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = resp.text().await.map_err(|e| e.to_string())?;
        // An HTML error page would otherwise be cached as a "list" and compile to nothing.
        if count_valid_lines(&text) == 0 || text.trim_start().starts_with('<') {
            return Err(format!("{filename} is not a filter list"));
        }
        Ok((Some(text), etag))
    }
}

fn count_valid_lines(text: &str) -> u64 {
    text.lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('!') && !t.starts_with('[')
        })
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosmetic_bootstrap_has_a_single_data_placeholder_in_code() {
        // `replacen(.., 1)` swaps the first match, so a mention in a comment would leave the real
        // `var D = __DATA__;` unreplaced and the script would throw on every page.
        assert_eq!(COSMETIC_JS.matches("__DATA__").count(), 1);
        assert!(COSMETIC_JS.contains("var D = __DATA__;"));
    }

    fn js_resource(name: &str, content: &str) -> Resource {
        Resource {
            name: name.to_string(),
            aliases: Vec::new(),
            kind: ResourceType::Mime(MimeType::ApplicationJavascript),
            content: BASE64.encode(content),
            dependencies: Vec::new(),
            permission: Default::default(),
        }
    }

    fn shield_with(rules: &str, resources: Vec<Resource>) -> AdblockShield {
        let (mut engine, popup) = compile([rules]);
        engine.use_resources(resources);
        AdblockShield {
            disabled_sites: RefCell::new(HashSet::new()),
            engine: RefCell::new(engine),
            popup: RefCell::new(popup),
            pending: RefCell::new(None),
            waker: Waker(0),
            enabled: AtomicBool::new(true),
            total_blocked: AtomicU64::new(0),
            rule_count: AtomicU64::new(0),
        }
    }

    #[test]
    fn blocks_known_ad_networks_and_allows_content() {
        let shield = AdblockShield::new(true, Waker(0));
        let check = |url, source| shield.check(url, source, "script", "GET");
        assert_eq!(
            check(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                "https://example.com/"
            ),
            Verdict::Block
        );
        assert_eq!(
            check("https://cdn.popads.net/pop.js", "https://news.example.org/article"),
            Verdict::Block
        );
        assert_eq!(
            check("https://example.com/app.js", "https://example.com/"),
            Verdict::Allow
        );
        assert!(shield.total_blocked() >= 2);
    }

    #[test]
    fn blocks_ad_iframes_but_not_the_page_itself() {
        let shield = AdblockShield::new(true, Waker(0));
        let ad = "https://ads.doubleclick.net/frame.html";
        assert_eq!(
            shield.check(ad, "https://example.com/", "document", "GET"),
            Verdict::Block
        );
        // Top-level navigation to the same URL is never blocked.
        assert_eq!(shield.check(ad, ad, "document", "GET"), Verdict::Allow);
    }

    #[test]
    fn redirect_rules_answer_with_the_surrogate() {
        let shield = shield_with(
            "||ads.example.net/lib.js$script,redirect=noop.js\n||ads.example.net/plain.js$script",
            vec![js_resource("noop.js", "(function(){})();")],
        );
        let check = |url| shield.check(url, "https://site.example/", "script", "GET");
        assert_eq!(
            check("https://ads.example.net/lib.js"),
            Verdict::Redirect {
                mime: "application/javascript".into(),
                body: b"(function(){})();".to_vec(),
            }
        );
        assert_eq!(check("https://ads.example.net/plain.js"), Verdict::Block);
    }

    #[test]
    fn popup_rules_are_split_out_of_the_main_list() {
        let split = |l| split_popup_rule(l);
        assert_eq!(split("||a.example^"), None);
        assert_eq!(split("##.popup"), None);
        assert_eq!(
            split("||a.example^$popunder"),
            Some((None, Some("||a.example^$document".into())))
        );
        assert_eq!(
            split("||a.example^$popup,third-party"),
            Some((None, Some("||a.example^$document,third-party".into())))
        );
        assert_eq!(
            split("||a.example^$script,~popup"),
            Some((Some("||a.example^$script".into()), None))
        );
        assert_eq!(
            split("||a.example^$popup,script"),
            Some((
                Some("||a.example^$script".into()),
                Some("||a.example^$document".into())
            ))
        );
        assert_eq!(
            split("@@||a.example^$popup,domain=b.example"),
            Some((None, Some("@@||a.example^$document,domain=b.example".into())))
        );
        // Options that would change the meaning are never approximated.
        assert_eq!(split("*$popup,denyallow=good.example,domain=b.example"), Some((None, None)));
    }

    #[test]
    fn popup_rules_block_popups_and_keep_exceptions_isolated() {
        let shield = shield_with(
            "||ad.example^$popup,third-party\n||scam.example^$popup\n@@||scam.example^$popup,domain=trusted.example\n\
             ||both.example^$script,~popup\n@@||ad.example/lib.js$script",
            Vec::new(),
        );
        let page = "https://site.example/watch";
        assert!(shield.check_popup("https://ad.example/p", &[page]));
        // An unrelated script exception must not whitelist the popup.
        assert!(shield.check_popup("https://ad.example/lib.js", &[page]));
        // Either the top page or the frame can make the rule apply; exceptions win.
        assert!(shield.check_popup("https://scam.example/", &[page]));
        assert!(!shield.check_popup("https://scam.example/", &["https://trusted.example/"]));
        assert!(!shield.check_popup("https://fine.example/", &[page]));
        // `~popup` rules survive in the main engine instead of being dropped.
        assert_eq!(
            shield.check("https://both.example/x.js", page, "script", "GET"),
            Verdict::Block
        );
    }

    #[test]
    fn sandbox_directives_are_parsed() {
        assert_eq!(
            parse_sandbox("sandbox allow-forms allow-same-origin allow-scripts"),
            Some(SandboxPolicy { no_popups: true, no_top_nav: true })
        );
        assert_eq!(
            parse_sandbox("default-src 'self'; sandbox allow-popups allow-top-navigation-by-user-activation"),
            Some(SandboxPolicy { no_popups: false, no_top_nav: false })
        );
        // Several policies combine: the strictest wins.
        assert_eq!(
            parse_sandbox("sandbox allow-popups allow-top-navigation,sandbox"),
            Some(SandboxPolicy { no_popups: true, no_top_nav: true })
        );
        assert_eq!(parse_sandbox("default-src 'self'"), None);

        let shield = shield_with(
            "||player.example^$csp=sandbox allow-forms allow-same-origin allow-scripts",
            Vec::new(),
        );
        assert_eq!(
            shield.sandbox_policy("https://player.example/embed", "https://site.example/", true),
            Some(SandboxPolicy { no_popups: true, no_top_nav: true })
        );
        assert_eq!(
            shield.sandbox_policy("https://other.example/embed", "https://site.example/", true),
            None
        );
    }

    #[test]
    fn trusted_sites_skip_every_check() {
        let shield = shield_with("||redir.example^$popup\n||ads.example^", Vec::new());
        let page = "https://sub.stream.example/ep1";
        assert!(shield.check_popup("https://redir.example/", &[page]));
        assert_eq!(shield.check_navigation("https://redir.example/", page), RedirectHit::Strict);
        shield.set_disabled_sites(["stream.example".to_string()]);
        assert!(shield.site_disabled(page));
        assert!(!shield.site_disabled("https://notstream.example/"));
        assert!(!shield.check_popup("https://redir.example/", &[page]));
        assert_eq!(shield.check_navigation("https://redir.example/", page), RedirectHit::None);
        assert_eq!(
            shield.check("https://ads.example/x.js", page, "script", "GET"),
            Verdict::Allow
        );
    }

    #[test]
    fn frames_get_their_own_cosmetic_script() {
        let shield = shield_with("player.example##.overlay", Vec::new());
        let top = shield.cosmetic_page("https://player.example/embed", false).unwrap();
        let frame = shield.cosmetic_page("https://player.example/embed", true).unwrap();
        assert!(top.script.contains("\"f\":false"), "{}", top.script);
        assert!(frame.script.contains("\"f\":true") && frame.script.contains("\"g\":true"));
        // A frame with nothing to hide or run gets no script at all.
        assert!(shield.cosmetic_page("https://quiet.example/", true).is_none());
    }

    #[test]
    fn redirect_checks_are_cross_site_and_domain_level() {
        let shield = shield_with(
            "||redir.example^$popup\n||adnet.example^\n/banner/*\n",
            Vec::new(),
        );
        let origin = "https://stream.example/ep1";
        assert_eq!(shield.check_navigation("https://redir.example/go", origin), RedirectHit::Strict);
        assert_eq!(shield.check_navigation("https://adnet.example/c?x=1", origin), RedirectHit::Loose);
        // Path patterns never match a real page, and same-site moves are never flagged.
        assert_eq!(shield.check_navigation("https://news.example/banner/x", origin), RedirectHit::None);
        assert_eq!(shield.check_navigation("https://www.stream.example/", origin), RedirectHit::None);
        assert_eq!(shield.check_navigation("https://redir.example/go", "terse://newtab"), RedirectHit::None);
    }

    #[test]
    fn strips_tracking_params_from_navigations() {
        let shield = shield_with("*$removeparam=fbclid", Vec::new());
        assert_eq!(
            shield.strip_tracking_params("https://site.example/a?x=1&fbclid=abc").as_deref(),
            Some("https://site.example/a?x=1")
        );
        assert_eq!(shield.strip_tracking_params("https://site.example/a?x=1"), None);
    }

    #[test]
    fn cosmetic_page_carries_hide_rules_scriptlets_and_generic_stage() {
        let shield = shield_with(
            "site.example##.banner\n##.sponsored\nsite.example##+js(set-constant, adsOn, false)\n\
             site.example##.card:has-text(Promoted)",
            vec![js_resource(
                "set-constant.js",
                "function setConstant(a, b) { window[a] = b; }",
            )],
        );
        let page = shield.cosmetic_page("https://site.example/news", false).unwrap();
        assert!(page.script.contains("\".banner\""), "{}", page.script);
        assert!(page.script.contains("setConstant(\"adsOn\", \"false\")"), "{}", page.script);
        assert!(page.script.contains("has-text"), "{}", page.script);
        assert!(page.script.contains("scriptletGlobals"));
        let hidden = shield.generic_selectors(
            &["sponsored".to_string(), "unrelated".to_string()],
            &[],
            &page.exceptions,
        );
        assert_eq!(hidden, vec![".sponsored".to_string()]);
        // Internal pages never get cosmetic filtering.
        assert!(shield.cosmetic_page("about:blank", false).is_none());
    }

    #[test]
    fn builtin_resources_drive_noop_redirects_and_merge_cleanly() {
        let resources = builtin_resources();
        let shield = shield_with(
            "||ads.example.net/tracker.js$script,redirect=noopjs\n\
             ||ads.example.net/pixel.gif$image,redirect=1x1.gif\n\
             ||ads.example.net/frame.html$subdocument,redirect=noopframe",
            resources,
        );
        assert!(matches!(
            shield.check("https://ads.example.net/tracker.js", "https://site.example/", "script", "GET"),
            Verdict::Redirect { ref mime, .. } if mime == "application/javascript"
        ));
        assert!(matches!(
            shield.check("https://ads.example.net/pixel.gif", "https://site.example/", "image", "GET"),
            Verdict::Redirect { ref mime, .. } if mime == "image/gif"
        ));
        assert!(matches!(
            shield.check("https://ads.example.net/frame.html", "https://site.example/", "subdocument", "GET"),
            Verdict::Redirect { ref mime, .. } if mime == "text/html"
        ));

        // Cached resources take precedence over built-in fallbacks with matching names.
        let custom = vec![js_resource("noop.js", "/* custom */")];
        let merged = merge_resources(custom, builtin_resources());
        let custom_noop = merged.iter().find(|r| r.name == "noop.js").unwrap();
        assert_eq!(BASE64.decode(&custom_noop.content).unwrap(), b"/* custom */");
        assert!(merged.iter().any(|r| r.name == "1x1.gif"));
    }

    #[test]
    fn parses_redirect_data_uris() {
        assert_eq!(
            parse_data_uri("data:image/gif;base64,R0lGODlhAQABAAAAACw="),
            Some(("image/gif".to_string(), BASE64.decode("R0lGODlhAQABAAAAACw=").unwrap()))
        );
        assert_eq!(parse_data_uri("https://x/y"), None);
    }
}
