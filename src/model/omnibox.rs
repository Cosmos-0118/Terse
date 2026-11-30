//! Address bar input handling: decide whether text is a URL or a search, and format URLs for display.

use super::autocomplete::find_bang_by_tag;
use super::settings::SearchEngine;
use super::tab::{
    BLOCKED_URL, BOOKMARKS_URL, CUSTOMIZE_URL, DIAGNOSTICS_URL, DOWNLOADS_URL, EDITOR_URL, HISTORY_URL,
    INCOGNITO_URL, NEW_TAB_URL, PRIVACY_URL, SETTINGS_URL,
};

/// Turn whatever the user typed into a URL to load.
pub fn resolve_input(raw: &str, engine: SearchEngine) -> Option<String> {
    let q = raw.trim();
    if q.is_empty() {
        return None;
    }
    let lower = q.to_ascii_lowercase();
    match lower.as_str() {
        "terse://settings" | "about:settings" | "chrome://settings" | "edge://settings" => {
            return Some(SETTINGS_URL.to_string());
        }
        "terse://history" | "about:history" | "chrome://history" | "edge://history" => {
            return Some(HISTORY_URL.to_string());
        }
        "terse://downloads" | "about:downloads" | "chrome://downloads" | "edge://downloads" => {
            return Some(DOWNLOADS_URL.to_string());
        }
        "terse://settings/privacy" | "chrome://settings/privacy" | "edge://settings/privacy" | "terse://adblock"
        | "about:adblock" => {
            return Some(PRIVACY_URL.to_string());
        }
        "terse://settings/blocked" | "terse://blocked" => {
            return Some(BLOCKED_URL.to_string());
        }
        "terse://settings/diagnostics" | "terse://diagnostics" | "about:diagnostics" => {
            return Some(DIAGNOSTICS_URL.to_string());
        }
        "terse://newtab" | "about:newtab" | "chrome://newtab" => {
            return Some(NEW_TAB_URL.to_string());
        }
        "terse://bookmarks" | "about:bookmarks" | "chrome://bookmarks" | "edge://bookmarks" => {
            return Some(BOOKMARKS_URL.to_string());
        }
        "terse://incognito" | "about:incognito" => {
            return Some(INCOGNITO_URL.to_string());
        }
        "terse://settings/customize" | "terse://customize" => {
            return Some(CUSTOMIZE_URL.to_string());
        }
        "terse://editor" => {
            return Some(EDITOR_URL.to_string());
        }
        _ => {}
    }
    if q.starts_with('!') {
        let mut parts = q.splitn(2, char::is_whitespace);
        let head = parts.next().unwrap_or("");
        if let Some(bang) = find_bang_by_tag(head) {
            return Some(bang.search_url(parts.next().unwrap_or("")));
        }
    }
    if looks_like_url(q) {
        Some(normalize_url(q))
    } else {
        Some(engine.search_url(q))
    }
}

pub fn looks_like_url(input: &str) -> bool {
    let s = input.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if [
        "http://",
        "https://",
        "file://",
        "about:",
        "data:",
        "view-source:",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
    {
        return true;
    }
    if lower.starts_with("localhost") {
        return true;
    }

    // host[:port][/path] — host must have a dot (or be an IP) and a plausible TLD.
    let host_port = lower.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.rsplit_once(':').map_or(host_port, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            host_port
        }
    });
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    let Some((name, tld)) = host.rsplit_once('.') else {
        return false;
    };
    !name.is_empty()
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

pub fn normalize_url(input: &str) -> String {
    let s = input.trim();
    let lower = s.to_ascii_lowercase();
    if lower.contains("://")
        || lower.starts_with("about:")
        || lower.starts_with("data:")
        || lower.starts_with("view-source:")
    {
        s.to_string()
    } else if lower.starts_with("localhost") || lower.starts_with("127.") || is_onion_input(&lower) {
        format!("http://{s}")
    } else {
        format!("https://{s}")
    }
}

