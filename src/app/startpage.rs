//! Custom Start Page: theme selection, the data pushed into the page, and its events.

use serde_json::json;

use super::{TerseApp, WebEvent};
use crate::engine::media;
use crate::model::omnibox;
use crate::ui::pages::settings::MediaStatus;
use crate::platform::{clipboard, filedialog};
use crate::model::tab::{CUSTOMIZE_URL, SETTINGS_URL};
use crate::model::themes::{self, ChromeOverrides};
use crate::ui::theme;

impl TerseApp {
    /// Re-read installed themes, resolve the active one and apply its top-bar colours.
    pub(super) fn refresh_start(&mut self) {
        self.themes = themes::list();
        self.start_theme = self
            .settings
            .start_page
            .clone()
            .filter(|id| self.themes.contains(id));
        let chrome = self
            .start_theme
            .as_deref()
            .filter(|_| self.settings.start_page_chrome)
            .map(|id| themes::manifest(id).chrome);
        theme::set_overrides(chrome.as_ref().filter(|c| !c.is_empty()));
        self.can_undo = self
            .start_theme
            .as_deref()
            .is_some_and(|id| !themes::snapshots(id).is_empty());
        self.start_wallpaper = self.start_theme.as_deref().and_then(|id| themes::manifest(id).wallpaper);
        self.start_dirty = true;
        self.start_fp = self.start_theme.as_deref().map_or(0, themes::fingerprint);
    }

    /// Live reload: while the Start Page or the editor is on screen, notice edits to the theme's
    /// files (from the editor or any other program) once a second.
    pub(super) fn watch_theme_files(&mut self, ui: &mut crate::ui::Ui, page: crate::model::tab::Page, live: bool) {
        use crate::model::tab::Page;
        const EVERY: std::time::Duration = std::time::Duration::from_secs(1);
        let Some(id) = self.start_theme.clone() else { return };
        if !matches!(page, Page::NewTab | Page::Editor) {
            return;
        }
        if self.start_fp_at.elapsed() >= EVERY {
            self.start_fp_at = std::time::Instant::now();
            let fp = themes::fingerprint(&id);
            if fp != self.start_fp {
                // Re-read colours and wallpaper; only reload the page when it is the one on screen.
                self.refresh_start();
                if page == Page::NewTab && live {
                    self.webview.start_page_reload();
                }
            }
        }
        ui.request_frame_after(EVERY);
    }

    /// The JSON the page receives on load: shortcuts, browser colours and theme info.
    pub(super) fn start_init_json(&self) -> String {
        let colours = [
            ("--terse-frame", theme::frame()),
            ("--terse-toolbar", theme::toolbar()),
            ("--terse-page", theme::page()),
            ("--terse-card", theme::card()),
            ("--terse-field", theme::field()),
            ("--terse-border", theme::border()),
            ("--terse-text", theme::text()),
            ("--terse-text-dim", theme::text_dim()),
            ("--terse-accent", theme::accent()),
            ("--terse-tab-hover", theme::tab_hover()),
        ];
        let mut vars: serde_json::Map<String, serde_json::Value> = colours
            .into_iter()
            .map(|(k, c)| (k.to_string(), json!(theme::hex(c))))
            .collect();
        // Video wallpapers show their poster as the CSS background; the page adds the <video>.
        let asset = |p: &str| format!("url(\"https://{}/{}\")", themes::START_HOST, p);
        let (still, poster, kind) = match &self.start_wallpaper {
            Some(w) if w.kind == "video" => (w.poster.as_deref().map(asset), w.poster.as_deref().map(asset), "video"),
            Some(w) => (Some(asset(&w.file)), None, "image"),
            None => (None, None, "none"),
        };
        vars.insert("--terse-wallpaper".into(), json!(still.unwrap_or_else(|| "none".into())));
        vars.insert("--terse-wallpaper-poster".into(), json!(poster.unwrap_or_else(|| "none".into())));
        vars.insert("--terse-wallpaper-kind".into(), json!(kind));
        let name = self
            .start_theme
            .as_deref()
            .map(|id| themes::manifest(id).name)
            .unwrap_or_default();
        json!({
            "type": "init",
            "dark": theme::is_dark(),
            "vars": vars,
            "theme": { "id": self.start_theme, "name": name, "wallpaper": self.start_wallpaper },
            "shortcuts": self.settings.shortcuts.iter()
                .map(|s| json!({ "url": s.url, "title": s.title }))
                .collect::<Vec<_>>(),
        })
        .to_string()
    }

    pub(super) fn open_customize(&mut self) {
        self.settings_ui.deep_link(CUSTOMIZE_URL);
        self.open_internal(SETTINGS_URL);
    }

    pub(super) fn set_start_page(&mut self, id: Option<String>) {
        self.settings.start_page = id;
        self.settings.save();
        self.refresh_start();
    }

    pub(super) fn new_theme(&mut self) {
        let mut n = 1;
        let id = loop {
            let id = format!("theme-{n}");
            if !themes::dir(&id).exists() {
                break id;
            }
            n += 1;
        };
        if themes::create(&id).is_ok() {
            self.set_start_page(Some(id));
        }
    }

