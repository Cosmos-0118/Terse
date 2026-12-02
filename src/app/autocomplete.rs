//! Address bar autocomplete controller methods on [`TerseApp`].

use crate::engine::favicon::FaviconCache;
use crate::model::autocomplete::{
    QuickAction, QueryResult, Suggestion, SuggestionKind, should_fetch_remote,
};
use crate::model::history::now_secs;
use crate::model::omnibox::{self, host_of};
use crate::model::tab::{CUSTOMIZE_URL, DIAGNOSTICS_URL, PRIVACY_URL};
use crate::platform::edit_box::{NAV_DOWN, NAV_SHIFT_DELETE, NAV_SHIFT_TAB, NAV_TAB, NAV_UP};

use super::{AppAction, TerseApp};

/// Edit-box update requested by the autocomplete controller (inline tail or arrow-key preview).
pub struct OmniEditUpdate {
    pub text: String,
    /// When `Some(pos)`, selects UTF-16 range `[pos..end]` (inline autofill).
    /// When `None`, places the caret at the end of `text`.
    pub select_from_utf16: Option<usize>,
}

impl TerseApp {
    pub(super) fn invalidate_autocomplete(&mut self) {
        self.ac_index.invalidate();
    }

    fn ensure_ac_index(&mut self) {
        let shortcuts = if self.incognito {
            &[][..]
        } else {
            &self.settings.shortcuts[..]
        };
        let fp = (
            self.history_rev,
            self.bookmarks.items.len(),
            self.session.sites.len(),
            shortcuts.len(),
        );
        if fp != self.ac_fingerprint {
            self.ac_index.invalidate();
            self.ac_fingerprint = fp;
        }
        self.ac_index.ensure_built(
            &self.history,
            &self.bookmarks,
            &self.session,
            shortcuts,
            now_secs(),
        );
    }

    /// Called when the address bar enters edit mode. Keeps the dropdown closed until the
    /// user types or presses Down so opening a New Tab never covers the Start Page.
    pub fn on_omni_opened(&mut self) {
        self.omni.tab = self.active;
        self.ac_open = false;
        self.ac_selected = None;
        self.ac_result = QueryResult::default();
        self.omni_typed.clear();
        self.suggest.clear();
    }

    /// A restored draft is what the user has typed so far.
    pub fn on_omni_restored(&mut self, text: &str) {
        self.omni_typed = text.to_string();
    }

    /// Keeps what was typed in the address bar with its tab, so switching away and back finds it
    /// again. `edit_text` is the control's text when the shell has it (focus loss); otherwise the
    /// last typed text. Text equal to the page's address is not a draft.
    pub fn stash_omni_draft(&mut self, edit_text: Option<String>) {
        if !self.omni.editing || self.adding_shortcut || self.editing_proxy {
            return;
        }
        // With an inline completion showing, the control holds text the user did not type.
        let text = match edit_text {
            Some(t) if self.ac_result.inline.is_none() => t,
            _ => self.omni_typed.clone(),
        };
        let id = self.omni.tab;
        if let Some(tab) = self.tab_mut(id) {
            let none = text.trim().is_empty() || text == tab.url;
            tab.draft = (!none).then_some(text);
        }
    }

    /// The typed text was submitted or abandoned on purpose: nothing to bring back.
    pub fn discard_omni_draft(&mut self) {
        let id = self.omni.tab;
        if let Some(tab) = self.tab_mut(id) {
            tab.draft = None;
        }
    }

    /// Called when the address bar leaves edit mode.
    pub fn on_omni_closed(&mut self) {
        self.ac_open = false;
        self.ac_selected = None;
        self.ac_result = QueryResult::default();
        self.omni_typed.clear();
        self.suggest.clear();
    }

