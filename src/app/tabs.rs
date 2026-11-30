//! Tab management: open, select, close, move, cycle and navigate.

use crate::model::session::SavedTab;
use crate::model::tab::{
    CUSTOMIZE_URL, DIAGNOSTICS_URL, NEW_TAB_URL, PRIVACY_URL, Page, SETTINGS_URL, Tab,
};

use super::TerseApp;

const MAX_CLOSED_TABS: usize = 25;

impl TerseApp {
    pub(super) fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(super) fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub(super) fn active_index(&self) -> usize {
        self.index_of(self.active).unwrap_or(0)
    }

    pub(super) fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Insert a tab at `index`, select it, and start loading it.
    pub(super) fn open_tab(&mut self, url: &str, index: usize) -> u64 {
        let id = self.alloc_id();
        let tab = Tab::new(id, url);
        self.tabs.insert(index.min(self.tabs.len()), tab);
        self.select(id);
        if Page::of(url) == Page::NewTab {
            self.begin_edit();
        }
        self.session_dirty = true;
        id
    }

    /// A page opened a window; its web view already exists (hosted by the engine), so the
    /// tab only needs to appear next to its opener.
    pub(super) fn open_popup_tab(&mut self, id: u64, opener: u64, url: &str) {
        let mut tab = Tab::new(id, url);
        tab.popup = true;
        tab.loading = true;
        tab.load.start();
        let at = self.index_of(opener).map_or(self.tabs.len(), |i| i + 1);
        self.tabs.insert(at, tab);
        self.select(id);
        self.session_dirty = true;
    }

    pub(super) fn select(&mut self, id: u64) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        self.active = id;
        self.session_dirty = true;
        if tab.page() == Page::Web {
            if !self.webview.has(id) {
                let url = tab.url.clone();
                if let Some(t) = self.tab_mut(id) {
                    t.loading = true;
                    t.load.start();
                }
                self.webview.navigate(id, &url);
            }
            if !self.omni.editing {
                self.webview.focus(id);
            }
        }
    }

    pub(super) fn close_tab(&mut self, id: u64) {
        let Some(idx) = self.index_of(id) else { return };
        let tab = self.tabs.remove(idx);
        self.webview.close(id);
        if tab.page() == Page::Web {
            self.closed.push(SavedTab {
                url: tab.url,
                title: tab.title,
                favicon_url: tab.favicon_url,
            });
            if self.closed.len() > MAX_CLOSED_TABS {
                self.closed.remove(0);
            }
        }
        self.session_dirty = true;

        if self.tabs.is_empty() {
            self.open_tab(NEW_TAB_URL, 0);
        } else if self.active == id {
            // Like Chrome: activate the tab to the right, else the one to the left.
            let next = self.tabs[idx.min(self.tabs.len() - 1)].id;
            self.select(next);
        }
    }

    pub(super) fn move_tab(&mut self, id: u64, to: usize) {
        if let Some(from) = self.index_of(id) {
            let tab = self.tabs.remove(from);
            self.tabs.insert(to.min(self.tabs.len()), tab);
            self.session_dirty = true;
        }
    }

    pub(super) fn cycle_tab(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        if n > 1 {
            let idx = (self.active_index() as isize + delta).rem_euclid(n) as usize;
            self.select(self.tabs[idx].id);
        }
    }

    /// Load `url` in the active tab (web page or internal page).
    pub(super) fn navigate_active(&mut self, url: String) {
        // Deep links: Settings, opened on one section.
        let url = if url == PRIVACY_URL || url == DIAGNOSTICS_URL || url == CUSTOMIZE_URL {
            self.settings_ui.deep_link(&url);
            SETTINGS_URL.to_string()
        } else {
            url
        };
        let id = self.active;
        let page = Page::of(&url);
        let Some(tab) = self.tab_mut(id) else { return };
        tab.url = url.clone();
        tab.blocked = 0;
        tab.favicon_url = None;
        if page == Page::Web {
            tab.loading = true;
            tab.load.start();
            tab.title = tab.fallback_title();
            self.init_error = None;
            self.webview.navigate(id, &url);
            self.webview.focus(id);
        } else {
            *tab = Tab::new(id, &url);
            self.webview.close(id);
        }
        self.session_dirty = true;
    }

    /// Show an internal page (settings, history, ...): reuse its tab if it is already open.
    pub(super) fn open_internal(&mut self, url: &str) {
        let page = Page::of(url);
        match self.tabs.iter().find(|t| t.page() == page) {
            Some(t) => self.select(t.id),
            None => {
                let at = self.active_index() + 1;
                self.open_tab(url, at);
            }
        }
    }

    pub(super) fn open_settings(&mut self) {
        self.open_internal(SETTINGS_URL);
    }

    /// The address bar lost focus: a pending "add shortcut" entry is abandoned.
    pub fn cancel_shortcut_entry(&mut self) {
        self.adding_shortcut = false;
    }

    /// Ask the shell to start editing the address bar, seeded with the page URL.
    pub(super) fn begin_edit(&mut self) {
        let seed = match self.tabs.iter().find(|t| t.id == self.active) {
            Some(t) if t.page() == Page::Web => t.url.clone(),
            _ => String::new(),
        };
        self.omni.begin = Some(seed);
    }
}
