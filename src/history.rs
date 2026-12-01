//! Zero-cloud local ring-buffer translation history and starred vocabulary.
//!
//! Persisted exclusively in `%APPDATA%\glosyn\history.json` (never uploaded).
//! Unstarred lookups are capped at `MAX_UNSTARRED` (200) entries; starred
//! vocabulary items are preserved indefinitely and can be exported to Markdown.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{config, languages};

pub const MAX_UNSTARRED: usize = 200;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HistoryEntry {
    pub timestamp: u64,
    pub source: String,
    pub translation: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phonetic: String,
    pub source_lang: String,
    pub target_lang: String,
    pub service: String,
    pub starred: bool,
}

impl Default for HistoryEntry {
    fn default() -> Self {
        Self {
            timestamp: now_secs(),
            source: String::new(),
            translation: String::new(),
            phonetic: String::new(),
            source_lang: "auto".into(),
            target_lang: "zh-HANS".into(),
            service: String::new(),
            starred: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryStore {
    pub entries: Vec<HistoryEntry>,
    #[serde(skip)]
    load_error: Option<String>,
}

/// Publishes a new snapshot only after its atomic disk write succeeds.
pub struct HistoryWriter {
    requests: mpsc::Sender<HistoryRequest>,
    saved: mpsc::Receiver<Result<Arc<HistoryStore>, String>>,
    worker: thread::JoinHandle<()>,
}

enum HistoryRequest {
    Record(HistoryEntry),
    Flush(mpsc::Sender<Result<(), String>>),
}

impl HistoryWriter {
    pub fn new(
        path: PathBuf,
        mut current: Arc<HistoryStore>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let (requests, entries) = mpsc::channel();
        let (completed, saved) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("history-writer".into())
            .spawn(move || {
                let mut pending = Vec::<HistoryEntry>::new();
                let mut last_error = None;
                loop {
                    let first = if pending.is_empty() {
                        match entries.recv() {
                            Ok(cmd) => Some(cmd),
                            Err(_) => break,
                        }
                    } else {
                        match entries.recv_timeout(std::time::Duration::from_secs(1)) {
                            Ok(cmd) => Some(cmd),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    };
                    let mut barrier = None;
                    for cmd in first.into_iter().chain(entries.try_iter()) {
                        match cmd {
                            HistoryRequest::Record(entry) => pending.push(entry),
                            HistoryRequest::Flush(reply) => {
                                barrier = Some(reply);
                                break;
                            }
                        }
                    }
                    let mut status = Ok(());
                    if !pending.is_empty() {
                        let result = current.snapshot(&path).and_then(|mut next| {
                            for entry in &pending {
                                next.record(entry.clone());
                            }
                            next.save_to(&path)?;
                            Ok(Arc::new(next))
                        });
                        match &result {
                            Ok(next) => {
                                current = next.clone();
                                pending.clear();
                            }
                            Err(error) => status = Err(error.clone()),
                        }
                        if status.is_ok() || status.as_ref().err() != last_error.as_ref() {
                            if completed.send(result).is_err() {
                                break;
                            }
                            wake();
                        }
                        last_error = status.as_ref().err().cloned();
                    }
                    if let Some(reply) = barrier {
                        let _ = reply.send(status);
                    }
                }
            })
            .map_err(|e| format!("无法启动历史写入线程：{e}"))?;
        Ok(Self {
            requests,
            saved,
            worker,
        })
    }

    pub fn record(&self, entry: HistoryEntry) -> Result<(), String> {
        self.requests
            .send(HistoryRequest::Record(entry))
            .map_err(|_| "历史写入线程已停止。".into())
    }

    pub fn poll(&self, current: &mut Arc<HistoryStore>) -> Result<(), String> {
        Self::apply(self.saved.try_iter(), current)
    }

    pub fn flush(&self, current: &mut Arc<HistoryStore>) -> Result<(), String> {
        let (reply, ack) = mpsc::channel();
        self.requests
            .send(HistoryRequest::Flush(reply))
            .map_err(|_| "历史写入线程已停止。".to_owned())?;
        let result = ack
            .recv()
            .map_err(|_| "历史写入线程异常退出。".to_owned())?;
        // The barrier's result supersedes any earlier transient errors.
        let _ = self.poll(current);
        result
    }

    pub fn stop(self) -> Result<(), String> {
        drop(self.requests);
        self.worker
            .join()
            .map_err(|_| "历史写入线程异常退出。".to_owned())
    }

    fn apply(
        results: impl IntoIterator<Item = Result<Arc<HistoryStore>, String>>,
        current: &mut Arc<HistoryStore>,
    ) -> Result<(), String> {
        let mut status = Ok(());
        for result in results {
            match result {
                Ok(saved) => {
                    *current = saved;
                    status = Ok(());
                }
                Err(error) => status = Err(error),
            }
        }
        status
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn history_path() -> PathBuf {
    config::data_dir().join("history.json")
}

pub fn vocabulary_export_path() -> PathBuf {
    config::data_dir().join("vocabulary.md")
}

fn same_lookup_key(a_source: &str, a_target: &str, b_source: &str, b_target: &str) -> bool {
    if a_target != b_target {
        return false;
    }
    let a = a_source.trim();
    let b = b_source.trim();
    if a == b {
        return true;
    }
    // Case-insensitive match for plain ASCII words/phrases, while preserving
    // distinct mixed-case code identifiers like `userId` vs `USERID` if needed.
    let plain_words = |s: &str| {
        !s.is_empty()
            && s.len() <= 48
            && s.split([' ', '-', '\'']).all(|word| {
                let mut letters = word.chars();
                letters.next();
                // Preserve camelCase, PascalCase compounds, and acronyms.
                letters.all(|c| c.is_ascii_lowercase())
            })
            && s.chars()
                .all(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | '-' | '\''))
    };
    plain_words(a) && plain_words(b) && a.eq_ignore_ascii_case(b)
}

pub fn format_relative_time(timestamp: u64) -> String {
    let now = now_secs();
    let diff = now.saturating_sub(timestamp);
    if diff < 60 {
        "刚刚".into()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86_400 {
        format!("{}h", diff / 3600)
    } else if diff < 86_400 * 30 {
        format!("{}d", diff / 86_400)
    } else {
        format!("{}mo", diff / (86_400 * 30))
    }
}

impl HistoryStore {
    pub fn load() -> Self {
        Self::load_from(&history_path())
    }

    pub fn load_from(path: &Path) -> Self {
        Self::try_load_from(path).unwrap_or_else(|err| Self {
            entries: Vec::new(),
            load_error: Some(err),
        })
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn snapshot(&self, path: &Path) -> Result<Self, String> {
        if self.load_error.is_some() {
            Self::try_load_from(path)
        } else {
            Ok(self.clone())
        }
    }

    pub fn try_load_from(path: &Path) -> Result<Self, String> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("读取历史记录失败: {e}")),
        };
        serde_json::from_str(&raw).map_err(|e| format!("解析历史记录失败: {e}"))
    }

    pub fn edit<T>(
        &mut self,
        path: &Path,
        change: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        let mut next = self.snapshot(path)?;
        let result = change(&mut next);
        next.save_to(path)?;
        *self = next;
        Ok(result)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        config::atomic_write_str(path, &json, "history", "历史记录")
    }

    /// Merge entries from `other` that are not already present, preserving any
    /// starred status on matching items.
    pub fn merge_missing_from(&mut self, other: &Self) {
        for item in &other.entries {
            if let Some(existing) = self.entries.iter_mut().find(|e| {
                same_lookup_key(&e.source, &e.target_lang, &item.source, &item.target_lang)
            }) {
                existing.starred |= item.starred;
                if existing.phonetic.is_empty() && !item.phonetic.is_empty() {
                    existing.phonetic = item.phonetic.clone();
                }
            } else {
                self.entries.push(item.clone());
            }
        }
        self.entries.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        self.enforce_capacity();
    }

    /// Record or refresh a lookup at the front of the ring buffer, preserving
    /// any existing star and evicting oldest unstarred entries beyond `MAX_UNSTARRED`.
    pub fn record(&mut self, mut incoming: HistoryEntry) {
        incoming.source = incoming.source.trim().to_string();
        incoming.translation = incoming.translation.trim().to_string();
        if incoming.source.is_empty() || incoming.translation.is_empty() {
            return;
        }
        incoming.timestamp = now_secs();

        let mut was_starred = incoming.starred;
        let mut prev_phonetic = String::new();
        self.entries.retain(|existing| {
            let same = same_lookup_key(
                &existing.source,
                &existing.target_lang,
                &incoming.source,
                &incoming.target_lang,
            );
            if same {
                was_starred |= existing.starred;
                if prev_phonetic.is_empty() && !existing.phonetic.is_empty() {
                    prev_phonetic = existing.phonetic.clone();
                }
            }
            !same
        });
        incoming.starred = was_starred;
        if incoming.phonetic.is_empty() {
            incoming.phonetic = prev_phonetic;
        }
        self.entries.insert(0, incoming);
        self.enforce_capacity();
    }

    pub fn lookup(&self, source: &str, target_lang: &str) -> Option<&HistoryEntry> {
        let s = source.trim();
        self.entries
            .iter()
            .find(|e| same_lookup_key(&e.source, &e.target_lang, s, target_lang))
    }

    pub fn is_starred(&self, source: &str, target_lang: &str) -> bool {
        !source.trim().is_empty() && self.lookup(source, target_lang).is_some_and(|e| e.starred)
    }

    /// Toggle starred status for `(source, target_lang)`. If not yet in the store,
    /// inserts `fallback` as starred at the top. Returns the new `starred` state.
    pub fn toggle_star(
        &mut self,
        source: &str,
        target_lang: &str,
        fallback: Option<HistoryEntry>,
    ) -> bool {
        let s = source.trim();
        if s.is_empty() {
            return false;
        }
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| same_lookup_key(&e.source, &e.target_lang, s, target_lang))
        {
            entry.starred = !entry.starred;
            let new_state = entry.starred;
            self.enforce_capacity();
            return new_state;
        }
        if let Some(mut entry) = fallback {
            entry.source = s.to_string();
            entry.starred = true;
            entry.timestamp = now_secs();
            self.entries.insert(0, entry);
            self.enforce_capacity();
            return true;
        }
        false
    }

    /// Remove a single entry matching `(source, target_lang)`.
    pub fn remove(&mut self, source: &str, target_lang: &str) -> bool {
        let s = source.trim();
        let before = self.entries.len();
        self.entries
            .retain(|e| !same_lookup_key(&e.source, &e.target_lang, s, target_lang));
        self.entries.len() != before
    }

    pub fn starred_count(&self) -> usize {
        self.entries.iter().filter(|e| e.starred).count()
    }

    pub fn unstarred_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.starred).count()
    }

    /// Clear unstarred history while keeping starred vocabulary safe.
    pub fn clear_unstarred(&mut self) {
        self.entries.retain(|e| e.starred);
    }

    /// Format all starred entries into clean Obsidian/Anki-ready Markdown.
    pub fn render_starred_markdown(&self) -> String {
        let mut out = String::from("# Glosyn 生词本\n\n");
        let starred: Vec<&HistoryEntry> = self.entries.iter().filter(|e| e.starred).collect();
        if starred.is_empty() {
            out.push_str("_暂无收藏词条_\n");
            return out;
        }
        for item in starred {
            out.push_str("## ");
            out.push_str(&item.source.replace('\n', " "));
            if !item.phonetic.is_empty() {
                out.push_str(&format!("  `/{}/`", item.phonetic));
            }
            out.push('\n');
            out.push_str(&format!(
                "- **释义/译文**（{}）：{}\n\n",
                languages::short_name(&item.target_lang),
                item.translation.replace('\n', "；")
            ));
        }
        out
    }

    pub fn export_starred_markdown(&self) -> Result<(PathBuf, String), String> {
        let md = self.snapshot(&history_path())?.render_starred_markdown();
        let path = vocabulary_export_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建导出目录失败: {e}"))?;
        }
        fs::write(&path, md.as_bytes()).map_err(|e| format!("导出 Markdown 失败: {e}"))?;
        Ok((path, md))
    }

