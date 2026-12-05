//! Small bounded favicon cache: fetches icons off the UI thread and keeps at most
//! `MAX_ICONS` 32×32 RGBA images alive.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use image::imageops::FilterType;
use tokio::runtime::Handle;

use crate::model::storage::data_dir;
use crate::platform::wake::Waker;

const MAX_ICONS: usize = 128;
const ICON_PX: u32 = 32;
const MAX_BYTES: usize = 512 * 1024;
/// Failed icons are retried after this long (network errors are often transient).
const RETRY_AFTER: Duration = Duration::from_secs(300);
const MAX_FAILED: usize = 256;
const MAX_HTML: usize = 256 * 1024;
const MAX_CANDIDATES: usize = 4;

/// Straight-alpha RGBA pixels.
pub struct Icon {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub struct FaviconCache {
    icons: HashMap<String, Rc<Icon>>,
    lru: VecDeque<String>,
    in_flight: HashSet<String>,
    failed: HashMap<String, Instant>,
    provided: HashSet<String>,
    tx: Sender<(String, Option<Icon>)>,
    rx: Receiver<(String, Option<Icon>)>,
    client: reqwest::Client,
    rt: Handle,
    waker: Waker,
    /// When true (incognito): strictly in-memory, no disk cache reads/writes, and no
    /// background `reqwest` fetches outside WebView2's InPrivate network stack.
    ephemeral: bool,
}

impl FaviconCache {
    pub fn new(rt: Handle, waker: Waker) -> Self {
        Self::with_mode(rt, waker, false)
    }

    pub fn new_ephemeral(rt: Handle, waker: Waker) -> Self {
        Self::with_mode(rt, waker, true)
    }

    fn with_mode(rt: Handle, waker: Waker, ephemeral: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        let client = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Terse/0.3")
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        if !ephemeral {
            rt.spawn_blocking(prune_disk_cache);
        }
        Self {
            icons: HashMap::new(),
            lru: VecDeque::new(),
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            provided: HashSet::new(),
            tx,
            rx,
            client,
            rt,
            waker,
            ephemeral,
        }
    }

    /// Collect finished downloads. Returns the URLs evicted from the cache so the caller
    /// can drop any bitmaps it made from them.
    pub fn poll(&mut self) -> Vec<String> {
        let mut evicted = Vec::new();
        while let Ok((url, image)) = self.rx.try_recv() {
            self.in_flight.remove(&url);
            let Some(image) = image else {
                // Let the web view hand the bytes over again (e.g. its PNG failed to decode).
                self.provided.remove(&url);
                if self.failed.len() >= MAX_FAILED {
                    self.failed.retain(|_, t| t.elapsed() < RETRY_AFTER);
                    if self.failed.len() >= MAX_FAILED {
                        self.failed.clear();
                    }
                }
                self.failed.insert(url, Instant::now());
                continue;
            };
            self.failed.remove(&url);
            if self.icons.contains_key(&url) {
                // Replaced (WebView2's rendering beats our download): drop the stale bitmap.
                self.lru.retain(|u| *u != url);
                evicted.push(url.clone());
            } else if self.icons.len() >= MAX_ICONS
                && let Some(oldest) = self.lru.pop_front()
            {
                self.icons.remove(&oldest);
                // Evicted icons must be re-providable: the site's own URL often can't be
                // re-downloaded outside the web view (cookies, CSP, SVG, bot checks).
                self.provided.remove(&oldest);
                evicted.push(oldest);
            }
            self.icons.insert(url.clone(), Rc::new(image));
            self.lru.push_back(url);
        }
        evicted
    }

    /// Accept PNG bytes for `url` straight from the web view. Done once per URL per session.
    pub fn provide(&mut self, url: String, bytes: Vec<u8>) {
        if self.provided.len() >= MAX_ICONS * 4 {
            self.provided.clear();
        }
        if self.provided.insert(url.clone()) {
            provide_bytes(&self.rt, self.tx.clone(), self.waker, url, bytes, !self.ephemeral);
        }
    }