fn is_onion_input(lower: &str) -> bool {
    let host_port = lower.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.rsplit_once(':').map_or(host_port, |(h, p)| {
        if p.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            host_port
        }
    });
    host.ends_with(".onion") && host.len() > ".onion".len()
}

/// Chrome-style compact URL for the unfocused address bar: no scheme, no `www.`, no trailing `/`.
pub fn display_url(url: &str) -> String {
    match url {
        "" | NEW_TAB_URL => return String::new(),
        _ => {}
    }
    let mut s = url;
    for p in ["https://", "http://"] {
        if let Some(rest) = s.strip_prefix(p) {
            s = rest;
            break;
        }
    }
    let s = s.strip_prefix("www.").unwrap_or(s);
    let s = if s.matches('/').count() == 1 {
        s.trim_end_matches('/')
    } else {
        s
    };
    s.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Secure,
    Onion,
    Insecure,
    Internal,
}

pub fn security_of(url: &str) -> Security {
    if (url.starts_with("http://") || url.starts_with("https://"))
        && host_of(url).is_some_and(|h| h.ends_with(".onion"))
    {
        Security::Onion
    } else if url.starts_with("https://") {
        Security::Secure
    } else if url.starts_with("http://") {
        Security::Insecure
    } else {
        Security::Internal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_urls_vs_searches() {
        assert!(looks_like_url("github.com"));
        assert!(looks_like_url("docs.rs/egui/latest"));
        assert!(looks_like_url("localhost:3000"));
        assert!(looks_like_url("192.168.1.1"));
        assert!(looks_like_url("https://example.com"));
        assert!(!looks_like_url("rust async programming"));
        assert!(!looks_like_url("what is 3.14"));
        assert!(!looks_like_url("node"));
        assert!(!looks_like_url("v1.2"));
    }

    #[test]
    fn resolves_input() {
        let e = SearchEngine::DuckDuckGo;
        assert_eq!(
            resolve_input("github.com", e).unwrap(),
            "https://github.com"
        );
        assert_eq!(
            resolve_input("localhost:3000", e).unwrap(),
            "http://localhost:3000"
        );
        assert_eq!(
            resolve_input("rust egui", e).unwrap(),
            "https://duckduckgo.com/?q=rust%20egui"
        );
        assert_eq!(resolve_input("about:settings", e).unwrap(), SETTINGS_URL);
        assert_eq!(resolve_input("terse://downloads", e).unwrap(), DOWNLOADS_URL);
        assert!(resolve_input("   ", e).is_none());
    }

    #[test]
    fn resolves_bangs() {
        let e = SearchEngine::DuckDuckGo;
        assert_eq!(
            resolve_input("!g rust lang", e).unwrap(),
            "https://www.google.com/search?q=rust%20lang"
        );
        assert_eq!(resolve_input("!g", e).unwrap(), "https://google.com");
        assert_eq!(
            resolve_input("!notabang foo", e).unwrap(),
            "https://duckduckgo.com/?q=%21notabang%20foo"
        );
    }
    #[test]
    fn formats_display_urls() {
        assert_eq!(display_url("https://www.github.com/"), "github.com");
        assert_eq!(
            display_url("https://github.com/rust-lang/rust"),
            "github.com/rust-lang/rust"
        );
        assert_eq!(display_url(NEW_TAB_URL), "");
    }

    #[test]
    fn handles_onion_and_incognito_urls() {
        assert_eq!(
            resolve_input("terse://incognito", SearchEngine::Google).as_deref(),
            Some(INCOGNITO_URL)
        );
        let onion = "duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad.onion";
        assert_eq!(
            resolve_input(onion, SearchEngine::Google).as_deref(),
            Some("http://duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad.onion")
        );
        assert_eq!(
            security_of("http://duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad.onion/"),
            Security::Onion
        );
    }
}

/// Host without a leading `www.`.
pub fn host_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Some(host.trim_start_matches("www.").to_string())
}

/// Scheme + host + port, e.g. `https://example.com`.
pub fn origin_of(url: &str) -> String {
    url::Url::parse(url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|_| url.to_string())
}
