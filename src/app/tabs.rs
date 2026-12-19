//! Tab management: open, select, close, move, cycle and navigate.

use crate::model::session::SavedTab;
use crate::model::tab::{
    BLOCKED_URL, CUSTOMIZE_URL, DIAGNOSTICS_URL, NEW_TAB_URL, PRIVACY_URL, Page, SETTINGS_URL, Tab,
};

use super::TerseApp;

const MAX_CLOSED_TABS: usize = 25;

/// The tab to activate after the active tab at `idx` was removed from `tabs` (non-empty):
/// its opener if still open, else, like Chrome, the tab to the right, else the one to the left.
fn next_active_after_close(tabs: &[Tab], idx: usize, opener: Option<u64>) -> u64 {
    opener
        .filter(|&op| tabs.iter().any(|t| t.id == op))
        .unwrap_or_else(|| tabs[idx.min(tabs.len() - 1)].id)
}

/// Whether a closed tab goes on the Ctrl+Shift+T list.
fn records_closed(record_closed: bool, incognito: bool, page: Page) -> bool {
    record_closed && !incognito && page == Page::Web
}

/// The user left tab `id` by hand: closing it no longer returns to its opener.
fn forget_opener(tabs: &mut [Tab], id: u64) {
    if let Some(t) = tabs.iter_mut().find(|t| t.id == id) {
        t.opener = None;
    }
}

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

    pub(super) fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Insert a tab at `index`, select it, and start loading it.
    pub(super) fn open_tab(&mut self, url: &str, index: usize) -> u64 {
        let id = self.alloc_id();
        self.insert_tab(Tab::new(id, url), index)
    }

    /// Insert a prepared tab at `index` (after any pinned tabs), select it, and start loading it.
    /// Whatever the tab carries (title, video position) is in place before its page loads.
    fn insert_tab(&mut self, tab: Tab, index: usize) -> u64 {
        let id = tab.id;
        let new_tab_page = tab.page() == Page::NewTab;
        let at = index.max(self.pinned_count()).min(self.tabs.len());
        self.tabs.insert(at, tab);
        self.select(id);
        if new_tab_page {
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
        tab.opener = Some(opener);
        tab.loading = true;
        tab.load.start();
        let at = self
            .index_of(opener)
            .map_or(self.tabs.len(), |i| i + 1)
            .max(self.pinned_count())
            .min(self.tabs.len());
        self.tabs.insert(at, tab);
        self.select(id);
        self.session_dirty = true;
    }

    /// Moving to tab `to`: park the address-bar text of the tab being left and bring back the
    /// one `to` was left with, or stop editing if it has none.
    fn carry_omni_draft(&mut self, to: u64) {
        self.stash_omni_draft(None);
        match self.tabs.iter().find(|t| t.id == to).and_then(|t| t.draft.clone()) {
            Some(draft) => {
                self.omni.begin = Some(draft);
                self.omni.restore = true;
            }
            None if self.omni.editing => self.omni.end = true,
            None => {}
        }
    }

    pub(super) fn select(&mut self, id: u64) {
        if self.active != id && self.index_of(id).is_some() {
            self.carry_omni_draft(id);
            // Switching away by hand: the tab no longer returns to its opener when closed.
            forget_opener(&mut self.tabs, self.active);
        }
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        self.active = id;
        self.session_dirty = true;
        if tab.page() == Page::Web {
            if !self.webview.has(id) {
                let url = tab.url.clone();
                if tab.media_time > 0.0 {
                    self.webview.resume_media(id, &url, tab.media_time);
                }
                if let Some(t) = self.tab_mut(id) {
                    t.loading = true;
                    t.load.start();
                }
                self.webview.navigate(id, &url);
            }
            if !self.omni.editing || self.omni.end {
                self.webview.focus(id);
            }
        }
    }

    /// Close `id` unless it is pinned (protects pinned tabs from accidental Ctrl+W).
    pub(super) fn close_tab_guarded(&mut self, id: u64) {
        if self.tabs.iter().any(|t| t.id == id && t.pinned) {
            return;
        }
        self.close_tab(id);
    }

    pub(super) fn close_tab(&mut self, id: u64) {
        self.close_tab_inner(id, true);
    }

    /// Close a tab the page itself asked to close (or a window opened only to start a
    /// download): it never joins the recently-closed list.
    pub(super) fn close_tab_from_web(&mut self, id: u64) {
        self.close_tab_inner(id, false);
    }

    fn close_tab_inner(&mut self, id: u64, record_closed: bool) {
        let Some(idx) = self.index_of(id) else { return };
        let tab = self.tabs.remove(idx);
        self.webview.close(id);
        let opener = tab.opener;
        if records_closed(record_closed, self.incognito, tab.page()) {
            self.closed.push(SavedTab {
                url: tab.url,
                title: tab.title,
                favicon_url: tab.favicon_url,
                pinned: false,
                // Its fresh tab id on reopen keeps this position from reaching any other tab.
                media_time: tab.media_time,
            });
            if self.closed.len() > MAX_CLOSED_TABS {
                self.closed.remove(0);
            }
        }
        if !self.incognito {
            self.session_dirty = true;
        }

        if self.tabs.is_empty() {
            self.open_tab(NEW_TAB_URL, 0);
        } else if self.active == id {
            let next = next_active_after_close(&self.tabs, idx, opener);
            self.select(next);
        }
    }

    pub(super) fn close_other_tabs(&mut self, keep_id: u64) {
        let victims: Vec<u64> = self
            .tabs
            .iter()
            .filter(|t| t.id != keep_id && !t.pinned)
            .map(|t| t.id)
            .collect();
        for vid in victims {
            self.close_tab(vid);
        }
        if self.index_of(keep_id).is_some() {
            self.select(keep_id);
        }
    }

    pub(super) fn close_tabs_to_right(&mut self, id: u64) {
        let Some(idx) = self.index_of(id) else { return };
        let victims: Vec<u64> = self.tabs[idx + 1..]
            .iter()
            .filter(|t| !t.pinned)
            .map(|t| t.id)
            .collect();
        for vid in victims {
            self.close_tab(vid);
        }
    }

    pub(super) fn reopen_closed_tab(&mut self) {
        if self.incognito {
            return;
        }
        if let Some(saved) = self.closed.pop() {
            let at = self.active_index() + 1;
            // Build the tab with its old title, icon and video position before it is selected:
            // `select` hands the position to the engine under this tab's new id, and only for
            // this address, before the page starts loading.
            let mut tab = Tab::new(self.alloc_id(), &saved.url);
            if !saved.title.is_empty() {
                tab.title = saved.title;
            }
            tab.favicon_url = saved.favicon_url;
            if saved.media_time.is_finite() && saved.media_time > 0.0 {
                tab.media_time = saved.media_time;
            }
            self.insert_tab(tab, at);
        }
    }

    pub(super) fn toggle_pin_tab(&mut self, id: u64) {
        let Some(idx) = self.index_of(id) else { return };
        let pinned_before = self.pinned_count();
        let mut tab = self.tabs.remove(idx);
        tab.pinned = !tab.pinned;
        let dest = if tab.pinned {
            pinned_before.min(self.tabs.len())
        } else {
            pinned_before.saturating_sub(1).min(self.tabs.len())
        };
        self.tabs.insert(dest, tab);
        self.session_dirty = true;
    }

    pub(super) fn reload_tab(&mut self, id: u64) {
        if let Some(t) = self.tab_mut(id)
            && t.page() == Page::Web
        {
            t.loading = true;
            t.load.start();
            self.webview.reload(id);
        }
    }

    pub(super) fn move_tab(&mut self, id: u64, to: usize) {
        if let Some(from) = self.index_of(id) {
            let pinned_count = self.pinned_count();
            let is_pinned = self.tabs[from].pinned;
            let tab = self.tabs.remove(from);
            let clamped = if is_pinned {
                to.min(pinned_count.saturating_sub(1))
            } else {
                to.max(pinned_count).min(self.tabs.len())
            };
            self.tabs.insert(clamped, tab);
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
        let url = if url == PRIVACY_URL || url == BLOCKED_URL || url == DIAGNOSTICS_URL || url == CUSTOMIZE_URL {
            self.settings_ui.deep_link(&url);
            SETTINGS_URL.to_string()
        } else {
            url
        };
        let id = self.active;
        let new_page = Page::of(&url);
        if let Some(tab) = self.tab_mut(id) {
            let prev_page = tab.page();
            if tab.url != url && (prev_page != Page::Web || new_page != Page::Web) {
                let prev = tab.url.clone();
                tab.back_stack.push(prev);
            }
            tab.fwd_stack.clear();
        }
        self.load_url_in_active(url);
    }

    /// Loads `url` into the active tab without touching its native back/forward stacks.
    fn load_url_in_active(&mut self, url: String) {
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
            tab.sync_nav_flags();
            self.init_error = None;
            self.webview.navigate(id, &url);
            self.webview.focus(id);
        } else {
            let back_stack = std::mem::take(&mut tab.back_stack);
            let fwd_stack = std::mem::take(&mut tab.fwd_stack);
            *tab = Tab::new(id, &url);
            tab.back_stack = back_stack;
            tab.fwd_stack = fwd_stack;
            tab.sync_nav_flags();
            self.webview.close(id);
        }
        self.session_dirty = true;
    }

    pub(super) fn go_back(&mut self) {
        let id = self.active;
        let use_web = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| t.page() == Page::Web && t.web_can_go_back);
        if use_web {
            self.webview.go_back(id);
            return;
        }
        let target = self.tab_mut(id).and_then(|t| {
            let prev = t.back_stack.pop()?;
            let cur = t.url.clone();
            t.fwd_stack.push(cur);
            Some(prev)
        });
        if let Some(url) = target {
            self.load_url_in_active(url);
        }
    }

    pub(super) fn go_forward(&mut self) {
        let id = self.active;
        let use_web = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| t.page() == Page::Web && t.web_can_go_forward);
        if use_web {
            self.webview.go_forward(id);
            return;
        }
        let target = self.tab_mut(id).and_then(|t| {
            let next = t.fwd_stack.pop()?;
            let cur = t.url.clone();
            t.back_stack.push(cur);
            Some(next)
        });
        if let Some(url) = target {
            self.load_url_in_active(url);
        }
    }

    pub(super) fn back_in_new_tab(&mut self) {
        let id = self.active;
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if tab.page() == Page::Web && tab.web_can_go_back {
            self.webview.open_history_entry_in_new_tab(id, -1);
        } else if let Some(url) = tab.back_stack.last().cloned() {
            let at = self.active_index() + 1;
            self.open_tab(&url, at);
        }
    }

    pub(super) fn forward_in_new_tab(&mut self) {
        let id = self.active;
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if tab.page() == Page::Web && tab.web_can_go_forward {
            self.webview.open_history_entry_in_new_tab(id, 1);
        } else if let Some(url) = tab.fwd_stack.last().cloned() {
            let at = self.active_index() + 1;
            self.open_tab(&url, at);
        }
    }

    pub(super) fn duplicate_active_tab(&mut self) {
        self.duplicate_tab(self.active);
    }

    pub(super) fn duplicate_tab(&mut self, id: u64) {
        let Some(idx) = self.index_of(id) else { return };
        let url = self.tabs[idx].url.clone();
        self.open_tab(&url, idx + 1);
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

    /// The address bar lost focus: a pending shortcut or proxy entry is abandoned.
    pub fn cancel_shortcut_entry(&mut self) {
        self.adding_shortcut = false;
        self.editing_proxy = false;
    }

    /// Ask the shell to start editing the address bar, seeded with the page URL.
    /// A tab's unsubmitted draft comes back as typed (caret at the end, and `omni_typed` is
    /// seeded from it so a later blur never overwrites the draft with nothing).
    pub(super) fn begin_edit(&mut self) {
        let tab = self.tabs.iter().find(|t| t.id == self.active);
        if let Some(draft) = tab.and_then(|t| t.draft.clone()) {
            self.omni.begin = Some(draft);
            self.omni.restore = true;
            return;
        }
        let seed = match tab {
            Some(t) if t.page() == Page::Web => t.url.clone(),
            _ => String::new(),
        };
        self.omni.restore = false;
        self.omni.begin = Some(seed);
    }

    /// Whether editing the address bar of tab `id` is worth resuming after the window was
    /// deactivated: it has an unsubmitted draft or is a New Tab.
    pub fn can_resume_edit(&self, id: u64) -> bool {
        self.active == id
            && self
                .tabs
                .iter()
                .find(|t| t.id == id)
                .is_some_and(|t| t.draft.is_some() || t.page() == Page::NewTab)
    }

    /// Re-open the address bar after the window was reactivated.
    pub fn resume_edit(&mut self) {
        self.begin_edit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(ids: &[u64]) -> Vec<Tab> {
        ids.iter().map(|&id| Tab::new(id, "https://example.com")).collect()
    }

    #[test]
    fn closing_a_popup_returns_to_its_opener() {
        // [1 opener, 2 downloads page, 3 popup] with the popup (idx 1 after removal) closed.
        let remaining = tabs(&[1, 2, 4]);
        assert_eq!(next_active_after_close(&remaining, 1, Some(1)), 1);
    }

    #[test]
    fn falls_back_to_right_then_left_neighbour() {
        let remaining = tabs(&[1, 2, 4]);
        // No opener: the tab that slid into the closed slot (right neighbour).
        assert_eq!(next_active_after_close(&remaining, 1, None), 2);
        // Opener already gone: same fallback.
        assert_eq!(next_active_after_close(&remaining, 1, Some(99)), 2);
        // Closed the last tab: the left neighbour.
        assert_eq!(next_active_after_close(&remaining, 3, None), 4);
    }

    #[test]
    fn leaving_a_tab_by_hand_forgets_its_opener() {
        let mut list = tabs(&[1, 2]);
        list[1].opener = Some(1);
        forget_opener(&mut list, 1);
        assert_eq!(list[1].opener, Some(1), "only the tab being left is cleared");
        forget_opener(&mut list, 2);
        assert_eq!(list[1].opener, None);
        let idx = 1;
        let opener = list[1].opener;
        assert_eq!(next_active_after_close(&list[..1], idx, opener), 1);
    }

    #[test]
    fn web_initiated_and_private_closes_are_not_recorded() {
        assert!(records_closed(true, false, Page::Web));
        assert!(!records_closed(false, false, Page::Web));
        assert!(!records_closed(true, true, Page::Web));
        assert!(!records_closed(true, false, Page::Settings));
    }
}