    /// Re-rank local suggestions synchronously and schedule debounced remote suggestions.
    pub fn on_omni_text_changed(
        &mut self,
        text: String,
        allow_inline: bool,
    ) -> Option<OmniEditUpdate> {
        if self.adding_shortcut || self.editing_proxy {
            self.ac_open = false;
            self.ac_result = QueryResult::default();
            self.ac_selected = None;
            return None;
        }

        self.omni_typed = text.clone();
        self.ensure_ac_index();

        // Never leak keystrokes to remote search-suggestion endpoints in incognito mode.
        if !self.incognito && should_fetch_remote(&text, &self.settings.autocomplete) {
            self.suggest.request(self.settings.search_engine, &text);
        } else {
            self.suggest.clear();
        }

        let res = self.ac_index.query(
            &text,
            self.settings.search_engine,
            &self.settings.autocomplete,
            &self.tabs,
            self.active,
            self.suggest.current(),
            allow_inline,
        );
        let inline_upd = res.inline.as_ref().map(|inl| {
            let u16_pos = inl.full_text[..inl.typed_bytes].encode_utf16().count();
            OmniEditUpdate {
                text: inl.full_text.clone(),
                select_from_utf16: Some(u16_pos),
            }
        });
        self.ac_selected = (!res.items.is_empty()).then_some(0);
        self.ac_open = !res.items.is_empty();
        self.ac_result = res;
        inline_upd
    }

    /// Poll finished async search suggestions and merge them without disturbing selection.
    pub(super) fn poll_autocomplete_remote(&mut self) {
        if !self.suggest.poll() {
            return;
        }
        if !self.omni.editing || !self.ac_open || self.adding_shortcut || self.editing_proxy {
            return;
        }
        let prev_selected = self.ac_selected;
        let query = self.omni_typed.clone();
        self.ensure_ac_index();
        let res = self.ac_index.query(
            &query,
            self.settings.search_engine,
            &self.settings.autocomplete,
            &self.tabs,
            self.active,
            self.suggest.current(),
            false,
        );
        self.ac_result = res;
        self.ac_selected = prev_selected
            .filter(|&i| i < self.ac_result.items.len())
            .or_else(|| (!self.ac_result.items.is_empty()).then_some(0));
    }

    /// Handle Down / Up / Tab / Shift+Tab / Shift+Delete in the address bar.
    pub fn on_omni_nav(&mut self, nav: usize) -> Option<OmniEditUpdate> {
        if self.adding_shortcut || self.editing_proxy {
            return None;
        }

        // Pressing Down/Up when the dropdown is closed opens zero-prefix top sites / bookmarks.
        if !self.ac_open && matches!(nav, NAV_DOWN | NAV_UP) {
            self.ensure_ac_index();
            let res = self.ac_index.query(
                &self.omni_typed,
                self.settings.search_engine,
                &self.settings.autocomplete,
                &self.tabs,
                self.active,
                self.suggest.current(),
                false,
            );
            if res.items.is_empty() {
                return None;
            }
            let idx = if nav == NAV_UP { res.items.len() - 1 } else { 0 };
            let fill = res.items[idx].fill_text.clone();
            self.ac_result = res;
            self.ac_open = true;
            self.ac_selected = Some(idx);
            return Some(OmniEditUpdate {
                text: fill,
                select_from_utf16: None,
            });
        }

        if !self.ac_open || self.ac_result.items.is_empty() {
            return None;
        }

        match nav {
            NAV_SHIFT_DELETE => {
                if let Some(idx) = self.ac_selected {
                    self.on_omni_remove(idx);
                }
                None
            }
            NAV_TAB => {
                // Tab-to-Search: if the selected suggestion has a site search bang (e.g. github.com),
                // pressing Tab activates `!gh ` immediately so the user can search that site directly.
                if let Some(idx) = self.ac_selected
                    && let Some(bang) = self.ac_result.items.get(idx).and_then(|s| s.tab_to_search)
                {
                    let prefix = format!("{} ", bang.tag);
                    let _ = self.on_omni_text_changed(prefix.clone(), false);
                    return Some(OmniEditUpdate {
                        text: prefix,
                        select_from_utf16: None,
                    });
                }
                self.step_selection(1)
            }
            NAV_SHIFT_TAB => self.step_selection(-1),
            NAV_DOWN => self.step_selection(1),
            NAV_UP => self.step_selection(-1),
            _ => None,
        }
    }