    /// Returns the icon if cached; otherwise starts fetching it and returns `None`.
    pub fn get(&mut self, url: &str) -> Option<Rc<Icon>> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        if let Some(icon) = self.icons.get(url) {
            let icon = Rc::clone(icon);
            // Mark as recently used so active sites' icons aren't evicted first.
            if let Some(pos) = self.lru.iter().position(|u| u == url)
                && let Some(u) = self.lru.remove(pos)
            {
                self.lru.push_back(u);
            }
            return Some(icon);
        }
        // In incognito mode, never touch disk cache or fire unproxied background HTTP requests;
        // tabs still get their favicons in-memory from WebView2 via `provide()`.
        if self.ephemeral {
            return None;
        }
        if self.in_flight.contains(url) {
            return None;
        }
        if let Some(t) = self.failed.get(url) {
            if t.elapsed() < RETRY_AFTER {
                return None;
            }
            self.failed.remove(url);
        }
        self.in_flight.insert(url.to_string());
        let url = url.to_string();
        let client = self.client.clone();
        let tx = self.tx.clone();
        let waker = self.waker;
        self.rt.spawn(async move {
            let image = load(&client, &url).await;
            let _ = tx.send((url, image));
            waker.wake();
        });
        None
    }
}

/// Disk cache first (so Top Sites and restored tabs have icons right after launch),
/// then the network. Decoding and resizing run on the blocking pool, never on an async worker.
async fn load(client: &reqwest::Client, url: &str) -> Option<Icon> {
    let path = cache_path(url);
    let cached = path.clone();
    if let Ok(Some(icon)) = tokio::task::spawn_blocking(move || read_cached(&cached)).await {
        return Some(icon);
    }
    let icon = match fetch_icon(client, url).await {
        Some(icon) => icon,
        None => discover(client, url).await?,
    };
    let rgba = icon.rgba.clone();
    let _ = tokio::task::spawn_blocking(move || {
        write_cached(&path, &Icon { w: ICON_PX, h: ICON_PX, rgba })
    })
    .await;
    Some(icon)
}

/// Store PNG bytes WebView2 rendered for `url` (replaces anything already cached for it).
pub fn provide_bytes(
    rt: &Handle,
    tx: Sender<(String, Option<Icon>)>,
    waker: Waker,
    url: String,
    bytes: Vec<u8>,
    write_disk: bool,
) {
    rt.spawn_blocking(move || {
        if let Some(icon) = decode(&bytes) {
            if write_disk {
                write_cached(&cache_path(&url), &icon);
            }
            let _ = tx.send((url, Some(icon)));
            waker.wake();
        } else {
            let _ = tx.send((url, None));
            waker.wake();
        }
    });
}

const PX_BYTES: usize = (ICON_PX * ICON_PX * 4) as usize;
const MAX_CACHED_FILES: usize = 1000;

fn cache_dir() -> PathBuf {
    let dir = data_dir().join("favicons");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// FNV-1a: stable across runs and Rust versions (unlike `DefaultHasher`).
fn cache_path(url: &str) -> PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    cache_dir().join(format!("{h:016x}.rgba"))
}

fn read_cached(path: &Path) -> Option<Icon> {
    let rgba = std::fs::read(path).ok()?;
    (rgba.len() == PX_BYTES).then_some(Icon {
        w: ICON_PX,
        h: ICON_PX,
        rgba,
    })
}

fn write_cached(path: &Path, icon: &Icon) {
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &icon.rgba).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Keep the on-disk cache bounded by dropping the oldest files.
pub fn prune_disk_cache() {
    let Ok(rd) = std::fs::read_dir(cache_dir()) else {
        return;
    };
    let mut files: Vec<_> = rd
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= MAX_CACHED_FILES {
        return;
    }
    files.sort();
    for (_, path) in &files[..files.len() - MAX_CACHED_FILES] {
        let _ = std::fs::remove_file(path);
    }
}

fn decode(bytes: &[u8]) -> Option<Icon> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let icon = if decoded.width() != ICON_PX || decoded.height() != ICON_PX {
        // Triangle is plenty for a 32px icon and several times cheaper than Lanczos3.
        decoded.resize_exact(ICON_PX, ICON_PX, FilterType::Triangle)
    } else {
        decoded
    };
    Some(Icon {
        w: ICON_PX,
        h: ICON_PX,
        rgba: icon.to_rgba8().into_raw(),
    })
}

