//! Bookmarks store (`bookmarks.json`), with optional flat named folders.

use serde::{Deserialize, Serialize};

use super::omnibox::host_of;
use super::storage::{load_json, save_json_explicit, save_json_in_background};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Bookmark {
    pub id: u64,
    pub title: String,
    pub url: String,
    /// Optional folder name (`None` = Bookmarks Bar root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Bookmarks {
    pub next_id: u64,
    /// Named folders (kept even when empty so newly created folders stay visible).
    pub folders: Vec<String>,
    pub items: Vec<Bookmark>,
}

/// Normalise a URL for bookmark deduplication (trims a lone trailing slash on bare origins).
fn url_key(url: &str) -> &str {
    let trimmed = url.trim();
    if let Some(rest) = trimmed.strip_suffix('/')
        && let Some(idx) = rest.find("://")
        && !rest[idx + 3..].contains('/')
    {
        return rest;
    }
    trimmed
}

impl Bookmarks {
    pub fn load() -> Self {
        let mut store: Self = load_json("bookmarks.json");
        store.repair();
        store
    }

    pub fn save(&self) {
        save_json_explicit("bookmarks.json", self);
    }

    /// [`Self::save`] on a blocking worker (see [`save_json_in_background`]).
    pub fn save_in_background(&self, rt: &tokio::runtime::Handle) {
        save_json_in_background(rt, "bookmarks.json", self, true);
    }

    fn repair(&mut self) {
        let mut max_id = 0u64;
        for item in &mut self.items {
            max_id = max_id.max(item.id);
        }
        if self.next_id <= max_id {
            self.next_id = max_id + 1;
        }
        if self.next_id == 0 {
            self.next_id = 1;
        }
        // Assign ids to any hand-edited entries missing one, and register their folders.
        for i in 0..self.items.len() {
            if self.items[i].id == 0 {
                self.items[i].id = self.next_id;
                self.next_id += 1;
            }
            if let Some(folder) = self.items[i].folder.clone() {
                let name = folder.trim().to_string();
                if name.is_empty() {
                    self.items[i].folder = None;
                } else {
                    self.items[i].folder = Some(name.clone());
                    if !self.folders.iter().any(|f| f.eq_ignore_ascii_case(&name)) {
                        self.folders.push(name);
                    }
                }
            }
        }
    }

    fn alloc_id(&mut self) -> u64 {
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn find_by_url(&self, url: &str) -> Option<&Bookmark> {
        let key = url_key(url);
        self.items.iter().find(|b| url_key(&b.url) == key)
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.find_by_url(url).is_some()
    }

    pub fn get(&self, id: u64) -> Option<&Bookmark> {
        self.items.iter().find(|b| b.id == id)
    }

    /// Add `url` if not bookmarked, or remove it if already bookmarked.
    /// Returns `true` when added, `false` when removed.
    pub fn toggle(
        &mut self,
        url: &str,
        title: &str,
        favicon_url: Option<String>,
        now: u64,
    ) -> bool {
        let key = url_key(url);
        if let Some(pos) = self.items.iter().position(|b| url_key(&b.url) == key) {
            self.items.remove(pos);
            return false;
        }
        self.add(url, title, None, favicon_url, now);
        true
    }

    pub fn add(
        &mut self,
        url: &str,
        title: &str,
        folder: Option<String>,
        favicon_url: Option<String>,
        now: u64,
    ) -> u64 {
        let clean_title = title.trim();
        let display_title = if clean_title.is_empty() {
            host_of(url).unwrap_or_else(|| url.to_string())
        } else {
            clean_title.to_string()
        };
        let folder = folder
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        if let Some(ref f) = folder {
            self.add_folder(f);
        }
        let id = self.alloc_id();
        self.items.push(Bookmark {
            id,
            title: display_title,
            url: url.trim().to_string(),
            folder,
            favicon_url,
            created_at: now,
        });
        id
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|b| b.id != id);
        self.items.len() != before
    }

