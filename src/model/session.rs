//! Open tabs and frequently visited sites, persisted between runs.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::omnibox::{host_of, origin_of};
use super::storage::{load_json, save_json};

/// A frequently visited site shown on the New Tab page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopSite {
    pub url: String,
    pub title: String,
    pub favicon_url: Option<String>,
    pub visits: u32,
}

const MAX_TRACKED_SITES: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    pub favicon_url: Option<String>,
    #[serde(default)]
    pub pinned: bool,
}

/// Open tabs + frequently visited sites, persisted between runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    pub sites: HashMap<String, TopSite>,
    pub hidden_sites: Vec<String>,
}

impl Session {
    pub fn load() -> Self {
        load_json("session.json")
    }

    pub fn save(&self) {
        save_json("session.json", self);
    }

    pub fn record_visit(&mut self, url: &str) {
        let Some(host) = host_of(url) else { return };
        if self.hidden_sites.contains(&host) {
            return;
        }
        let site = self.sites.entry(host.clone()).or_insert_with(|| TopSite {
            url: origin_of(url),
            title: host.clone(),
            favicon_url: None,
            visits: 0,
        });
        site.visits = site.visits.saturating_add(1);

        if self.sites.len() > MAX_TRACKED_SITES
            && let Some(least) = self
                .sites
                .iter()
                .filter(|(h, _)| **h != host)
                .min_by_key(|(_, s)| s.visits)
                .map(|(h, _)| h.clone())
        {
            self.sites.remove(&least);
        }
    }

    pub fn update_site(&mut self, url: &str, title: Option<&str>, favicon: Option<&str>) {
        let Some(host) = host_of(url) else { return };
        if let Some(site) = self.sites.get_mut(&host) {
            if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
                site.title = short_site_title(t, &host);
            }
            if let Some(f) = favicon {
                site.favicon_url = Some(f.to_string());
            }
        }
    }

    pub fn hide_site(&mut self, host: &str) {
        self.sites.remove(host);
        if !self.hidden_sites.iter().any(|h| h == host) {
            self.hidden_sites.push(host.to_string());
        }
    }

    pub fn top_sites(&self, n: usize) -> Vec<(String, TopSite)> {
        let mut all: Vec<_> = self.sites.iter().collect();
        all.sort_by(|a, b| b.1.visits.cmp(&a.1.visits).then_with(|| a.0.cmp(b.0)));
        all.into_iter()
            .take(n)
            .map(|(h, s)| (h.clone(), s.clone()))
            .collect()
    }
}

/// "GitHub · Where software is built" -> "GitHub". Falls back to the host.
fn short_site_title(title: &str, host: &str) -> String {
    let first = title.split([' ', '\u{00a0}']).collect::<Vec<_>>().join(" ");
    let cut = first
        .split(" - ")
        .next()
        .and_then(|s| s.split(" | ").next())
        .and_then(|s| s.split(" · ").next())
        .and_then(|s| s.split(" — ").next())
        .unwrap_or(&first)
        .trim()
        .to_string();
    if cut.is_empty() || cut.chars().count() > 28 {
        host.to_string()
    } else {
        cut
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_and_hides_top_sites() {
        let mut s = Session::default();
        s.record_visit("https://www.github.com/rust-lang");
        s.record_visit("https://github.com/");
        s.record_visit("https://example.com/");
        s.update_site("https://github.com/", Some("GitHub · Build software"), None);
        let top = s.top_sites(8);
        assert_eq!(top[0].0, "github.com");
        assert_eq!(top[0].1.visits, 2);
        assert_eq!(top[0].1.title, "GitHub");

        s.hide_site("github.com");
        s.record_visit("https://github.com/");
        assert!(s.top_sites(8).iter().all(|(h, _)| h != "github.com"));
    }
}
