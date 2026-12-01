//! Per-site permission decisions (`permissions.json`): what each origin may do, and which
//! requests are waiting for an answer. Absent means "ask".

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::omnibox::origin_of;
use super::storage::{is_incognito, load_json, save_json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermKind {
    Notifications,
    Location,
    Camera,
    Microphone,
    Clipboard,
}

impl PermKind {
    pub const ALL: [PermKind; 5] = [
        Self::Notifications,
        Self::Location,
        Self::Camera,
        Self::Microphone,
        Self::Clipboard,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Notifications => "notifications",
            Self::Location => "location",
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Clipboard => "clipboard",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Notifications => "Notifications",
            Self::Location => "Location",
            Self::Camera => "Camera",
            Self::Microphone => "Microphone",
            Self::Clipboard => "Clipboard",
        }
    }

}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SitePermissions {
    /// origin -> permission key -> allowed.
    sites: BTreeMap<String, BTreeMap<String, bool>>,
    /// Notification denials written by earlier builds (which refused requests that came
    /// without a click, and the engine remembered them) have been cleared from the profile.
    pub legacy_cleared: bool,
}

impl SitePermissions {
    pub fn get(&self, origin: &str, kind: PermKind) -> Option<bool> {
        self.sites.get(origin)?.get(kind.key()).copied()
    }

    /// `None` goes back to asking.
    pub fn set(&mut self, origin: &str, kind: PermKind, allow: Option<bool>) {
        match allow {
            Some(v) => {
                self.sites
                    .entry(origin.to_string())
                    .or_default()
                    .insert(kind.key().to_string(), v);
            }
            None => {
                if let Some(site) = self.sites.get_mut(origin) {
                    site.remove(kind.key());
                    if site.is_empty() {
                        self.sites.remove(origin);
                    }
                }
            }
        }
    }

    pub fn any(&self, origin: &str) -> bool {
        self.sites.contains_key(origin)
    }

    pub fn clear(&mut self, origin: &str) -> Vec<PermKind> {
        let Some(site) = self.sites.remove(origin) else {
            return Vec::new();
        };
        PermKind::ALL
            .into_iter()
            .filter(|k| site.contains_key(k.key()))
            .collect()
    }
}

static STORE: Mutex<Option<SitePermissions>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut SitePermissions) -> R) -> R {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    // Incognito windows start empty and never read or write the saved decisions.
    let store = guard.get_or_insert_with(|| {
        if is_incognito() {
            SitePermissions::default()
        } else {
            load_json("permissions.json")
        }
    });
    f(store)
}

/// The saved decision for the site `url` belongs to.
pub fn get(url: &str, kind: PermKind) -> Option<bool> {
    let origin = origin_of(url);
    with(|s| s.get(&origin, kind))
}

pub fn set(url: &str, kind: PermKind, allow: Option<bool>) {
    let origin = origin_of(url);
    with(|s| {
        s.set(&origin, kind, allow);
        save_json("permissions.json", s);
    });
}

pub fn any(url: &str) -> bool {
    let origin = origin_of(url);
    with(|s| s.any(&origin))
}

/// Forgets everything saved for the site; returns the permissions that were set.
pub fn clear(url: &str) -> Vec<PermKind> {
    let origin = origin_of(url);
    with(|s| {
        let cleared = s.clear(&origin);
        save_json("permissions.json", s);
        cleared
    })
}

/// `true` once, until the legacy denials have been cleared.
pub fn take_legacy_cleanup() -> bool {
    with(|s| {
        if s.legacy_cleared {
            return false;
        }
        s.legacy_cleared = true;
        save_json("permissions.json", s);
        !is_incognito()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_and_forgets_per_origin() {
        let mut p = SitePermissions::default();
        let site = "https://web.whatsapp.com";
        assert_eq!(p.get(site, PermKind::Notifications), None);
        p.set(site, PermKind::Notifications, Some(true));
        p.set(site, PermKind::Location, Some(false));
        assert_eq!(p.get(site, PermKind::Notifications), Some(true));
        assert_eq!(p.get(site, PermKind::Location), Some(false));
        assert_eq!(p.get("https://example.com", PermKind::Notifications), None);
        p.set(site, PermKind::Notifications, None);
        assert_eq!(p.get(site, PermKind::Notifications), None);
        assert!(p.any(site));
        assert_eq!(p.clear(site), vec![PermKind::Location]);
        assert!(!p.any(site));
    }
}
