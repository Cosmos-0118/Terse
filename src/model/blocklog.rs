//! What the shield stopped, for the Ad blocking page. Kept in memory for this run only:
//! nothing about it is written to disk.

use std::collections::VecDeque;

/// Newest entries win once the log is full.
pub const MAX_ENTRIES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// A network request cancelled by a filter.
    Blocked,
    /// A request answered with a harmless stand-in so the page keeps working.
    Replaced,
    /// A window the page tried to open.
    Popup,
    /// A page-initiated jump to another site.
    Redirect,
    Download,
}

impl BlockKind {
    pub const ALL: [BlockKind; 5] = [
        BlockKind::Blocked,
        BlockKind::Replaced,
        BlockKind::Popup,
        BlockKind::Redirect,
        BlockKind::Download,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BlockKind::Blocked => "Blocked",
            BlockKind::Replaced => "Replaced",
            BlockKind::Popup => "Popup",
            BlockKind::Redirect => "Redirect",
            BlockKind::Download => "Download",
        }
    }

    /// Why it was stopped, in plain words.
    pub fn reason(self) -> &'static str {
        match self {
            BlockKind::Blocked => "Matched an ad or tracker filter",
            BlockKind::Replaced => "Swapped for a harmless stand-in",
            BlockKind::Popup => "Unrequested or listed popup",
            BlockKind::Redirect => "Unrequested jump to another site",
            BlockKind::Download => "Unrequested or listed download",
        }
    }
}

/// Readable name of a filter-engine resource type ("xmlhttprequest" -> "XHR").
pub fn resource_label(engine_type: &str) -> &'static str {
    match engine_type {
        "script" => "Script",
        "image" => "Image",
        "stylesheet" => "Stylesheet",
        "font" => "Font",
        "media" => "Media",
        "xmlhttprequest" | "fetch" => "XHR",
        "subdocument" | "document" => "Frame",
        "ping" => "Ping",
        "websocket" => "WebSocket",
        _ => "Other",
    }
}

#[derive(Debug, Clone)]
pub struct BlockEntry {
    /// Unix time, in seconds.
    pub time: u64,
    pub url: String,
    pub host: String,
    pub kind: BlockKind,
    /// What was requested ("Script", "Image", ...); empty when not applicable.
    pub resource: String,
    /// Host of the page that made the request.
    pub page_host: String,
}

#[derive(Debug, Default)]
pub struct BlockLog {
    /// Oldest first.
    entries: VecDeque<BlockEntry>,
}

impl BlockLog {
    pub fn push(&mut self, entry: BlockEntry) {
        if self.entries.len() >= MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Newest first.
    pub fn iter_newest(&self) -> impl Iterator<Item = &BlockEntry> {
        self.entries.iter().rev()
    }

    pub fn count(&self, kind: BlockKind) -> usize {
        self.entries.iter().filter(|e| e.kind == kind).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: u64, kind: BlockKind) -> BlockEntry {
        BlockEntry {
            time: n,
            url: format!("https://ads.example/{n}"),
            host: "ads.example".into(),
            kind,
            resource: "Script".into(),
            page_host: "site.example".into(),
        }
    }

    #[test]
    fn keeps_the_newest_entries() {
        let mut log = BlockLog::default();
        for n in 0..(MAX_ENTRIES as u64 + 5) {
            log.push(entry(n, if n % 2 == 0 { BlockKind::Blocked } else { BlockKind::Popup }));
        }
        assert_eq!(log.len(), MAX_ENTRIES);
        assert_eq!(log.iter_newest().next().unwrap().time, MAX_ENTRIES as u64 + 4);
        assert_eq!(log.iter_newest().last().unwrap().time, 5);
        assert_eq!(log.count(BlockKind::Blocked) + log.count(BlockKind::Popup), MAX_ENTRIES);
        log.clear();
        assert_eq!(log.len(), 0);
    }
}
