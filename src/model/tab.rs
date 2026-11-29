//! Tabs and the internal pages they can show.

use super::omnibox::host_of;

pub const NEW_TAB_URL: &str = "terse://newtab";
pub const SETTINGS_URL: &str = "terse://settings";

/// What occupies a tab's content area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    NewTab,
    Settings,
    Web,
}

impl Page {
    pub fn of(url: &str) -> Page {
        match url {
            "" | NEW_TAB_URL | "about:blank" => Page::NewTab,
            SETTINGS_URL => Page::Settings,
            _ => Page::Web,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub favicon_url: Option<String>,
    pub blocked: u64,
}

impl Tab {
    pub fn new(id: u64, url: &str) -> Self {
        let mut tab = Self {
            id,
            url: url.to_string(),
            title: String::new(),
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            favicon_url: None,
            blocked: 0,
        };
        tab.title = tab.fallback_title();
        tab
    }

    pub fn page(&self) -> Page {
        Page::of(&self.url)
    }

    pub fn fallback_title(&self) -> String {
        match self.page() {
            Page::NewTab => "New Tab".to_string(),
            Page::Settings => "Settings".to_string(),
            Page::Web => host_of(&self.url).unwrap_or_else(|| self.url.clone()),
        }
    }

    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() {
            "Untitled"
        } else {
            &self.title
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_internal_pages() {
        assert_eq!(Page::of(NEW_TAB_URL), Page::NewTab);
        assert_eq!(Page::of(SETTINGS_URL), Page::Settings);
        assert_eq!(Page::of("https://example.com"), Page::Web);
    }
}
