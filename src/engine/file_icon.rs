//! Native file icons for the Downloads page: the icon Explorer shows for each file, extracted on
//! one background thread (never the UI thread) and kept in a small bounded cache.
//!
//! One thread, not a pool: the shell's system image list is not safe to initialise from several
//! threads at once (concurrent first lookups come back empty), and one STA thread can keep COM
//! initialised for its whole life.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::platform::shell_icon;
use crate::platform::wake::Waker;

const MAX_ICONS: usize = 192;

/// Straight-alpha RGBA, `px` × `px`.
pub struct FileIcon {
    pub px: u32,
    pub rgba: Vec<u8>,
}

/// What to extract: cache key, the file to read (own-icon types only), extension, size.
type Job = (String, Option<String>, String, u32);

pub struct FileIcons {
    /// `None`: extraction failed; callers draw their own glyph.
    icons: HashMap<String, Option<Rc<FileIcon>>>,
    in_flight: HashSet<String>,
    rx: Receiver<(String, Option<FileIcon>)>,
    tx: Sender<(String, Option<FileIcon>)>,
    /// Started on first use.
    jobs: Option<Sender<Job>>,
    waker: Waker,
}

impl FileIcons {
    pub fn new(waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            icons: HashMap::new(),
            in_flight: HashSet::new(),
            rx,
            tx,
            jobs: None,
            waker,
        }
    }

    fn worker(&mut self) -> Option<&Sender<Job>> {
        if self.jobs.is_none() {
            let (jobs, queue) = mpsc::channel::<Job>();
            let done = self.tx.clone();
            let waker = self.waker;
            let spawned = std::thread::Builder::new()
                .name("file-icons".into())
                .spawn(move || {
                    let _com = shell_icon::ComScope::new();
                    // Ends when `FileIcons` (the only sender) is dropped.
                    for (key, path, ext, px) in queue {
                        let icon = shell_icon::extract(path.as_deref(), &ext, px)
                            .map(|p| FileIcon { px: p.px, rgba: p.rgba });
                        let _ = done.send((key, icon));
                        waker.wake();
                    }
                });
            if spawned.is_ok() {
                self.jobs = Some(jobs);
            }
        }
        self.jobs.as_ref()
    }

    /// Collect finished extractions. Returns keys evicted from the cache so the caller can drop
    /// the bitmaps it made from them.
    pub fn poll(&mut self) -> Vec<String> {
        let mut evicted = Vec::new();
        while let Ok((key, icon)) = self.rx.try_recv() {
            self.in_flight.remove(&key);
            if self.icons.len() >= MAX_ICONS {
                evicted.extend(self.icons.drain().map(|(k, _)| k));
            }
            self.icons.insert(key, icon.map(Rc::new));
        }
        evicted
    }

    /// The icon for a download at `path` with extension `ext`, at `px` device pixels, and the
    /// key its bitmap should be cached under. Starts extracting it and returns `None` until ready.
    ///
    /// Executables (and other types whose icon lives in the file) get their own icon while the
    /// file is on disk; everything else shares its type's icon and never touches the file.
    pub fn get(&mut self, path: &str, ext: &str, on_disk: bool, px: u32) -> Option<(String, Rc<FileIcon>)> {
        let ext = ext.to_ascii_lowercase();
        let own = on_disk && !path.is_empty() && shell_icon::is_per_file(&ext);
        let key = if own {
            format!("file-icon:{px}:{path}")
        } else {
            format!("file-icon:{px}:.{ext}")
        };
        if let Some(found) = self.icons.get(&key) {
            return found.clone().map(|icon| (key, icon));
        }
        if !self.in_flight.contains(&key) {
            let job = (key.clone(), own.then(|| path.to_string()), ext, px);
            if self.worker().is_some_and(|w| w.send(job).is_ok()) {
                self.in_flight.insert(key);
            }
        }
        None
    }
}