    fn step_selection(&mut self, delta: isize) -> Option<OmniEditUpdate> {
        let len = self.ac_result.items.len();
        if len == 0 {
            return None;
        }
        let next = match self.ac_selected {
            Some(cur) => ((cur as isize + delta).rem_euclid(len as isize)) as usize,
            None => {
                if delta >= 0 {
                    0
                } else {
                    len - 1
                }
            }
        };
        self.ac_selected = Some(next);
        let fill = if next == 0 && !self.omni_typed.is_empty() && self.ac_result.inline.is_none() {
            self.omni_typed.clone()
        } else {
            self.ac_result.items[next].fill_text.clone()
        };
        Some(OmniEditUpdate {
            text: fill,
            select_from_utf16: None,
        })
    }

    /// Permanently purge a history/top-site suggestion (Shift+Delete or hover `×`).
    pub fn on_omni_remove(&mut self, idx: usize) {
        if self.incognito {
            return;
        }
        let Some(url) = self
            .ac_result
            .items
            .get(idx)
            .and_then(|s| s.removable_url.clone())
        else {
            return;
        };

        let mut removed = self.history.remove_url(&url);
        if removed {
            self.history_rev += 1;
            self.history_dirty = true;
            self.save_history_in_background();
        }
        if let Some(host) = host_of(&url) {
            if self.session.sites.contains_key(&host) {
                self.session.hide_site(&host);
                self.session_dirty = true;
                self.top_sites = None;
                removed = true;
            }
        }
        if !removed {
            return;
        }

        self.ac_index.invalidate();
        self.ensure_ac_index();
        let query = self.omni_typed.clone();
        let res = self.ac_index.query(
            &query,
            self.settings.search_engine,
            &self.settings.autocomplete,
            &self.tabs,
            self.active,
            self.suggest.current(),
            false,
        );
        self.ac_open = !res.items.is_empty();
        self.ac_selected = if res.items.is_empty() {
            None
        } else {
            Some(idx.min(res.items.len() - 1))
        };
        self.ac_result = res;
        self.show_toast("Removed from suggestions");
    }

    /// Execute Enter in the address bar (`ctrl` wraps bare words in `.com`; `alt` opens in a new tab).
    pub fn on_omni_submit(&mut self, text: String, ctrl: bool, alt: bool) {
        // Submitted text is not a draft, not even for the tab an Alt+Enter leaves.
        self.discard_omni_draft();
        self.omni_typed.clear();
        if self.adding_shortcut {
            self.handle_action(AppAction::Submit(text));
            return;
        }

        // Classic Ctrl+Enter shortcut: `example` -> `https://www.example.com/`
        let trimmed = text.trim();
        if ctrl && !alt && !trimmed.is_empty() && !trimmed.contains(char::is_whitespace) {
            if !trimmed.contains('.') && !trimmed.contains("://") && !trimmed.contains(':') {
                let url = format!("https://www.{trimmed}.com/");
                self.record_direct_navigation(&url);
                self.navigate_active(url);
                return;
            }
        }

        if self.ac_open
            && let Some(idx) = self.ac_selected
            && let Some(item) = self.ac_result.items.get(idx).cloned()
        {
            self.execute_suggestion(item, alt);
            return;
        }

        if let Some(url) = omnibox::resolve_input(&text, self.settings.search_engine) {
            if omnibox::looks_like_url(trimmed) {
                self.record_direct_navigation(&url);
            }
            if alt {
                self.handle_action(AppAction::OpenNewTab(url));
            } else {
                self.navigate_active(url);
            }
        }
    }

