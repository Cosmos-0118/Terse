//! Browsing history: every page visited, oldest first, persisted between runs.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::storage::{load_json, save_json};

/// Oldest entries are dropped beyond this many.
pub const MAX_ENTRIES: usize = 5000;
/// A reload (or redirect back) of the same URL within this many seconds is one visit.
const MERGE_SECS: u64 = 30;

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

    pub fn clear(&mut self) {
        self.entries.clear();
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