    fn enforce_capacity(&mut self) {
        let mut unstarred_seen = 0usize;
        self.entries.retain(|entry| {
            if entry.starred {
                true
            } else {
                unstarred_seen += 1;
                unstarred_seen <= MAX_UNSTARRED
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_preserves_committed_records_on_failure_and_drains_before_manual_edits() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let entry = |s: &str| HistoryEntry {
            source: s.into(),
            translation: "result".into(),
            ..Default::default()
        };
        let mut store = HistoryStore::default();
        store.edit(&path, |h| h.record(entry("original"))).unwrap();
        let mut current = Arc::new(store);
        let (wake, rx) = mpsc::channel();
        let writer = HistoryWriter::new(path.clone(), current.clone(), move || {
            wake.send(()).unwrap();
        })
        .unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        writer.record(entry("locked")).unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(writer.poll(&mut current).is_err());
        assert!(writer.flush(&mut current).is_err());
        assert_eq!(current.entries.len(), 1);
        drop(locked);
        rx.recv_timeout(Duration::from_secs(4))
            .expect("retry wakes the UI after the file is unlocked");
        writer.poll(&mut current).unwrap();
        assert!(current.lookup("locked", "zh-HANS").is_some());
        writer.record(entry("first")).unwrap();
        writer.record(entry("second")).unwrap();
        writer.flush(&mut current).unwrap();
        writer.stop().unwrap();
        assert_eq!(
            current
                .entries
                .iter()
                .map(|e| e.source.as_str())
                .collect::<Vec<_>>(),
            ["second", "first", "locked", "original"]
        );
        Arc::make_mut(&mut current)
            .edit(&path, |h| h.remove("first", "zh-HANS"))
            .unwrap();
        assert_eq!(HistoryStore::try_load_from(&path).unwrap().entries.len(), 3);
    }

    #[test]
    fn failed_load_retries_before_edit_and_failed_writes_preserve_visible_records() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let entry = |source: &str, starred| HistoryEntry {
            source: source.into(),
            translation: "result".into(),
            starred,
            ..Default::default()
        };
        let mut original = HistoryStore::default();
        original
            .edit(&path, |s| s.record(entry("old", true)))
            .unwrap();
        let lock = || {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap()
        };
        let guard = lock();
        let mut live = HistoryStore::load_from(&path);
        assert!(live.load_error().is_some());
        assert!(
            live.edit(&path, |s| s.record(entry("early", false)))
                .is_err()
        );
        drop(guard);
        live.edit(&path, |s| s.record(entry("new", false))).unwrap();
        let guard = lock();
        assert!(live.edit(&path, HistoryStore::clear_unstarred).is_err());
        assert_eq!(live.entries.len(), 2);
        drop(guard);
        let disk = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(disk.entries.len(), 2);
        assert!(disk.is_starred("old", "zh-HANS"));
    }

    #[test]
    fn deduplicates_preserves_star_and_caps_unstarred_ring_buffer() {
        assert!(!same_lookup_key("userId", "en", "USERID", "en"));
        assert!(same_lookup_key("Hello", "en", "hello", "en"));
        let mut store = HistoryStore::default();
        store.record(HistoryEntry {
            source: "ephemeral".into(),
            translation: "短暂的".into(),
            phonetic: "ɪˈfemərəl".into(),
            starred: true,
            ..Default::default()
        });
        // Re-recording the same word unstarred must keep its existing star and phonetic.
        store.record(HistoryEntry {
            source: "ephemeral".into(),
            translation: "转瞬即逝的".into(),
            starred: false,
            ..Default::default()
        });
        assert_eq!(store.entries.len(), 1);
        assert!(store.is_starred("ephemeral", "zh-HANS"));
        assert_eq!(store.entries[0].phonetic, "ɪˈfemərəl");

        // Overflowing MAX_UNSTARRED evicts oldest unstarred but never evicts starred items.
        for i in 0..(MAX_UNSTARRED + 15) {
            store.record(HistoryEntry {
                source: format!("word_{i}"),
                translation: format!("词_{i}"),
                ..Default::default()
            });
        }
        assert!(store.is_starred("ephemeral", "zh-HANS"));
        assert_eq!(store.entries.len(), MAX_UNSTARRED + 1);

        let md = store.render_starred_markdown();
        assert!(md.contains("ephemeral"));
        assert!(md.contains("/ɪˈfemərəl/"));

        // Case-insensitive lookup for plain English words and single-item removal.
        assert!(store.is_starred("Ephemeral", "zh-HANS"));
        assert!(store.remove("word_200", "zh-HANS"));
        assert!(!store.remove("word_200", "zh-HANS"));
    }
}
