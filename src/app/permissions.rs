//! Site permissions: the toolbar question, the padlock menu, and the saved decisions.

use crate::model::omnibox::{self, Security, host_of};
use crate::model::permissions::{self, PermKind};
use crate::model::tab::Page;
use crate::platform::gfx::Pt;
use crate::platform::toast::ToastData;

use super::{AppAction, ContextMenuEntry, TerseApp, WinCmd};

/// The question showing in the toolbar for a site that asked for a permission.
pub(super) struct PermPrompt {
    pub tab: u64,
    pub id: u64,
    pub url: String,
    pub kind: PermKind,
    pub question: String,
}

impl PermPrompt {
    pub fn new(tab: u64, id: u64, url: String, kind: PermKind) -> Self {
        Self {
            tab,
            id,
            url,
            kind,
            question: format!("Allow {}?", kind.label().to_lowercase()),
        }
    }
}

fn site_name(url: &str) -> String {
    host_of(url).unwrap_or_else(|| "this site".to_string())
}

impl TerseApp {
    /// The active tab's address when it is a web page permissions apply to.
    fn site_url(&self) -> Option<String> {
        self.tabs
            .iter()
            .find(|t| t.id == self.active)
            .filter(|t| t.page() == Page::Web && omnibox::security_of(&t.url) != Security::Internal)
            .map(|t| t.url.clone())
    }

    /// A tab moved to another site: nothing it was waiting on can be answered any more.
    pub(super) fn drop_permission_requests(&mut self, tab: u64) {
        self.webview.forget_permissions(tab);
        if self.permission.as_ref().is_some_and(|p| p.tab == tab) {
            self.permission = None;
        }
    }

    pub(super) fn answer_permission(&mut self, allow: bool) {
        let Some(p) = self.permission.take() else {
            return;
        };
        self.save_permission(&p.url, p.kind, Some(allow));
        self.webview.answer_permission(p.id, allow);
    }

    pub(super) fn set_site_permission(&mut self, kind: PermKind, allow: Option<bool>) {
        let Some(url) = self.site_url() else { return };
        self.save_permission(&url, kind, allow);
    }

    fn save_permission(&mut self, url: &str, kind: PermKind, allow: Option<bool>) {
        permissions::set(url, kind, allow);
        self.webview.set_permission(url, kind, allow);
        if self.permission.as_ref().is_some_and(|p| {
            p.kind == kind && omnibox::origin_of(&p.url) == omnibox::origin_of(url)
        }) && allow.is_some()
        {
            self.permission = None;
        }
        let what = kind.label();
        let site = site_name(url);
        self.show_toast(match allow {
            Some(true) => format!("{what} allowed for {site}"),
            Some(false) => format!("{what} blocked for {site}"),
            None => format!("{what} will ask again on {site}"),
        });
    }

    pub(super) fn reset_site_permissions(&mut self) {
        let Some(url) = self.site_url() else { return };
        for kind in permissions::clear(&url) {
            self.webview.set_permission(&url, kind, None);
        }
        self.show_toast(format!("Permissions reset for {}", site_name(&url)));
    }

    /// A site's notification arrives as a card in Terse's own toast.
    pub(super) fn show_notification(
        &mut self,
        tab: u64,
        id: u64,
        origin: &str,
        title: String,
        body: String,
        tag: String,
    ) {
        let icon = self
            .tabs
            .iter()
            .find(|t| t.id == tab)
            .and_then(|t| t.favicon_url.clone())
            .and_then(|url| self.favicons.get(&url).map(|icon| (url, icon)));
        self.notifications.insert(id, tab);
        self.win_cmds.push(WinCmd::Toast(Box::new(ToastData {
            id,
            title,
            body,
            site: site_name(origin),
            tag,
            icon,
        })));
    }

    /// The toast dropped a card without the user acting on it (replaced, or too many).
    pub fn notification_gone(&mut self, id: u64) {
        self.notifications.remove(&id);
        self.webview.report_notification(id, false);
    }

    /// The user clicked a card (`clicked`: go to the tab that sent it) or dismissed it.
    pub fn on_toast(&mut self, id: u64, clicked: bool) {
        let tab = self.notifications.remove(&id);
        self.webview.report_notification(id, clicked);
        if clicked {
            if let Some(tab) = tab.filter(|t| self.index_of(*t).is_some()) {
                self.select(tab);
            }
            self.win_cmds.push(WinCmd::Activate);
        }
    }

    pub(super) fn show_site_menu(&mut self, pos: Pt) {
        let Some(url) = self.site_url() else { return };
        let item = |label: String, checked: bool, action: AppAction| ContextMenuEntry::Item {
            label,
            enabled: true,
            checked,
            action,
        };
        let note = |label: String| ContextMenuEntry::Item {
            label,
            enabled: false,
            checked: false,
            action: AppAction::FocusPage,
        };
        let secure = omnibox::security_of(&url);
        let mut entries = vec![
            note(site_name(&url)),
            note(
                match secure {
                    Security::Insecure => "Connection is not secure",
                    Security::Onion => "Onion service (end-to-end encrypted)",
                    _ => "Connection is secure",
                }
                .to_string(),
            ),
        ];
        let waiting = self.webview.waiting_permissions(&url);
        for kind in PermKind::ALL {
            let saved = permissions::get(&url, kind);
            let asking = waiting.contains(&kind);
            // Notifications are always listed, as that is what sites most often need turned on.
            if kind != PermKind::Notifications && saved.is_none() && !asking {
                continue;
            }
            entries.push(ContextMenuEntry::Separator);
            let state = match saved {
                Some(true) => "allowed",
                Some(false) => "blocked",
                None if asking => "site is asking",
                None => "ask first",
            };
            let lower = kind.label().to_lowercase();
            entries.push(note(format!("{}: {state}", kind.label())));
            // Choosing the active answer again takes it back to asking.
            entries.push(item(
                format!("Allow {lower}"),
                saved == Some(true),
                AppAction::SetSitePermission {
                    kind,
                    allow: if saved == Some(true) { None } else { Some(true) },
                },
            ));
            entries.push(item(
                format!("Block {lower}"),
                saved == Some(false),
                AppAction::SetSitePermission {
                    kind,
                    allow: if saved == Some(false) { None } else { Some(false) },
                },
            ));
        }
        entries.push(ContextMenuEntry::Separator);
        if permissions::any(&url) {
            entries.push(item(
                "Reset permissions".into(),
                false,
                AppAction::ResetSitePermissions,
            ));
        }
        let trusted = self.shield.site_disabled(&url);
        entries.push(item(
            if trusted {
                "Turn shields back on for this site".into()
            } else {
                "Turn shields off for this site".into()
            },
            false,
            AppAction::ToggleSiteTrust,
        ));
        self.win_cmds.push(WinCmd::PopupMenu { pos, entries });
    }
}
