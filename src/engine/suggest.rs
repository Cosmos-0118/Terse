//! Async, debounced, cancellable, LRU-cached search suggestions fetcher.
//!
//! Queries the user's configured search engine off the UI thread, caches recent responses
//! in memory so backspacing or retyping is instant, aborts superseded requests on every
//! keystroke, and wakes the UI window only when fresh results for the active query arrive.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use crate::model::settings::SearchEngine;
use crate::platform::wake::Waker;

const DEBOUNCE: Duration = Duration::from_millis(90);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(2500);
const CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_CACHE: usize = 128;
const MAX_SUGGESTIONS: usize = 6;

struct SuggestResponse {
    seq: u64,
    engine: SearchEngine,
    query_lower: String,
    items: Vec<String>,
}

pub struct SuggestClient {
    rt: Handle,
    waker: Waker,
    client: reqwest::Client,
    tx: Sender<SuggestResponse>,
    rx: Receiver<SuggestResponse>,
    seq: u64,
    in_flight: Option<JoinHandle<()>>,
    cache: HashMap<(SearchEngine, String), (Instant, Vec<String>)>,
    lru: VecDeque<(SearchEngine, String)>,
    current_items: Vec<String>,
}

impl SuggestClient {
    pub fn new(rt: Handle, waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(REQUEST_TIMEOUT)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Terse/0.3")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            rt,
            waker,
            client,
            tx,
            rx,
            seq: 0,
            in_flight: None,
            cache: HashMap::new(),
            lru: VecDeque::new(),
            current_items: Vec::new(),
        }
    }

    /// Suggestions currently available for the active query.
    pub fn current(&self) -> &[String] {
        &self.current_items
    }

    /// Cancel any pending network request and clear current remote suggestions.
    pub fn clear(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        if let Some(h) = self.in_flight.take() {
            h.abort();
        }
        self.current_items.clear();
    }

    /// Request suggestions for `query` on `engine`.
    /// Returns `true` if cached results were immediately populated synchronously.
    pub fn request(&mut self, engine: SearchEngine, query: &str) -> bool {
        self.seq = self.seq.wrapping_add(1);
        if let Some(h) = self.in_flight.take() {
            h.abort();
        }

        let trimmed = query.trim();
        let key_q = trimmed.to_ascii_lowercase();
        let key = (engine, key_q.clone());

        if let Some((at, items)) = self.cache.get(&key) {
            if at.elapsed() < CACHE_TTL {
                self.current_items = items.clone();
                return true;
            }
        }

        // Keep prior items cleared so stale results from a different word don't linger,
        // unless the current query is a prefix extension of already-loaded items.
        self.current_items
            .retain(|s| s.to_ascii_lowercase().starts_with(&key_q));

        let seq = self.seq;
        let url = suggest_url(engine, trimmed);
        let client = self.client.clone();
        let tx = self.tx.clone();
        let waker = self.waker;

        self.in_flight = Some(self.rt.spawn(async move {
            tokio::time::sleep(DEBOUNCE).await;
            let Ok(resp) = client.get(&url).send().await else {
                return;
            };
            if !resp.status().is_success() {
                return;
            }
            let Ok(text) = resp.text().await else {
                return;
            };
            let items = parse_opensearch(&text);
            let _ = tx.send(SuggestResponse {
                seq,
                engine,
                query_lower: key_q,
                items,
            });
            waker.wake();
        }));

        false
    }

    /// Drain finished responses. Returns `true` if suggestions for the active query updated.
    pub fn poll(&mut self) -> bool {
        let mut updated = false;
        while let Ok(resp) = self.rx.try_recv() {
            let key = (resp.engine, resp.query_lower);
            self.insert_cache(key, resp.items.clone());
            if resp.seq == self.seq {
                self.current_items = resp.items;
                updated = true;
            }
        }
        updated
    }

    fn insert_cache(&mut self, key: (SearchEngine, String), items: Vec<String>) {
        if !self.cache.contains_key(&key) {
            if self.lru.len() >= MAX_CACHE {
                if let Some(old) = self.lru.pop_front() {
                    self.cache.remove(&old);
                }
            }
            self.lru.push_back(key.clone());
        }
        self.cache.insert(key, (Instant::now(), items));
    }
}

fn suggest_url(engine: SearchEngine, query: &str) -> String {
    let q = urlencoding::encode(query);
    match engine {
        SearchEngine::Google => {
            format!("https://suggestqueries.google.com/complete/search?client=firefox&q={q}")
        }
        SearchEngine::DuckDuckGo => format!("https://duckduckgo.com/ac/?q={q}&type=list"),
        SearchEngine::Bing => format!("https://api.bing.com/osjson.aspx?query={q}"),
        SearchEngine::Brave => format!("https://search.brave.com/api/suggest?q={q}"),
        SearchEngine::Startpage => format!("https://www.startpage.com/osuggestions?q={q}"),
    }
}

/// Parse standard OpenSearch JSON (`["query", ["s1", "s2", ...]]`) or object arrays
/// (`[{"phrase": "s1"}, ...]`).
pub fn parse_opensearch(body: &str) -> Vec<String> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(MAX_SUGGESTIONS);
    if let Some(arr) = val.as_array() {
        // Format A: OpenSearch tuple `[query, [suggestions...]]`
        if let Some(list) = arr.get(1).and_then(|v| v.as_array()) {
            for item in list {
                if out.len() >= MAX_SUGGESTIONS {
                    break;
                }
                if let Some(s) = item.as_str() {
                    let s = s.trim();
                    if !s.is_empty() {
                        out.push(s.to_string());
                    }
                }
            }
            return out;
        }
        // Format B: DuckDuckGo object array `[{"phrase": "..."}]`
        for item in arr {
            if out.len() >= MAX_SUGGESTIONS {
                break;
            }
            if let Some(s) = item.get("phrase").and_then(|v| v.as_str()) {
                let s = s.trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_opensearch_and_ddg_formats() {
        let google = r#"["rust",["rust lang","rust book","rustlings"]]"#;
        assert_eq!(
            parse_opensearch(google),
            vec!["rust lang", "rust book", "rustlings"]
        );

        let ddg_obj = r#"[{"phrase":"terse browser"},{"phrase":"terse definition"}]"#;
        assert_eq!(
            parse_opensearch(ddg_obj),
            vec!["terse browser", "terse definition"]
        );

        assert!(parse_opensearch("not json").is_empty());
    }
}