    pub fn rename(&mut self, id: u64, title: &str) -> bool {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(item) = self.items.iter_mut().find(|b| b.id == id) else {
            return false;
        };
        if item.title == trimmed {
            return false;
        }
        item.title = trimmed.to_string();
        true
    }

    pub fn set_folder(&mut self, id: u64, folder: Option<String>) -> bool {
        let folder = folder
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty());
        if let Some(ref f) = folder {
            self.add_folder(f);
        }
        let Some(item) = self.items.iter_mut().find(|b| b.id == id) else {
            return false;
        };
        if item.folder == folder {
            return false;
        }
        item.folder = folder;
        true
    }

    pub fn add_folder(&mut self, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 48 {
            return false;
        }
        if self.folders.iter().any(|f| f.eq_ignore_ascii_case(trimmed)) {
            return false;
        }
        self.folders.push(trimmed.to_string());
        true
    }

    /// Remove a folder and move any bookmarks inside it back to the Bookmarks Bar root.
    pub fn remove_folder(&mut self, name: &str) -> bool {
        let before = self.folders.len();
        self.folders.retain(|f| !f.eq_ignore_ascii_case(name));
        for item in &mut self.items {
            if item
                .folder
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case(name))
            {
                item.folder = None;
            }
        }
        self.folders.len() != before
    }

    pub fn root_items(&self) -> impl Iterator<Item = &Bookmark> {
        self.items.iter().filter(|b| b.folder.is_none())
    }

    pub fn folder_items<'a>(&'a self, folder: &'a str) -> impl Iterator<Item = &'a Bookmark> {
        self.items.iter().filter(move |b| {
            b.folder
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case(folder))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_and_deduplicates_origin_slash() {
        let mut bm = Bookmarks::default();
        assert!(bm.toggle("https://example.com/", "Example", None, 100));
        assert!(bm.is_bookmarked("https://example.com"));
        assert!(bm.is_bookmarked("https://example.com/"));
        assert!(!bm.toggle("https://example.com", "Example", None, 101));
        assert!(!bm.is_bookmarked("https://example.com/"));
    }

    #[test]
    fn manages_folders_without_losing_bookmarks() {
        let mut bm = Bookmarks::default();
        assert!(bm.add_folder("Work"));
        assert!(!bm.add_folder("work"));
        let id = bm.add("https://rust-lang.org", "Rust", Some("Work".into()), None, 10);
        assert_eq!(bm.folder_items("Work").count(), 1);
        assert_eq!(bm.root_items().count(), 0);

        assert!(bm.remove_folder("Work"));
        assert!(bm.folders.is_empty());
        assert_eq!(bm.root_items().count(), 1);
        assert_eq!(bm.get(id).unwrap().folder, None);
    }

    #[test]
    fn moves_bookmarks_between_folders() {
        let mut bm = Bookmarks::default();
        let id = bm.add("https://docs.rs", "", None, None, 1);
        assert_eq!(bm.get(id).unwrap().title, "docs.rs");
        assert!(bm.set_folder(id, Some("Docs".into())));
        assert_eq!(bm.folders, vec!["Docs".to_string()]);
        assert_eq!(bm.folder_items("Docs").count(), 1);
        assert!(bm.set_folder(id, None));
        assert_eq!(bm.root_items().count(), 1);
    }

    #[test]
    fn renames_bookmark_and_rejects_blank() {
        let mut bm = Bookmarks::default();
        let id = bm.add("https://docs.rs", "Docs", None, None, 1);
        assert!(!bm.rename(id, "   "));
        assert_eq!(bm.get(id).unwrap().title, "Docs");
        assert!(bm.rename(id, "  Rust Docs  "));
        assert_eq!(bm.get(id).unwrap().title, "Rust Docs");
        assert!(!bm.rename(id, "Rust Docs"));
    }
}
