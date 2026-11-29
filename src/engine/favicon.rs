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
    tx: Sender<(String, Option<Icon>)>,
    rx: Receiver<(String, Option<Icon>)>,
    client: reqwest::Client,
    rt: Handle,
    waker: Waker,
}

impl FaviconCache {
    pub fn new(rt: Handle, waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let client = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Terse/0.3")
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        rt.spawn_blocking(prune_disk_cache);
        Self {
            icons: HashMap::new(),
            lru: VecDeque::new(),
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            tx,
            rx,
            client,
            rt,
            waker,
        }
    }

    /// Collect finished downloads. Returns the URLs evicted from the cache so the caller
    /// can drop any bitmaps it made from them.
    pub fn poll(&mut self) -> Vec<String> {
        let mut evicted = Vec::new();
        while let Ok((url, image)) = self.rx.try_recv() {
            self.in_flight.remove(&url);
            let Some(image) = image else {
                if self.failed.len() >= MAX_FAILED {
                    self.failed.retain(|_, t| t.elapsed() < RETRY_AFTER);
                    if self.failed.len() >= MAX_FAILED {
                        self.failed.clear();
                    }
                }
                self.failed.insert(url, Instant::now());
                continue;
            };
            if self.icons.len() >= MAX_ICONS
                && let Some(oldest) = self.lru.pop_front()
            {
                self.icons.remove(&oldest);
                evicted.push(oldest);
            }
            self.icons.insert(url.clone(), Rc::new(image));
            self.lru.push_back(url);
        }
        evicted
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
    let bytes = download(client, url).await?;
    tokio::task::spawn_blocking(move || {
        let icon = decode(&bytes)?;
        write_cached(&path, &icon);
        Some(icon)
    })
    .await
    .ok()
    .flatten()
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

async fn download(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let mut resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
        return None;
    }
    // Stream with a hard cap instead of buffering an arbitrarily large body.
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}
