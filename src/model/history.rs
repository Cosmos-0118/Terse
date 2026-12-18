//! Browsing history: every page visited, oldest first, persisted between runs.

use std::time::{SystemTime, UNIX_EPOCH};
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::storage::{load_json, save_json, save_json_in_background};

/// Oldest entries are dropped beyond this many.
pub const MAX_ENTRIES: usize = 5000;
/// A reload (or redirect back) of the same URL within this many seconds is one visit.
const MERGE_SECS: u64 = 30;
/// Cap persisted direct-typed URL counters.
const MAX_TYPED_URLS: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    /// Empty until the page reports a title.
    pub title: String,
    /// Unix time of the visit, in seconds.
    pub time: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub entries: Vec<HistoryEntry>,
    /// Counts of URLs directly navigated to from the address bar (frecency boost).
    #[serde(default)]
    pub typed_counts: HashMap<String, u32>,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl History {
    pub fn load() -> Self {
        load_json("history.json")
    }

    pub fn save(&self) {
        save_json("history.json", self);
    }

    /// [`Self::save`] on a blocking worker (see [`save_json_in_background`]).
    pub fn save_in_background(&self, rt: &tokio::runtime::Handle) {
        save_json_in_background(rt, "history.json", self, false);
    }

    /// Notes a visit to a web page; other schemes (`terse://`, `about:`) are never recorded.
    /// Returns true if the list changed.
    pub fn record(&mut self, url: &str, now: u64) -> bool {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return false;
        }
        if let Some(last) = self.entries.last()
            && last.url == url
            && now.saturating_sub(last.time) <= MERGE_SECS
        {
            return false;
        }
        self.entries.push(HistoryEntry {
            url: url.to_string(),
            title: String::new(),
            time: now,
        });
        if self.entries.len() > MAX_ENTRIES {
            let extra = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..extra);
        }
        true
    }

    /// Titles arrive after the visit is recorded: fill in the latest entry for `url`.
    pub fn set_title(&mut self, url: &str, title: &str) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        match self.entries.iter_mut().rev().find(|e| e.url == url) {
            Some(e) if e.title != title => {
                e.title = title.to_string();
                true
            }
            _ => false,
        }
    }

    /// Removes one visit.
    pub fn remove(&mut self, url: &str, time: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| !(e.time == time && e.url == url));
        self.entries.len() != before
    }

    /// Removes every visit and typed-count entry for `url` (used by Shift+Delete in the omnibox).
    pub fn remove_url(&mut self, url: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.url != url);
        let removed_typed = self.typed_counts.remove(url).is_some();
        self.entries.len() != before || removed_typed
    }

    /// Boosts a URL that the user directly typed or picked in the address bar.
    pub fn record_typed(&mut self, url: &str) {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        let count = self.typed_counts.entry(url.to_string()).or_insert(0);
        *count = count.saturating_add(1);
        if self.typed_counts.len() > MAX_TYPED_URLS {
            if let Some(min_key) = self
                .typed_counts
                .iter()
                .min_by_key(|(_, v)| **v)
                .map(|(k, _)| k.clone())
            {
                self.typed_counts.remove(&min_key);
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.typed_counts.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_web_pages_only_and_merges_quick_repeats() {
        let mut h = History::default();
        assert!(!h.record("terse://settings", 10));
        assert!(!h.record("about:blank", 10));
        assert!(h.record("https://a.example/", 100));
        assert!(!h.record("https://a.example/", 110), "reload within 30s");
        assert!(h.record("https://a.example/", 200), "a later visit counts");
        assert!(h.record("https://b.example/", 201));
        assert_eq!(h.entries.len(), 3);
    }

    #[test]
    fn titles_and_removal() {
        let mut h = History::default();
        h.record("https://a.example/", 100);
        h.record("https://a.example/", 500);
        assert!(h.set_title("https://a.example/", " Example "));
        assert!(!h.set_title("https://a.example/", "Example"));
        assert_eq!(h.entries[0].title, "");
        assert_eq!(h.entries[1].title, "Example");
        assert!(h.remove("https://a.example/", 500));
        assert!(!h.remove("https://a.example/", 500));
        h.clear();
        assert!(h.entries.is_empty());
    }

    #[test]
    fn caps_the_list() {
        let mut h = History::default();
        for i in 0..(MAX_ENTRIES as u64 + 10) {
            h.record(&format!("https://a.example/{i}"), i * 100);
        }
        assert_eq!(h.entries.len(), MAX_ENTRIES);
        assert_eq!(h.entries[0].url, "https://a.example/10");
    }
}