    pub(super) fn reset_theme(&mut self) {
        if let Some(id) = self.start_theme.clone() {
            let _ = themes::reset(&id);
            self.refresh_start();
            self.webview.start_page_reload();
        }
    }

    pub(super) fn undo_theme(&mut self) {
        if let Some(id) = self.start_theme.clone()
            && themes::undo(&id).unwrap_or(false)
        {
            self.refresh_start();
            self.webview.start_page_reload();
        }
    }

    pub(super) fn delete_theme(&mut self, id: &str) {
        if themes::delete(id).is_ok() && self.settings.start_page.as_deref() == Some(id) {
            self.settings.start_page = None;
            self.settings.save();
        }
        self.refresh_start();
    }

    /// Briefing for AI agents on the clipboard (a theme is created first if none is active).
    pub(super) fn copy_agent_prompt(&mut self) {
        if self.start_theme.is_none() {
            self.new_theme();
        }
        if let Some(id) = self.start_theme.clone()
            && clipboard::set_text(self.waker.0, &themes::agent_prompt(&id))
        {
            self.settings_ui.mark_copied();
        }
    }

    pub(super) fn choose_wallpaper(&mut self) {
        let Some(id) = self.start_theme.clone() else { return };
        let exts: Vec<String> = media::supported_exts().iter().map(|e| format!("*.{e};*.gif")).collect();
        let spec = exts.join(";");
        let Some(src) = filedialog::pick_file(self.waker.0, "Choose a wallpaper", ("Images and videos", &spec)) else {
            return;
        };
        let name = src.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.media_status = MediaStatus::Working(name);
        let (tx, waker) = (self.media_tx.clone(), self.waker);
        self.rt.spawn_blocking(move || {
            let limit = std::time::Duration::from_secs(300);
            let result = media::ingest_with_timeout(src, themes::dir(&id), limit).map(|w| (id, w));
            let _ = tx.send(result);
            waker.wake();
        });
    }

    /// Applies finished wallpaper conversions.
    pub(super) fn apply_media_results(&mut self) {
        while let Ok(result) = self.media_rx.try_recv() {
            self.media_status = match result {
                Ok((id, wallpaper)) => {
                    let note = wallpaper.note.clone();
                    match themes::set_wallpaper(&id, Some(&wallpaper)) {
                        Ok(()) => {
                            self.refresh_start();
                            self.webview.start_page_reload();
                            MediaStatus::Done(note.unwrap_or_else(|| "Wallpaper ready".into()))
                        }
                        Err(e) => MediaStatus::Failed(format!("Couldn't save the theme: {e}")),
                    }
                }
                Err(e) => MediaStatus::Failed(e),
            };
        }
    }

    pub(super) fn remove_wallpaper(&mut self) {
        if let Some(id) = self.start_theme.clone() {
            let _ = themes::set_wallpaper(&id, None);
            self.media_status = MediaStatus::Idle;
            self.refresh_start();
            self.webview.start_page_reload();
        }
    }

    pub(super) fn match_top_bar(&mut self) {
        if let Some(id) = self.start_theme.clone()
            && themes::match_chrome(&id).unwrap_or(false)
        {
            // Asking for matching colours means wanting them on the bar.
            if !self.settings.start_page_chrome {
                self.settings.start_page_chrome = true;
                self.settings.save();
            }
            self.refresh_start();
        }
    }

    pub(super) fn reload_start_page(&mut self) {
        self.refresh_start();
        self.webview.start_page_reload();
    }

    pub(super) fn reset_customization(&mut self) {
        self.set_start_page(None);
    }

    pub(super) fn open_folder(&self, path: std::path::PathBuf) {
        let _ = std::fs::create_dir_all(&path);
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }

    pub(super) fn open_theme_folder(&self) {
        let dir = self
            .start_theme
            .as_deref()
            .map_or_else(themes::root, themes::dir);
        self.open_folder(dir);
    }

    /// Events from the Start Page web view. Returns false for events it doesn't own.
    pub(super) fn handle_start_event(&mut self, ev: WebEvent) -> bool {
        match ev {
            WebEvent::StartPageReady => self.start_dirty = true,
            WebEvent::StartSearch(q) => {
                if let Some(url) = omnibox::resolve_input(&q, self.settings.search_engine) {
                    self.navigate_active(url);
                }
            }
            WebEvent::StartNavigate { url, new_tab } => {
                if new_tab {
                    let at = self.active_index() + 1;
                    self.open_tab(&url, at);
                } else {
                    self.navigate_active(url);
                }
            }
            WebEvent::StartCustomize => self.open_customize(),
            WebEvent::StartChrome(json) => {
                if self.settings.start_page_chrome
                    && let Ok(o) = serde_json::from_str::<ChromeOverrides>(&json)
                {
                    theme::set_overrides(Some(&o));
                    self.start_dirty = true;
                }
            }
            _ => return false,
        }
        true
    }
}