/// Fetch `url`, following redirects. With `truncate` an oversized body is cut at `max`
/// (enough for an HTML `<head>`); otherwise it is rejected. Also returns the final URL.
async fn download(
    client: &reqwest::Client,
    url: &str,
    max: usize,
    truncate: bool,
) -> Option<(Vec<u8>, reqwest::Url)> {
    let mut resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if !truncate && resp.content_length().is_some_and(|n| n > max as u64) {
        return None;
    }
    let final_url = resp.url().clone();
    // Stream with a hard cap instead of buffering an arbitrarily large body.
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len() + chunk.len() > max {
            if truncate {
                let room = max - bytes.len();
                bytes.extend_from_slice(&chunk[..room]);
                break;
            }
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some((bytes, final_url))
}

/// Download and decode one icon candidate.
async fn fetch_icon(client: &reqwest::Client, url: &str) -> Option<Icon> {
    let (bytes, _) = download(client, url, MAX_BYTES, false).await?;
    tokio::task::spawn_blocking(move || decode(&bytes)).await.ok().flatten()
}

/// The icon URL didn't work (404, SVG, soft-404 HTML...): try the site's `/favicon.ico`, then
/// whatever its home page declares with `<link rel="icon">` / `apple-touch-icon`.
async fn discover(client: &reqwest::Client, url: &str) -> Option<Icon> {
    let origin = reqwest::Url::parse(url).ok()?.join("/").ok()?;
    let default = origin.join("/favicon.ico").ok()?;
    if default.as_str() != url
        && let Some(icon) = fetch_icon(client, default.as_str()).await
    {
        return Some(icon);
    }
    let (html, base) = download(client, origin.as_str(), MAX_HTML, true).await?;
    for link in icon_links(&String::from_utf8_lossy(&html), &base)
        .into_iter()
        .filter(|l| l.as_str() != url && *l != default)
        .take(MAX_CANDIDATES)
    {
        if let Some(icon) = fetch_icon(client, link.as_str()).await {
            return Some(icon);
        }
    }
    None
}

/// Icon links declared in `html`, best first. SVG is skipped (not decodable here).
fn icon_links(html: &str, base: &reqwest::Url) -> Vec<reqwest::Url> {
    let lower = html.to_ascii_lowercase();
    let mut found: Vec<(u8, reqwest::Url)> = Vec::new();
    let mut from = 0;
    while let Some(p) = lower[from..].find("<link") {
        let start = from + p;
        let end = lower[start..].find('>').map_or(lower.len(), |e| start + e);
        from = end.max(start + 5);
        let tag = &html[start..end];
        let tag_lower = &lower[start..end];
        let Some(rel) = attr(tag, tag_lower, "rel") else { continue };
        let rel = rel.to_ascii_lowercase();
        let rank = if rel.split_whitespace().any(|r| r == "icon") {
            0
        } else if rel.contains("apple-touch-icon") {
            1
        } else {
            continue;
        };
        let Some(href) = attr(tag, tag_lower, "href") else { continue };
        let Ok(url) = base.join(href.trim()) else { continue };
        if !matches!(url.scheme(), "http" | "https") || url.path().to_ascii_lowercase().ends_with(".svg")
        {
            continue;
        }
        if !found.iter().any(|(_, u)| *u == url) {
            found.push((rank, url));
        }
    }
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, u)| u).collect()
}

/// Value of attribute `name` in one HTML tag (quoted or bare).
fn attr<'a>(tag: &'a str, tag_lower: &str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(p) = tag_lower[from..].find(name) {
        let i = from + p;
        from = i + name.len();
        let before_ok = i > 0 && tag_lower.as_bytes()[i - 1].is_ascii_whitespace();
        let rest = tag[from..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let rest = rest[1..].trim_start();
        return match rest.chars().next()? {
            q @ ('"' | '\'') => rest[1..].split(q).next(),
            _ => rest
                .split_whitespace()
                .next()
                .map(|v| if v.len() > 1 { v.trim_end_matches('/') } else { v }),
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_icon_links_best_first_and_skips_svg() {
        let html = r#"<head><LINK rel="apple-touch-icon" href="/touch.png">
            <link href='/a.svg' rel="icon" type="image/svg+xml">
            <link rel="shortcut icon" href=/fav.ico>
            <link rel="stylesheet" href="/x.css"></head>"#;
        let base = reqwest::Url::parse("https://example.com/").unwrap();
        let got: Vec<_> = icon_links(html, &base).iter().map(|u| u.to_string()).collect();
        assert_eq!(got, ["https://example.com/fav.ico", "https://example.com/touch.png"]);
    }
}
