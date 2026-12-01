//! Open tabs and frequently visited sites, persisted between runs.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::omnibox::{host_of, origin_of};
use super::storage::{data_dir, is_incognito, write_atomic_locked, write_lock};

const FILE: &str = "session.json";
/// The session this run started from, kept as a fallback if `session.json` is ever unreadable.
const BACKUP: &str = "session.json.bak";

/// Generation of the newest snapshot handed out by [`Session::next_generation`].
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// (generation, content hash) of the session this process last put on disk.
static WRITTEN: Mutex<(u64, u64)> = Mutex::new((0, 0));
/// `session.json` parsed at startup, so it is copied to [`BACKUP`] before the first overwrite.
static LOADED_OK: AtomicBool = AtomicBool::new(false);

fn read_session(path: &Path) -> std::io::Result<Session> {
    let raw = std::fs::read(path)?;
    serde_json::from_slice(&raw).map_err(std::io::Error::other)
}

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
    /// Playback position (seconds) of the page's main video, resumed when the tab loads again.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub media_time: f64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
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
    /// Reads `session.json`, falling back to the previous run's copy if it is missing or
    /// unreadable (so one bad file never wipes the user's tabs).
    pub fn load() -> Self {
        let dir = data_dir();
        match read_session(&dir.join(FILE)) {
            Ok(session) => {
                LOADED_OK.store(true, Ordering::Relaxed);
                session
            }
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("{FILE} unreadable ({err}); restoring from {BACKUP}");
                }
                read_session(&dir.join(BACKUP)).unwrap_or_default()
            }
        }
    }

    /// Stamp for a snapshot taken now. Saves may finish out of order (background workers,
    /// shutdown); one with an older stamp than what is already on disk is dropped.
    pub fn next_generation() -> u64 {
        GENERATION.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Save the current state now (newer than every snapshot taken before).
    pub fn save(&self) {
        self.save_generation(Self::next_generation());
    }

    /// Write this snapshot unless a newer one is already on disk or nothing changed since the
    /// last write. Compact JSON, flushed to disk before it replaces the old file.
    pub fn save_generation(&self, generation: u64) {
        if is_incognito() {
            return;
        }
        let Ok(json) = serde_json::to_vec(self) else {
            return;
        };
        let mut hasher = DefaultHasher::new();
        json.hash(&mut hasher);
        let hash = hasher.finish();

        let _guard = write_lock();
        let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        if generation <= written.0 {
            return;
        }
        if hash == written.1 {
            written.0 = generation;
            return;
        }
        if LOADED_OK.swap(false, Ordering::Relaxed) {
            let dir = data_dir();
            let _ = std::fs::copy(dir.join(FILE), dir.join(BACKUP));
        }
        if write_atomic_locked(FILE, &json, true).is_ok() {
            *written = (generation, hash);
        }
    }

    /// Take over saving from another window that has closed: keep this window's tabs, but
    /// fold in the frequently-visited sites it recorded meanwhile so they aren't lost.
    pub fn adopt_sites(&mut self, disk: Session) {
        for host in disk.hidden_sites {
            if !self.hidden_sites.contains(&host) {
                self.sites.remove(&host);
                self.hidden_sites.push(host);
            }
        }
        for (host, site) in disk.sites {
            if self.hidden_sites.contains(&host) {
                continue;
            }
            match self.sites.get(&host) {
                Some(ours) if ours.visits >= site.visits => {}
                _ => {
                    self.sites.insert(host, site);
                }
            }
        }
        if self.sites.len() > MAX_TRACKED_SITES {
            let mut by_visits: Vec<(String, u32)> =
                self.sites.iter().map(|(h, s)| (h.clone(), s.visits)).collect();
            by_visits.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
            for (host, _) in by_visits.split_off(MAX_TRACKED_SITES) {
                self.sites.remove(&host);
            }
        }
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
    fn video_position_is_optional_on_disk() {
        // Session files from before video positions existed still load, at position 0.
        let old: SavedTab = serde_json::from_str(r#"{"url":"https://a.test/"}"#).unwrap();
        assert_eq!(old.media_time, 0.0);
        // A tab without a position doesn't write one; a tab with one round-trips it.
        let none = serde_json::to_string(&SavedTab::default()).unwrap();
        assert!(!none.contains("media_time"), "{none}");
        let tab = SavedTab { media_time: 480.0, ..SavedTab::default() };
        let back: SavedTab = serde_json::from_str(&serde_json::to_string(&tab).unwrap()).unwrap();
        assert_eq!(back.media_time, 480.0);
    }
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

    #[test]
    fn adopting_sites_keeps_higher_counts_and_hidden_hosts() {
        let mut ours = Session::default();
        ours.record_visit("https://a.com/");
        ours.record_visit("https://a.com/");
        ours.record_visit("https://b.com/");
        let mut disk = Session::default();
        disk.record_visit("https://a.com/");
        for _ in 0..3 {
            disk.record_visit("https://c.com/");
        }
        disk.hide_site("b.com");

        ours.adopt_sites(disk);
        assert_eq!(ours.sites["a.com"].visits, 2);
        assert_eq!(ours.sites["c.com"].visits, 3);
        assert!(!ours.sites.contains_key("b.com"));
        assert!(ours.hidden_sites.contains(&"b.com".to_string()));
    }

    /// Save/load timing on realistic session shapes. Run with
    /// `cargo test --release session_bench -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn session_bench() {
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("terse-session-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::set_var("TERSE_DATA_DIR", &dir) };

        fn shape(tabs: usize, sites: usize) -> Session {
            let mut s = Session::default();
            for i in 0..tabs {
                s.tabs.push(SavedTab {
                    url: format!("https://www.example{i}.com/some/article/path?id={i}&ref=feed"),
                    title: format!("Example article number {i} · Example Site"),
                    favicon_url: Some(format!("https://www.example{i}.com/favicon.ico")),
                    pinned: i < 2,
                    media_time: 0.0,
                });
            }
            for i in 0..sites {
                let url = format!("https://site{i}.example.org/");
                s.record_visit(&url);
                s.update_site(&url, Some("Some Site · Tagline"), Some("https://site.example.org/f.png"));
            }
            s
        }
        fn median(mut v: Vec<Duration>) -> f64 {
            v.sort();
            v[v.len() / 2].as_secs_f64() * 1e6
        }

        for (name, tabs, sites) in [("typical 3 tabs/68 sites", 3, 68), ("heavy 50 tabs/200 sites", 50, 200)] {
            let mut s = shape(tabs, sites);
            const N: usize = 200;
            let (mut save, mut same, mut load) = (Vec::new(), Vec::new(), Vec::new());
            for i in 0..N {
                s.active = i % tabs; // a real change every save, like switching tabs
                let t = Instant::now();
                s.save();
                save.push(t.elapsed());
                let t = Instant::now();
                s.save(); // nothing changed since the last save
                same.push(t.elapsed());
                let t = Instant::now();
                let back = Session::load();
                load.push(t.elapsed());
                assert_eq!(back.tabs.len(), tabs);
            }
            // Startup case: the file was written long before, so it is loaded without a write
            // just ahead of it (no fresh antivirus scan); split into read and parse.
            let path = dir.join("session.json");
            let (mut warm, mut read, mut parse) = (Vec::new(), Vec::new(), Vec::new());
            for _ in 0..N {
                let t = Instant::now();
                let back = Session::load();
                warm.push(t.elapsed());
                assert_eq!(back.tabs.len(), tabs);
                let t = Instant::now();
                let raw = std::fs::read(&path).unwrap();
                read.push(t.elapsed());
                let t = Instant::now();
                let back: Session = serde_json::from_slice(&raw).unwrap();
                parse.push(t.elapsed());
                assert_eq!(back.tabs.len(), tabs);
            }
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            println!(
                "BENCH {name}: file {bytes} B | save p50 {:.0} us | unchanged save p50 {:.0} us | load-after-save p50 {:.0} us | load p50 {:.0} us (read {:.0} + parse {:.0})",
                median(save),
                median(same),
                median(load),
                median(warm),
                median(read),
                median(parse)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::remove_var("TERSE_DATA_DIR") };
    }
}
