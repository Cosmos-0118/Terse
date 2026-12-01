//! Download manager state and persistence (`downloads.json`).
//!
//! Tracks live transfers reported by WebView2 alongside finished/interrupted history on disk.
//! Pure data and formatting helpers — no Win32, Direct2D or WebView2 calls live here.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::storage::{load_json, save_json};

/// Oldest completed/interrupted entries are dropped beyond this many.
pub const MAX_ENTRIES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadState {
    InProgress,
    Paused,
    Completed,
    Canceled,
    Failed,
}

impl DownloadState {
    pub fn is_live(self) -> bool {
        matches!(self, DownloadState::InProgress | DownloadState::Paused)
    }

    pub fn is_finished(self) -> bool {
        !self.is_live()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCategory {
    Document,
    Image,
    Media,
    Archive,
    App,
    Other,
}

impl FileCategory {
    pub const ALL: [FileCategory; 6] = [
        FileCategory::Document,
        FileCategory::Image,
        FileCategory::Media,
        FileCategory::Archive,
        FileCategory::App,
        FileCategory::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FileCategory::Document => "Documents",
            FileCategory::Image => "Images",
            FileCategory::Media => "Media",
            FileCategory::Archive => "Archives",
            FileCategory::App => "Apps",
            FileCategory::Other => "Other",
        }
    }

    pub fn classify(filename: &str, mime: &str) -> Self {
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        match ext.as_str() {
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "rtf"
            | "csv" | "epub" | "odt" | "ods" | "odp" | "json" | "xml" | "yaml" | "yml" | "toml"
            | "log" | "tex" | "html" | "htm" => return FileCategory::Document,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif" | "heic"
            | "tif" | "tiff" | "psd" | "raw" => return FileCategory::Image,
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "flv" | "m4v" | "mp3" | "wav"
            | "flac" | "ogg" | "aac" | "m4a" | "opus" | "wma" => return FileCategory::Media,
            "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" | "cab" => {
                return FileCategory::Archive;
            }
            "exe" | "msi" | "msix" | "appx" | "bat" | "cmd" | "ps1" | "dll" | "dmg" | "pkg"
            | "deb" | "rpm" | "apk" | "appimage" | "jar" | "wasm" => return FileCategory::App,
            _ => {}
        }

        let m = mime.to_ascii_lowercase();
        if m.starts_with("image/") {
            FileCategory::Image
        } else if m.starts_with("video/") || m.starts_with("audio/") {
            FileCategory::Media
        } else if m.starts_with("text/")
            || m.contains("pdf")
            || m.contains("document")
            || m.contains("spreadsheet")
            || m.contains("presentation")
        {
            FileCategory::Document
        } else if m.contains("zip")
            || m.contains("tar")
            || m.contains("rar")
            || m.contains("7z")
            || m.contains("gzip")
            || m.contains("compressed")
            || m.contains("archive")
        {
            FileCategory::Archive
        } else if m.contains("msdownload")
            || m.contains("executable")
            || m.contains("msi")
            || m.contains("android.package")
        {
            FileCategory::App
        } else {
            FileCategory::Other
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadEntry {
    pub id: u64,
    pub url: String,
    pub filename: String,
    pub path: String,
    #[serde(default)]
    pub mime: String,
    pub total_bytes: Option<u64>,
    pub received_bytes: u64,
    pub state: DownloadState,
    #[serde(default)]
    pub reason: Option<String>,
    /// Unix time when the download started, in seconds.
    pub started_at: u64,
    /// Unix time when the download finished, in seconds.
    #[serde(default)]
    pub completed_at: Option<u64>,

    /// Live-only flags populated for in-session WebView2 operations.
    #[serde(skip)]
    pub can_resume: bool,
    #[serde(skip)]
    pub speed_bps: u64,
    #[serde(skip)]
    pub eta_secs: Option<u64>,
    #[serde(skip)]
    last_sample_at: Option<Instant>,
    #[serde(skip)]
    last_sample_bytes: u64,
}

impl DownloadEntry {
    pub fn category(&self) -> FileCategory {
        FileCategory::classify(&self.filename, &self.mime)
    }

    /// Short uppercase file extension for badges (e.g. `"MP4"`, `"ZIP"`, `"PDF"`).
    pub fn extension(&self) -> Option<String> {
        let ext = Path::new(&self.filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::trim)
            .filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))?;
        Some(ext.to_ascii_uppercase())
    }

    pub fn progress(&self) -> Option<f32> {
        let total = self.total_bytes?;
        if total == 0 {
            return None;
        }
        Some((self.received_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }
    /// Update transfer speed with an exponential moving average so the UI readout stays steady.
    pub fn record_sample(&mut self, received: u64, total: Option<u64>, now: Instant) {
        self.received_bytes = received;
        if total.is_some() {
            self.total_bytes = total;
        }
        if let Some(prev_at) = self.last_sample_at {
            let dt = now.duration_since(prev_at).as_secs_f64();
            if dt >= 0.15 {
                let delta = received.saturating_sub(self.last_sample_bytes) as f64;
                let instant_bps = delta / dt;
                self.speed_bps = if self.speed_bps == 0 {
                    instant_bps.round() as u64
                } else {
                    (self.speed_bps as f64 * 0.65 + instant_bps * 0.35).round() as u64
                };
                self.last_sample_at = Some(now);
                self.last_sample_bytes = received;
            }
        } else {
            self.last_sample_at = Some(now);
            self.last_sample_bytes = received;
        }
        self.eta_secs = match (self.total_bytes, self.speed_bps) {
            (Some(total), bps) if bps > 0 && total > received => {
                Some((total - received).div_ceil(bps))
            }
            _ => None,
        };
    }

    pub fn clear_live_rate(&mut self) {
        self.speed_bps = 0;
        self.eta_secs = None;
        self.last_sample_at = None;
        self.last_sample_bytes = self.received_bytes;
    }
}

/// Aggregate transfer status rendered on the toolbar download button and page header.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DownloadSummary {
    pub active: usize,
    pub paused: usize,
    pub total_speed_bps: u64,
    /// Aggregate fraction in `0.0..=1.0` across active downloads with known total size.
    pub progress: Option<f32>,
    /// True when at least one download is actively transferring bytes.
    pub transferring: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Downloads {
    /// Stored oldest-first; UI renders newest-first.
    pub entries: Vec<DownloadEntry>,
}

impl Downloads {
    pub fn load() -> Self {
        let mut d: Self = load_json("downloads.json");
        for e in &mut d.entries {
            // Live COM download handles do not survive across browser restarts. If the
            // target file already finished writing cleanly to disk (no `.crdownload`),
            // reconcile it as Completed instead of falsely marking it Failed.
            if e.state.is_live() {
                let cr = PathBuf::from(format!("{}.crdownload", e.path));
                let completed_len = (!e.path.is_empty() && !cr.exists())
                    .then(|| std::fs::metadata(&e.path).ok())
                    .flatten()
                    .filter(|m| m.is_file() && m.len() > 0)
                    .map(|m| m.len())
                    .filter(|&len| e.total_bytes.is_none_or(|t| t == 0 || t == len));
                if let Some(len) = completed_len {
                    e.state = DownloadState::Completed;
                    e.received_bytes = len;
                    e.total_bytes = Some(len);
                    e.reason = None;
                    if e.completed_at.is_none() {
                        e.completed_at = Some(e.started_at);
                    }
                } else {
                    e.state = DownloadState::Failed;
                    if e.reason.is_none() {
                        e.reason = Some("Interrupted when Terse closed".to_string());
                    }
                }
            }
            e.can_resume = false;
            e.speed_bps = 0;
            e.eta_secs = None;
        }
        d
    }
    pub fn save(&self) {
        save_json("downloads.json", self);
    }

    /// Highest persisted ID + 1, used to seed WebView2's live ID counter without collisions.
    pub fn next_id(&self) -> u64 {
        self.entries.iter().map(|e| e.id).max().unwrap_or(0) + 1
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        id: u64,
        url: String,
        path: String,
        mime: String,
        total_bytes: Option<u64>,
        now_unix: u64,
    ) {
        let filename = filename_from_path_or_url(&path, &url);
        let entry = DownloadEntry {
            id,
            url,
            filename,
            path,
            mime,
            total_bytes,
            received_bytes: 0,
            state: DownloadState::InProgress,
            reason: None,
            started_at: now_unix,
            completed_at: None,
            can_resume: false,
            speed_bps: 0,
            eta_secs: None,
            last_sample_at: Some(Instant::now()),
            last_sample_bytes: 0,
        };
        self.entries.push(entry);
        self.trim();
    }

    pub fn update_progress(&mut self, id: u64, received: u64, total: Option<u64>, now: Instant) -> bool {
        let Some(e) = self.entries.iter_mut().rev().find(|e| e.id == id) else {
            return false;
        };
        if !e.state.is_live() {
            return false;
        }
        e.record_sample(received, total, now);
        true
    }

    pub fn update_state(
        &mut self,
        id: u64,
        state: DownloadState,
        received: u64,
        total: Option<u64>,
        can_resume: bool,
        reason: Option<String>,
        path: Option<String>,
        now_unix: u64,
    ) -> bool {
        let Some(e) = self.entries.iter_mut().rev().find(|e| e.id == id) else {
            return false;
        };
        if let Some(p) = path
            && !p.is_empty()
        {
            e.filename = filename_from_path_or_url(&p, &e.url);
            e.path = p;
        }
        e.received_bytes = received.max(e.received_bytes);
        if total.is_some() {
            e.total_bytes = total;
        }
        if state == DownloadState::Completed {
            if e.received_bytes == 0
                && let Some(t) = e.total_bytes
            {
                e.received_bytes = t;
            }
            if e.received_bytes > 0
                && e.total_bytes.is_none_or(|t| t < e.received_bytes)
            {
                e.total_bytes = Some(e.received_bytes);
            }
        }
        e.state = state;
        e.can_resume = can_resume;
        e.reason = reason;
        match state {
            DownloadState::InProgress => {
                e.last_sample_at = Some(Instant::now());
                e.last_sample_bytes = e.received_bytes;
            }
            DownloadState::Paused => {
                e.clear_live_rate();
            }
            DownloadState::Completed | DownloadState::Canceled | DownloadState::Failed => {
                e.clear_live_rate();
                e.completed_at = Some(now_unix);
            }
        }
        true
    }
    pub fn get(&self, id: u64) -> Option<&DownloadEntry> {
        self.entries.iter().rev().find(|e| e.id == id)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.entries.len() != before
    }

    /// Removes completed, failed and canceled items while preserving active/paused transfers.
    pub fn clear_finished(&mut self) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.state.is_live());
        self.entries.len() != before
    }

    pub fn summary(&self) -> DownloadSummary {
        let mut s = DownloadSummary::default();
        let mut known_total: u64 = 0;
        let mut known_received: u64 = 0;
        for e in &self.entries {
            match e.state {
                DownloadState::InProgress => {
                    s.active += 1;
                    s.transferring = true;
                    s.total_speed_bps = s.total_speed_bps.saturating_add(e.speed_bps);
                    if let Some(total) = e.total_bytes
                        && total > 0
                    {
                        known_total = known_total.saturating_add(total);
                        known_received = known_received.saturating_add(e.received_bytes.min(total));
                    }
                }
                DownloadState::Paused => {
                    s.paused += 1;
                }
                _ => {}
            }
        }
        if known_total > 0 {
            s.progress = Some((known_received as f64 / known_total as f64).clamp(0.0, 1.0) as f32);
        }
        s
    }

    fn trim(&mut self) {
        if self.entries.len() <= MAX_ENTRIES {
            return;
        }
        let mut to_drop = self.entries.len() - MAX_ENTRIES;
        self.entries.retain(|e| {
            if to_drop > 0 && e.state.is_finished() {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }
}

pub fn filename_from_path_or_url(path: &str, url: &str) -> String {
    if let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str())
        && !name.trim().is_empty()
    {
        return name.to_string();
    }
    if let Ok(parsed) = url::Url::parse(url)
        && let Some(seg) = parsed.path_segments().and_then(|mut s| s.next_back())
        && !seg.is_empty()
    {
        return urlencoding::decode(seg)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| seg.to_string());
    }
    "download".to_string()
}

/// System Downloads directory (e.g. `C:\Users\<user>\Downloads`), falling back to the profile dir.
pub fn default_downloads_dir() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|u| u.download_dir().map(PathBuf::from))
        .or_else(|| directories::UserDirs::new().map(|u| u.home_dir().join("Downloads")))
        .unwrap_or_else(|| super::storage::data_dir().join("Downloads"))
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

pub fn format_speed(bps: u64) -> String {
    format!("{}/s", format_bytes(bps))
}

pub fn format_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s left")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m left")
        } else {
            format!("{m}m {s}s left")
        }
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h left")
        } else {
            format!("{h}h {m}m left")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_file_categories() {
        assert_eq!(FileCategory::classify("report.pdf", ""), FileCategory::Document);
        assert_eq!(FileCategory::classify("photo.WEBP", ""), FileCategory::Image);
        assert_eq!(FileCategory::classify("clip.mp4", ""), FileCategory::Media);
        assert_eq!(FileCategory::classify("backup.tar.gz", ""), FileCategory::Archive);
        assert_eq!(FileCategory::classify("setup.exe", ""), FileCategory::App);
        assert_eq!(FileCategory::classify("blob", "image/png"), FileCategory::Image);
        assert_eq!(FileCategory::classify("unknown.xyz", "application/octet-stream"), FileCategory::Other);
    }

    #[test]
    fn formats_sizes_speeds_and_etas() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
        assert_eq!(format_speed(2 * 1024 * 1024), "2.0 MB/s");
        assert_eq!(format_eta(45), "45s left");
        assert_eq!(format_eta(125), "2m 5s left");
        assert_eq!(format_eta(3660), "1h 1m left");
    }

    #[test]
    fn tracks_lifecycle_summary_and_clear_finished() {
        let mut d = Downloads::default();
        d.start(1, "https://example.com/a.zip".into(), r"C:\DL\a.zip".into(), "application/zip".into(), Some(1000), 100);
        d.start(2, "https://example.com/b.iso".into(), r"C:\DL\b.iso".into(), "".into(), Some(2000), 101);
        d.update_progress(1, 500, Some(1000), Instant::now());
        d.update_progress(2, 1000, Some(2000), Instant::now());

        let s = d.summary();
        assert_eq!(s.active, 2);
        assert_eq!(s.paused, 0);
        assert!((s.progress.unwrap() - 0.5).abs() < 0.01);

        d.update_state(1, DownloadState::Completed, 1000, Some(1000), false, None, None, 110);
        d.update_state(2, DownloadState::Paused, 1000, Some(2000), true, Some("Paused".into()), None, 111);
        let s2 = d.summary();
        assert_eq!(s2.active, 0);
        assert_eq!(s2.paused, 1);

        // Clearing finished keeps live (paused) downloads intact.
        assert!(d.clear_finished());
        assert_eq!(d.entries.len(), 1);
        assert_eq!(d.entries[0].id, 2);
    }

    #[test]
    fn extracts_filename_from_path_or_url() {
        assert_eq!(
            filename_from_path_or_url(r"C:\Users\me\Downloads\hello (1).pdf", "https://x.test/f"),
            "hello (1).pdf"
        );
        assert_eq!(
            filename_from_path_or_url("", "https://x.test/files/my%20doc.pdf"),
            "my doc.pdf"
        );
    }

    #[test]
    fn ignores_progress_after_finish_and_backfills_completed_size() {
        let mut d = Downloads::default();
        d.start(
            1,
            "https://motionbgs.com/bound-by-sorrow.3840x2160.mp4".into(),
            r"C:\DL\bound-by-sorrow.3840x2160.mp4".into(),
            "video/mp4".into(),
            Some(19_400_000),
            100,
        );
        assert_eq!(d.get(1).unwrap().extension().as_deref(), Some("MP4"));

        // Completing with 0 reported received bytes still backfills from total_bytes.
        assert!(d.update_state(1, DownloadState::Completed, 0, Some(19_400_000), false, None, None, 105));
        let e = d.get(1).unwrap();
        assert_eq!(e.state, DownloadState::Completed);
        assert_eq!(e.received_bytes, 19_400_000);
        assert_eq!(e.total_bytes, Some(19_400_000));

        // Late throttled progress updates must not mutate a completed entry.
        assert!(!d.update_progress(1, 500, Some(19_400_000), Instant::now()));
        assert_eq!(d.get(1).unwrap().received_bytes, 19_400_000);
        assert_eq!(d.get(1).unwrap().speed_bps, 0);
    }
}