    /// Execute a mouse click (or middle-click / Alt+click) on dropdown row `idx`.
    pub fn on_omni_pick(&mut self, idx: usize, new_tab: bool) {
        if let Some(item) = self.ac_result.items.get(idx).cloned() {
            self.execute_suggestion(item, new_tab);
        }
    }

    fn execute_suggestion(&mut self, item: Suggestion, new_tab: bool) {
        match item.kind {
            SuggestionKind::OpenTab { tab_id } => {
                if !new_tab && self.tabs.iter().any(|t| t.id == tab_id) {
                    self.select(tab_id);
                } else if let Some(url) = item.target_url {
                    self.handle_action(AppAction::OpenNewTab(url));
                }
            }
            SuggestionKind::Calculator { copy_value } => {
                crate::platform::clipboard::set_text(self.waker.0, &copy_value);
                self.show_toast(format!("Copied {copy_value}"));
            }
            SuggestionKind::Action(act) => {
                let active = self.active;
                let action = match act {
                    QuickAction::NewTab => AppAction::NewTab,
                    QuickAction::NewIncognitoWindow => AppAction::NewIncognitoWindow,
                    QuickAction::NewTorWindow => AppAction::NewTorWindow,
                    QuickAction::ReopenClosedTab => AppAction::ReopenClosedTab,
                    QuickAction::DuplicateTab => AppAction::DuplicateTab,
                    QuickAction::CloseTab => AppAction::CloseTab(active),
                    QuickAction::TogglePinTab => AppAction::TogglePinTab(active),
                    QuickAction::ToggleMuteTab => AppAction::ToggleMuteTab(active),
                    QuickAction::Reload => AppAction::Reload,
                    QuickAction::OpenSettings => AppAction::OpenSettings,
                    QuickAction::OpenHistory => AppAction::OpenHistory,
                    QuickAction::OpenDownloads => AppAction::OpenDownloads,
                    QuickAction::OpenBookmarks => AppAction::OpenBookmarks,
                    QuickAction::OpenPrivacy => AppAction::Open(PRIVACY_URL.to_string()),
                    QuickAction::OpenDiagnostics => AppAction::Open(DIAGNOSTICS_URL.to_string()),
                    QuickAction::OpenCustomize => AppAction::Open(CUSTOMIZE_URL.to_string()),
                    QuickAction::ToggleBookmarksBar => {
                        AppAction::SetShowBookmarksBar(!self.settings.show_bookmarks_bar)
                    }
                    QuickAction::ToggleAdblock => AppAction::ToggleAdblock,
                };
                self.handle_action(action);
            }
            SuggestionKind::Navigate
            | SuggestionKind::History
            | SuggestionKind::Bookmark
            | SuggestionKind::InternalPage => {
                if let Some(url) = item.target_url {
                    if !matches!(item.kind, SuggestionKind::InternalPage) {
                        self.record_direct_navigation(&url);
                    }
                    if new_tab {
                        self.handle_action(AppAction::OpenNewTab(url));
                    } else {
                        self.navigate_active(url);
                    }
                }
            }
            SuggestionKind::Search | SuggestionKind::BangSearch { .. } => {
                if let Some(url) = item.target_url {
                    if new_tab {
                        self.handle_action(AppAction::OpenNewTab(url));
                    } else {
                        self.navigate_active(url);
                    }
                }
            }
        }
    }

    fn record_direct_navigation(&mut self, url: &str) {
        if self.incognito {
            return;
        }
        self.history.record_typed(url);
        self.history_dirty = true;
        self.ac_index.invalidate();
    }

    /// Borrowed snapshot for `Shell::sync_autocomplete` to paint the Direct2D popup.
    pub fn autocomplete_view(
        &mut self,
    ) -> (
        bool,
        Option<&str>,
        &[Suggestion],
        Option<usize>,
        &mut FaviconCache,
    ) {
        (
            self.ac_open && !self.adding_shortcut && !self.editing_proxy,
            self.ac_result.scope_badge.as_deref(),
            &self.ac_result.items,
            self.ac_selected,
            &mut self.favicons,
        )
    }
}
