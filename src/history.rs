//! Zero-cloud local ring-buffer translation history and starred vocabulary.
//!
//! Persisted exclusively in `%APPDATA%\glosyn\history.json` (never uploaded).
//! Unstarred lookups are capped at `MAX_UNSTARRED` (200) entries; starred
//! vocabulary items are preserved indefinitely and can be exported to Markdown.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{config, languages};

pub const MAX_UNSTARRED: usize = 200;

const SECS_PER_DAY: u64 = 86_400;
const FSRS_INITIAL_DIFFICULTY: f32 = 5.0;
const FSRS_MIN_DIFFICULTY: f32 = 1.0;
const FSRS_MAX_DIFFICULTY: f32 = 10.0;
const FSRS_INITIAL_STABILITY: f32 = 1.0;
const FSRS_RELEARN_STABILITY: f32 = 0.5;
const FSRS_MAX_STABILITY: f32 = 365.0;
const FSRS_LAPSE_INTERVAL_SECS: u64 = 600;

/// Apply a lightweight FSRS/SM-2 review step while keeping the legacy
/// `review_count`/`mastery`/`last_reviewed_at` fields strictly compatible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewGrade {
    Again,
    Hard,
    Good,
}

impl ReviewGrade {
    #[cfg(test)]
    pub fn from_bool(known: bool) -> Self {
        if known { Self::Good } else { Self::Again }
    }
}

fn apply_fsrs_review(entry: &mut HistoryEntry, grade: ReviewGrade, now: u64) {
    let previous_difficulty = if entry.difficulty > 0.0 {
        entry
            .difficulty
            .clamp(FSRS_MIN_DIFFICULTY, FSRS_MAX_DIFFICULTY)
    } else {
        FSRS_INITIAL_DIFFICULTY
    };
    entry.review_count = entry.review_count.saturating_add(1);
    entry.last_reviewed_at = now;
    match grade {
        ReviewGrade::Good => {
            entry.mastery = entry.mastery.saturating_add(1).min(3);
            let difficulty = (previous_difficulty - 0.3).max(FSRS_MIN_DIFFICULTY);
            let stability = if entry.stability <= 0.0 {
                FSRS_INITIAL_STABILITY
            } else {
                let ease = (11.0 - difficulty) / 5.0;
                (entry.stability * (1.5 + ease * 0.5)).min(FSRS_MAX_STABILITY)
            };
            entry.difficulty = difficulty;
            entry.stability = stability;
            let days = stability.round().max(1.0) as u64;
            entry.next_review_at = now.saturating_add(days.saturating_mul(SECS_PER_DAY));
        }
        ReviewGrade::Hard => {
            entry.mastery = entry.mastery.clamp(1, 3);
            let difficulty = (previous_difficulty + 0.15).min(FSRS_MAX_DIFFICULTY);
            let stability = if entry.stability <= 0.0 {
                1.0
            } else {
                (entry.stability * 1.2).clamp(1.0, FSRS_MAX_STABILITY)
            };
            entry.difficulty = difficulty;
            entry.stability = stability;
            let days = stability.round().max(1.0) as u64;
            entry.next_review_at = now.saturating_add(days.saturating_mul(SECS_PER_DAY));
        }
        ReviewGrade::Again => {
            entry.mastery = 0;
            entry.difficulty = (previous_difficulty + 0.8).min(FSRS_MAX_DIFFICULTY);
            entry.stability = FSRS_RELEARN_STABILITY;
            entry.next_review_at = now.saturating_add(FSRS_LAPSE_INTERVAL_SECS);
        }
    }
}

fn default_lookup_count() -> u32 {
    1
}

fn is_zero_f32(value: &f32) -> bool {
    *value == 0.0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HistoryEntry {
    pub timestamp: u64,
    pub source: String,
    pub translation: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phonetic: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context_sentence: String,
    #[serde(default = "default_lookup_count")]
    pub lookup_count: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_app: String,
    #[serde(default)]
    pub review_count: u32,
    #[serde(default)]
    pub mastery: u8,
    #[serde(default)]
    pub last_reviewed_at: u64,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub stability: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub difficulty: f32,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub next_review_at: u64,
    pub source_lang: String,
    pub target_lang: String,
    pub service: String,
    pub starred: bool,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub star_changed_at: u64,
}

impl Default for HistoryEntry {
    fn default() -> Self {
        Self {
            timestamp: now_secs(),
            source: String::new(),
            translation: String::new(),
            phonetic: String::new(),
            context_sentence: String::new(),
            lookup_count: 1,
            source_app: String::new(),
            review_count: 0,
            mastery: 0,
            last_reviewed_at: 0,
            stability: 0.0,
            difficulty: 0.0,
            next_review_at: 0,
            source_lang: "auto".into(),
            target_lang: "zh-HANS".into(),
            service: String::new(),
            starred: false,
            star_changed_at: 0,
        }
    }
}

impl HistoryEntry {
    fn validate_for_wal(&self) -> Result<(), &'static str> {
        if self.source.trim().is_empty()
            || self.translation.trim().is_empty()
            || self.target_lang.trim().is_empty()
        {
            return Err("历史增量日志缺少原文、译文或目标语言");
        }
        if !self.stability.is_finite() || !self.difficulty.is_finite() {
            return Err("历史增量日志含无效的复习参数");
        }
        Ok(())
    }

    fn set_star(&mut self, starred: bool) {
        self.starred = starred;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.star_changed_at = now.max(self.star_changed_at.saturating_add(1));
    }

    fn merge_star(&mut self, other: &Self) {
        if other.star_changed_at > self.star_changed_at {
            self.starred = other.starred;
            self.star_changed_at = other.star_changed_at;
        } else if other.star_changed_at == self.star_changed_at {
            self.starred |= other.starred;
        }
    }
}

/// Append-only JSONL record for `<history>.wal`. Each record carries the final
/// entry snapshot so replay is deterministic (including timestamps and FSRS state).
#[derive(Debug, Serialize, Deserialize)]
struct WalRecord {
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    base_revision: u64,
    op: WalOperation,
    #[serde(deserialize_with = "deserialize_wal_entry")]
    entry: HistoryEntry,
}

struct UniqueWalFields;

impl<'de> serde::de::Visitor<'de> for UniqueWalFields {
    type Value = serde_json::Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("不含重复字段的历史词条")
    }

    fn visit_map<Map: serde::de::MapAccess<'de>>(
        self,
        mut input: Map,
    ) -> Result<Self::Value, Map::Error> {
        let mut fields = serde_json::Map::new();
        while let Some((name, value)) = input.next_entry()? {
            if fields.insert(name, value).is_some() {
                return Err(serde::de::Error::custom("历史增量日志的词条字段重复"));
            }
        }
        Ok(serde_json::Value::Object(fields))
    }
}

fn deserialize_wal_entry<'de, Deserializer: serde::Deserializer<'de>>(
    deserializer: Deserializer,
) -> Result<HistoryEntry, Deserializer::Error> {
    let value = deserializer.deserialize_map(UniqueWalFields)?;
    for field in [
        "timestamp",
        "source",
        "translation",
        "lookupCount",
        "reviewCount",
        "mastery",
        "lastReviewedAt",
        "sourceLang",
        "targetLang",
        "service",
        "starred",
    ] {
        if value.get(field).is_none() {
            return Err(serde::de::Error::missing_field(field));
        }
    }
    let entry: HistoryEntry = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
    entry.validate_for_wal().map_err(serde::de::Error::custom)?;
    Ok(entry)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WalOperation {
    Put,
    Review,
}

fn next_wal_revision(revision: u64) -> Result<u64, String> {
    revision
        .checked_add(1)
        .ok_or_else(|| "历史增量日志版本溢出。".to_owned())
}

#[derive(Clone, Debug, Default)]
struct HistoryIndex {
    len: usize,
    targets: HashMap<String, HashMap<String, usize>>,
}

impl HistoryIndex {
    fn build(entries: &[Arc<HistoryEntry>]) -> Self {
        let mut index = Self {
            len: entries.len(),
            targets: HashMap::new(),
        };
        for (position, entry) in entries.iter().enumerate() {
            index.insert(entry, position);
        }
        index
    }

    fn insert(&mut self, entry: &HistoryEntry, position: usize) {
        self.targets
            .entry(entry.target_lang.clone())
            .or_default()
            .entry(lookup_source_key(&entry.source).into_owned())
            .or_insert(position);
    }

    /// Update cached lookup positions in place after removing `removed_positions`
    /// and inserting `entry` at the front of the entries vector.
    fn apply_record(&mut self, removed_positions: &[usize], entry: &HistoryEntry, new_len: usize) {
        let remap = |position: usize| -> Option<usize> {
            if removed_positions.contains(&position) {
                return None;
            }
            let removed_before = removed_positions
                .iter()
                .filter(|&&removed| removed < position)
                .count();
            Some(position + 1 - removed_before)
        };
        for target in self.targets.values_mut() {
            target.retain(|_, position| {
                let Some(next) = remap(*position) else {
                    return false;
                };
                *position = next;
                true
            });
        }
        self.insert(entry, 0);
        self.len = new_len;
    }

    fn find(&self, source: &str, target_lang: &str) -> Option<usize> {
        self.targets
            .get(target_lang)?
            .get(lookup_source_key(source).as_ref())
            .copied()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryStore {
    pub entries: Vec<Arc<HistoryEntry>>,
    #[serde(skip_serializing_if = "is_zero_u64")]
    wal_revision: u64,
    #[serde(skip)]
    load_error: Option<String>,
    #[serde(skip)]
    index: RwLock<Option<Arc<HistoryIndex>>>,
}

impl Clone for HistoryStore {
    fn clone(&self) -> Self {
        let cached = self
            .index
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .filter(|index| index.len == self.entries.len())
            .cloned();
        Self {
            entries: self.entries.clone(),
            wal_revision: self.wal_revision,
            load_error: self.load_error.clone(),
            index: RwLock::new(cached),
        }
    }
}

const MAX_PENDING_ENTRIES: usize = 512;
const MAX_PENDING_BYTES: usize = 8 * 1024 * 1024;

struct PendingLookup {
    version: u64,
    entry: HistoryEntry,
    lookup_increment: u32,
}

fn history_entry_bytes(entry: &HistoryEntry) -> usize {
    entry.source.len()
        + entry.translation.len()
        + entry.phonetic.len()
        + entry.context_sentence.len()
        + entry.source_app.len()
        + entry.source_lang.len()
        + entry.target_lang.len()
        + entry.service.len()
}

#[derive(Default)]
struct PendingHistory {
    entries: Vec<PendingLookup>,
    reviews: Vec<(u64, String, String, ReviewGrade)>,
    version: u64,
}

impl PendingHistory {
    fn bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|pending| history_entry_bytes(&pending.entry))
            .sum::<usize>()
            + self
                .reviews
                .iter()
                .map(|(_, source, target, _)| source.len() + target.len())
                .sum::<usize>()
    }

    fn record(&mut self, mut entry: HistoryEntry) -> Result<(), String> {
        entry.validate_for_wal()?;
        entry.source = entry.source.trim().to_owned();
        entry.translation = entry.translation.trim().to_owned();
        let existing = self.entries.iter().position(|pending| {
            same_lookup_key(
                &pending.entry.source,
                &pending.entry.target_lang,
                &entry.source,
                &entry.target_lang,
            )
        });
        let lookup_increment = existing.map_or(1, |index| {
            self.entries[index].lookup_increment.saturating_add(1)
        });
        let old_bytes = if let Some(index) = existing {
            let old = &self.entries[index].entry;
            entry.merge_star(old);
            entry.lookup_count = old.lookup_count.saturating_add(1);
            entry.review_count = entry.review_count.max(old.review_count);
            entry.mastery = entry.mastery.max(old.mastery);
            entry.last_reviewed_at = entry.last_reviewed_at.max(old.last_reviewed_at);
            if entry.stability == 0.0 {
                entry.stability = old.stability;
            }
            if entry.difficulty == 0.0 {
                entry.difficulty = old.difficulty;
            }
            entry.next_review_at = entry.next_review_at.max(old.next_review_at);
            if entry.source_app.is_empty() {
                entry.source_app.clone_from(&old.source_app);
            }
            if entry.phonetic.is_empty() {
                entry.phonetic.clone_from(&old.phonetic);
            }
            if entry.context_sentence.is_empty() {
                entry.context_sentence.clone_from(&old.context_sentence);
            }
            history_entry_bytes(old)
        } else {
            0
        };
        if (existing.is_none() && self.entries.len() + self.reviews.len() >= MAX_PENDING_ENTRIES)
            || self.bytes() - old_bytes + history_entry_bytes(&entry) > MAX_PENDING_BYTES
        {
            return Err(
                "待保存历史已达到容量上限。请解除历史文件占用后重试；当前结果尚未保存。".into(),
            );
        }
        if let Some(index) = existing {
            self.entries.remove(index);
        }
        self.version += 1;
        self.entries.push(PendingLookup {
            version: self.version,
            entry,
            lookup_increment,
        });
        Ok(())
    }

    fn save_review(
        &mut self,
        source: &str,
        target_lang: &str,
        grade: ReviewGrade,
    ) -> Result<(), String> {
        let source = source.trim();
        if source.is_empty() || target_lang.trim().is_empty() {
            return Err("无法保存复习评分：缺少原文或目标语言。".into());
        }
        if self.entries.len() + self.reviews.len() >= MAX_PENDING_ENTRIES
            || self.bytes() + source.len() + target_lang.len() > MAX_PENDING_BYTES
        {
            return Err(
                "待保存历史已达到容量上限。请解除历史文件占用后重试；当前结果尚未保存。".into(),
            );
        }
        self.version += 1;
        self.reviews.push((
            self.version,
            source.to_owned(),
            target_lang.to_owned(),
            grade,
        ));
        Ok(())
    }

    fn acknowledge(&mut self, version: u64, committed: &[(HistoryEntry, u32)]) {
        for pending in self
            .entries
            .iter_mut()
            .filter(|pending| pending.version > version)
        {
            if let Some((_, lookup_increment)) = committed.iter().find(|(entry, _)| {
                same_lookup_key(
                    &pending.entry.source,
                    &pending.entry.target_lang,
                    &entry.source,
                    &entry.target_lang,
                )
            }) {
                pending.lookup_increment = pending
                    .lookup_increment
                    .saturating_sub(*lookup_increment)
                    .max(1);
            }
        }
        self.entries.retain(|pending| pending.version > version);
        self.reviews.retain(|(changed, ..)| *changed > version);
    }
}

#[derive(Default)]
struct HistoryUpdates {
    snapshot: Option<Arc<HistoryStore>>,
    error: Option<String>,
}

#[derive(Clone, Copy)]
struct Timings {
    debounce: Duration,
    retry: Duration,
    idle_exit: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(800),
            retry: Duration::from_secs(1),
            idle_exit: Duration::from_secs(60),
        }
    }
}

type Wake = Arc<Mutex<dyn Fn() + Send>>;

fn notify(wake: &Wake) {
    (wake.lock().unwrap_or_else(|error| error.into_inner()))();
}

type HistoryBarrier = (mpsc::Sender<Result<(), String>>, bool);

const WAL_MAX_LINES: usize = 64;
const WAL_MAX_BYTES: u64 = 32 * 1024;

#[derive(Default)]
struct WalState {
    initialized: bool,
    lines: usize,
    bytes: u64,
    ends_with_newline: bool,
    // Kept open across appends to avoid per-record CreateFile overhead; always
    // closed before compaction removes the WAL.
    file: Option<fs::File>,
}

struct WorkerShared {
    path: PathBuf,
    committed: Mutex<Arc<HistoryStore>>,
    pending: Arc<Mutex<PendingHistory>>,
    barrier: Arc<Mutex<Option<HistoryBarrier>>>,
    saved: Arc<Mutex<HistoryUpdates>>,
    wake: Wake,
    failed: Arc<AtomicBool>,
    state: Weak<Mutex<WriterState>>,
    wal: Mutex<WalState>,
    cleanup_pending: AtomicBool,
    timings: Timings,
}

#[derive(Default)]
struct WriterState {
    requests: Option<mpsc::SyncSender<()>>,
    worker: Option<thread::JoinHandle<()>>,
    stopping: bool,
    exiting: bool,
}

struct HistoryWorkerExit<'a> {
    signals: Option<mpsc::Receiver<()>>,
    barrier: &'a Mutex<Option<HistoryBarrier>>,
    updates: &'a Mutex<HistoryUpdates>,
    wake: &'a Wake,
    failed: &'a AtomicBool,
}

impl Drop for HistoryWorkerExit<'_> {
    fn drop(&mut self) {
        let panicked = thread::panicking();
        if panicked {
            // Publish failure before disconnecting so senders never attempt to join
            // a worker that is still unwinding.
            self.failed.store(true, Ordering::SeqCst);
            self.updates
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .error = Some("历史写入线程异常退出。".into());
        }
        // Disconnect first so no new barrier can be accepted during teardown.
        drop(self.signals.take());
        // A barrier may still be held by the shared mailbox when the worker exits.
        // Explicitly fail it so the UI/background waiter cannot wait forever.
        if let Some((reply, _)) = self
            .barrier
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = reply.send(Err("历史写入线程已停止。".into()));
        }
        if panicked {
            // A failing wake callback must not cause a second panic during unwinding.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                notify(self.wake);
            }));
        }
    }
}

fn spawn_worker(
    shared: Arc<WorkerShared>,
) -> Result<(mpsc::SyncSender<()>, thread::JoinHandle<()>), String> {
    let (requests, signals) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("history-writer".into())
        .spawn(move || run_worker(signals, shared))
        .map_err(|error| format!("无法启动历史写入线程：{error}"))?;
    Ok((requests, worker))
}

fn run_worker(signals: mpsc::Receiver<()>, shared: Arc<WorkerShared>) {
    let exit = HistoryWorkerExit {
        signals: Some(signals),
        barrier: &shared.barrier,
        updates: &shared.saved,
        wake: &shared.wake,
        failed: &shared.failed,
    };
    let signals = exit.signals.as_ref().expect("history signals");
    let timings = shared.timings;
    let mut deadline: Option<Instant> = None;
    let mut idle_deadline = Instant::now() + timings.idle_exit;
    let mut last_error: Option<String> = None;
    loop {
        let reply = shared.barrier.lock().expect("history barrier").take();
        let has_pending = {
            let pending = shared.pending.lock().expect("pending history");
            !pending.entries.is_empty() || !pending.reviews.is_empty()
        };
        if !has_pending {
            deadline = None;
        }
        let now = Instant::now();
        if has_pending && deadline.is_none() {
            deadline = Some(now + timings.debounce);
        }
        let due = reply.is_some() || (has_pending && deadline.is_some_and(|at| now >= at));
        if due {
            let mut status = Ok(());
            if shared.cleanup_pending.load(Ordering::Relaxed) {
                status = remove_wal_file(&wal_path_for(&shared.path));
                if status.is_ok() {
                    shared.cleanup_pending.store(false, Ordering::Relaxed);
                    shared.saved.lock().expect("history updates").error = None;
                } else if has_pending {
                    deadline = Some(Instant::now() + timings.retry);
                }
            }
            if has_pending && status.is_ok() {
                let (version, batch, reviews) = {
                    let pending = shared.pending.lock().expect("pending history");
                    (
                        pending.version,
                        pending
                            .entries
                            .iter()
                            .map(|pending| (pending.entry.clone(), pending.lookup_increment))
                            .collect::<Vec<_>>(),
                        pending
                            .reviews
                            .iter()
                            .map(|(_, source, target, known)| {
                                (source.clone(), target.clone(), *known)
                            })
                            .collect::<Vec<_>>(),
                    )
                };
                let base = shared.committed.lock().expect("committed history").clone();
                let result = base.snapshot(&shared.path).and_then(|mut next| {
                    let base_revision = next.wal_revision;
                    let mut records = Vec::with_capacity(batch.len() + reviews.len());
                    for (entry, lookup_increment) in &batch {
                        if let Some(recorded) =
                            next.record_with_lookup_increment(entry.clone(), *lookup_increment)
                        {
                            records.push(WalRecord {
                                base_revision,
                                op: WalOperation::Put,
                                entry: recorded.clone(),
                            });
                        }
                    }
                    for (source, target, grade) in reviews {
                        if let Some(entry) = next.record_review_tracked(&source, &target, grade)? {
                            records.push(WalRecord {
                                base_revision,
                                op: WalOperation::Review,
                                entry,
                            });
                        }
                    }
                    if !records.is_empty() {
                        next.wal_revision = next_wal_revision(base_revision)?;
                    }
                    let cleanup_error =
                        commit_snapshot(&next, &shared.path, &records, &shared.wal)?;
                    Ok((Arc::new(next), cleanup_error))
                });
                match result {
                    Ok((next, cleanup_error)) => {
                        *shared.committed.lock().expect("committed history") = next.clone();
                        let remaining = {
                            let mut pending = shared.pending.lock().expect("pending history");
                            pending.acknowledge(version, &batch);
                            !pending.entries.is_empty() || !pending.reviews.is_empty()
                        };
                        let mut saved = shared.saved.lock().expect("history updates");
                        saved.snapshot = Some(next);
                        saved.error.clone_from(&cleanup_error);
                        if let Some(error) = cleanup_error {
                            shared.cleanup_pending.store(true, Ordering::Relaxed);
                            status = Err(error);
                        }
                        drop(saved);
                        deadline = remaining.then(|| Instant::now() + timings.debounce);
                    }
                    Err(error) => {
                        shared.saved.lock().expect("history updates").error = Some(error.clone());
                        status = Err(error);
                        deadline = Some(Instant::now() + timings.retry);
                    }
                }
                if status.is_ok() || status.as_ref().err() != last_error.as_ref() {
                    notify(&shared.wake);
                }
                last_error = status.as_ref().err().cloned();
            }
            idle_deadline = Instant::now() + timings.idle_exit;
            if let Some((reply, notify_ui)) = reply {
                let _ = reply.send(status);
                if notify_ui {
                    notify(&shared.wake);
                }
            }
            continue;
        }
        let wait = if let Some(deadline) = deadline {
            deadline.saturating_duration_since(Instant::now())
        } else {
            idle_deadline.saturating_duration_since(Instant::now())
        };
        if wait.is_zero() {
            if has_pending {
                continue;
            }
            let keep_running = match shared.state.upgrade() {
                None => false,
                Some(state) => {
                    let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
                    if state.stopping {
                        false
                    } else {
                        let barrier_pending = shared
                            .barrier
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .is_some();
                        let pending_left = {
                            let pending = shared
                                .pending
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            !pending.entries.is_empty() || !pending.reviews.is_empty()
                        };
                        if barrier_pending || pending_left {
                            true
                        } else {
                            state.exiting = true;
                            false
                        }
                    }
                }
            };
            if !keep_running {
                break;
            }
            idle_deadline = Instant::now() + timings.idle_exit;
            continue;
        }
        match signals.recv_timeout(wait) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Publishes a new snapshot only after its atomic disk write succeeds.
pub struct HistoryWriter {
    shared: Arc<WorkerShared>,
    state: Arc<Mutex<WriterState>>,
}

impl HistoryWriter {
    pub fn new(
        path: PathBuf,
        current: Arc<HistoryStore>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::with_timings(path, current, wake, Timings::default())
    }

    #[cfg(test)]
    pub(crate) fn hold_after_first_write(
        path: PathBuf,
        current: Arc<HistoryStore>,
        entry: HistoryEntry,
    ) -> (Self, mpsc::Sender<()>) {
        let (written, on_write) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let first = AtomicBool::new(true);
        let writer = Self::with_timings(
            path,
            current,
            move || {
                if first.swap(false, Ordering::Relaxed) {
                    written.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            },
            Timings {
                debounce: Duration::ZERO,
                ..Timings::default()
            },
        )
        .unwrap();
        writer.record(entry).unwrap();
        on_write.recv_timeout(Duration::from_secs(3)).unwrap();
        (writer, release)
    }

    fn with_timings(
        path: PathBuf,
        current: Arc<HistoryStore>,
        wake: impl Fn() + Send + 'static,
        timings: Timings,
    ) -> Result<Self, String> {
        let pending = Arc::new(Mutex::new(PendingHistory::default()));
        let barrier = Arc::new(Mutex::new(None));
        let saved = Arc::new(Mutex::new(HistoryUpdates::default()));
        let failed = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(WriterState::default()));
        let shared = Arc::new(WorkerShared {
            path,
            committed: Mutex::new(current),
            pending,
            barrier,
            saved,
            wake: Arc::new(Mutex::new(wake)),
            failed,
            state: Arc::downgrade(&state),
            wal: Mutex::new(WalState::default()),
            cleanup_pending: AtomicBool::new(false),
            timings,
        });
        let (requests, worker) = spawn_worker(shared.clone())?;
        {
            let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
            state.requests = Some(requests);
            state.worker = Some(worker);
        }
        Ok(Self { shared, state })
    }

    fn signal(&self) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.stopping {
            return Err("历史写入线程已停止。".into());
        }
        if self.shared.failed.load(Ordering::SeqCst) {
            return Err("历史写入线程异常退出。".into());
        }
        if !state.exiting
            && let Some(requests) = state.requests.as_ref()
        {
            match requests.try_send(()) {
                Ok(()) | Err(mpsc::TrySendError::Full(())) => return Ok(()),
                Err(mpsc::TrySendError::Disconnected(())) => (),
            }
        }
        self.restart_worker_locked(&mut state)?;
        let requests = state.requests.as_ref().expect("restarted history requests");
        match requests.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(())) => Err("历史写入线程已停止。".into()),
        }
    }

    fn restart_worker_locked(&self, state: &mut WriterState) -> Result<(), String> {
        state.requests.take();
        if let Some(worker) = state.worker.take()
            && worker.join().is_err()
        {
            self.shared.failed.store(true, Ordering::SeqCst);
            return Err("历史写入线程异常退出。".into());
        }
        if self.shared.failed.load(Ordering::SeqCst) {
            return Err("历史写入线程异常退出。".into());
        }
        let (requests, worker) = spawn_worker(self.shared.clone())?;
        state.exiting = false;
        state.requests = Some(requests);
        state.worker = Some(worker);
        Ok(())
    }

    pub fn record(&self, entry: HistoryEntry) -> Result<(), String> {
        if self.shared.failed.load(Ordering::SeqCst) {
            return Err("历史写入线程异常退出。".into());
        }
        self.shared
            .pending
            .lock()
            .expect("pending history")
            .record(entry)?;
        self.signal()
    }

    #[cfg(test)]
    pub fn save_review(&self, source: &str, target_lang: &str, known: bool) -> Result<(), String> {
        self.save_review_grade(source, target_lang, ReviewGrade::from_bool(known))
    }

    pub fn save_review_grade(
        &self,
        source: &str,
        target_lang: &str,
        grade: ReviewGrade,
    ) -> Result<(), String> {
        if self.shared.failed.load(Ordering::SeqCst) {
            return Err("历史写入线程异常退出。".into());
        }
        if let Some(entry) = self
            .shared
            .committed
            .lock()
            .expect("committed history")
            .lookup(source, target_lang)
        {
            entry.validate_for_wal()?;
        }
        self.shared
            .pending
            .lock()
            .expect("pending history")
            .save_review(source, target_lang, grade)?;
        self.signal()
    }

    pub fn poll(&self, current: &mut Arc<HistoryStore>) -> Result<(), String> {
        let mut saved = self.shared.saved.lock().expect("history updates");
        if let Some(snapshot) = saved.snapshot.take() {
            *current = snapshot;
        }
        saved.error.take().map_or(Ok(()), Err)
    }

    pub fn begin_flush(&self) -> Result<mpsc::Receiver<Result<(), String>>, String> {
        self.request_flush(true)
    }

    fn request_flush(&self, notify: bool) -> Result<mpsc::Receiver<Result<(), String>>, String> {
        let (reply, ack) = mpsc::channel();
        {
            let mut barrier = self.shared.barrier.lock().expect("history barrier");
            if barrier.is_some() {
                return Err("已有历史保存请求，请稍候重试。".into());
            }
            *barrier = Some((reply, notify));
        }
        if let Err(error) = self.signal() {
            self.shared.barrier.lock().expect("history barrier").take();
            return Err(error);
        }
        Ok(ack)
    }

    /// Blocking barrier for background operations and tests, never a UI wait.
    pub fn flush(&self, current: &mut Arc<HistoryStore>) -> Result<(), String> {
        let result = self
            .request_flush(false)?
            .recv()
            .map_err(|_| "历史写入线程异常退出。".to_owned())?;
        result.and(self.poll(current))
    }

    pub fn stop(self) -> Result<(), String> {
        let worker = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.stopping = true;
            state.requests.take();
            state.worker.take()
        };
        match worker {
            Some(worker) => worker.join().map_err(|_| "历史写入线程异常退出。".into()),
            None => Err("历史写入线程已停止。".into()),
        }
    }

    #[cfg(test)]
    fn worker_finished(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .worker
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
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

/// Incremental append-only log path paired with `path` (`history.json` -> `history.json.wal`).
pub fn wal_path_for(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".wal");
    PathBuf::from(name)
}

fn remove_wal_file(wal: &Path) -> Result<(), String> {
    match fs::remove_file(wal) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("历史快照已保存，但清理历史增量日志失败: {e}")),
    }
}

fn reset_wal_state(wal_state: &Mutex<WalState>) {
    *wal_state.lock().unwrap_or_else(|error| error.into_inner()) = WalState {
        initialized: true,
        lines: 0,
        bytes: 0,
        ends_with_newline: true,
        file: None,
    };
}

fn read_wal_state(wal: &Path) -> Result<WalState, String> {
    match fs::read(wal) {
        Ok(bytes) => Ok(WalState {
            initialized: true,
            lines: bytes
                .split(|&byte| byte == b'\n')
                .filter(|line| !line.is_empty())
                .count(),
            bytes: bytes.len() as u64,
            ends_with_newline: bytes.is_empty() || bytes.last() == Some(&b'\n'),
            file: None,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(WalState {
            initialized: true,
            lines: 0,
            bytes: 0,
            ends_with_newline: true,
            file: None,
        }),
        Err(e) => Err(format!("读取历史增量日志失败: {e}")),
    }
}

fn sync_wal_state(state: &mut WalState, wal: &Path) -> Result<(), String> {
    match fs::metadata(wal) {
        Ok(metadata) => {
            if !state.initialized || metadata.len() != state.bytes {
                *state = read_wal_state(wal)?;
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            *state = WalState {
                initialized: true,
                lines: 0,
                bytes: 0,
                ends_with_newline: true,
                file: None,
            };
            Ok(())
        }
        Err(e) => Err(format!("读取历史增量日志失败: {e}")),
    }
}

fn encode_wal_records(records: &[WalRecord]) -> Result<Vec<u8>, String> {
    let mut buffer = Vec::with_capacity(records.len() * 256);
    for record in records {
        serde_json::to_writer(&mut buffer, record)
            .map_err(|e| format!("序列化历史增量失败: {e}"))?;
        buffer.push(b'\n');
    }
    Ok(buffer)
}

/// Append records to `<path>.wal` when incremental persistence is eligible.
/// Returns `Ok(false)` when the caller must compact to the base file instead.
fn try_append_wal(
    path: &Path,
    records: &[WalRecord],
    wal_state: &Mutex<WalState>,
) -> Result<bool, String> {
    // Preserve the existing failure contract when `history.json` is locked or read-only:
    // WAL appends only proceed while the base file exists and is writable.
    let _base = match fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(_) => return Ok(false),
    };
    let wal = wal_path_for(path);
    let mut state = wal_state.lock().unwrap_or_else(|error| error.into_inner());
    sync_wal_state(&mut state, &wal)?;
    if !state.ends_with_newline {
        return Ok(false);
    }
    let buffer = encode_wal_records(records)?;
    let next_bytes = state.bytes + buffer.len() as u64;
    let next_lines = state.lines + records.len();
    if next_lines >= WAL_MAX_LINES || next_bytes >= WAL_MAX_BYTES {
        return Ok(false);
    }
    if state.file.is_none() {
        state.file = Some(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&wal)
                .map_err(|e| format!("打开历史增量日志失败: {e}"))?,
        );
    }
    let file = state.file.as_mut().expect("wal file opened above");
    file.write_all(&buffer)
        .map_err(|e| format!("写入历史增量日志失败: {e}"))?;
    file.sync_data()
        .map_err(|e| format!("刷新历史增量日志失败: {e}"))?;
    state.lines = next_lines;
    state.bytes = next_bytes;
    state.ends_with_newline = true;
    Ok(true)
}

fn close_wal_file(wal_state: &Mutex<WalState>) {
    wal_state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .file = None;
}

fn commit_snapshot(
    next: &HistoryStore,
    path: &Path,
    records: &[WalRecord],
    wal_state: &Mutex<WalState>,
) -> Result<Option<String>, String> {
    for record in records {
        record.entry.validate_for_wal()?;
    }
    if records.is_empty() && path.exists() {
        return Ok(None);
    }
    if !records.is_empty() && try_append_wal(path, records, wal_state)? {
        return Ok(None);
    }
    // Windows cannot delete a file while another handle is open, so release
    // the cached append handle before removing the WAL on compaction.
    close_wal_file(wal_state);
    next.write_snapshot(path)?;
    reset_wal_state(wal_state);
    Ok(remove_wal_file(&wal_path_for(path)).err())
}

pub fn vocabulary_export_path() -> PathBuf {
    config::data_dir().join("vocabulary.md")
}

pub fn vocabulary_anki_export_path() -> PathBuf {
    config::data_dir().join("vocabulary-anki.tsv")
}

fn is_plain_lookup_word(s: &str) -> bool {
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
}

fn lookup_source_key(source: &str) -> Cow<'_, str> {
    let source = source.trim();
    if source.bytes().any(|byte| byte.is_ascii_uppercase()) && is_plain_lookup_word(source) {
        Cow::Owned(source.to_ascii_lowercase())
    } else {
        Cow::Borrowed(source)
    }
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
    a.eq_ignore_ascii_case(b) && is_plain_lookup_word(a) && is_plain_lookup_word(b)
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
            load_error: Some(err),
            ..Self::default()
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
        let mut store = match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("解析历史记录失败: {e}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(format!("读取历史记录失败: {e}")),
        };
        store.replay_wal(&wal_path_for(path))?;
        Ok(store)
    }

    pub fn edit<T>(
        &mut self,
        path: &Path,
        change: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        let (result, cleanup) = self.try_edit(path, |store| Ok(change(store)))?;
        cleanup.map(|()| result)
    }

    pub(crate) fn try_edit<T>(
        &mut self,
        path: &Path,
        change: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<(T, Result<(), String>), String> {
        let mut next = self.snapshot(path)?;
        let result = change(&mut next)?;
        next.write_snapshot(path)?;
        *self = next;
        Ok((result, remove_wal_file(&wal_path_for(path))))
    }

    /// Atomically rewrite the full base snapshot and remove any incremental WAL.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        self.compact_to(path)
    }

    /// Force full compaction: atomically write `path` and safely delete `<path>.wal`.
    pub fn compact_to(&self, path: &Path) -> Result<(), String> {
        self.write_snapshot(path)?;
        remove_wal_file(&wal_path_for(path))
    }

    fn write_snapshot(&self, path: &Path) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        crate::atomic_file::write_text(path, &json, "history", "历史记录")
    }

    fn replay_wal(&mut self, wal: &Path) -> Result<(), String> {
        let bytes = match fs::read(wal) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("读取历史增量日志失败: {e}")),
        };
        let checkpoint = self.wal_revision;
        let mut previous_batch = None;
        for (index, line) in bytes.split_inclusive(|&byte| byte == b'\n').enumerate() {
            if line == b"\n" || line == b"\r\n" {
                continue;
            }
            let record = match serde_json::from_slice::<WalRecord>(line) {
                Ok(record) => record,
                Err(error) if !line.ends_with(b"\n") && error.is_eof() => break,
                Err(error) => {
                    return Err(format!("解析历史增量日志第 {} 行失败: {error}", index + 1));
                }
            };
            if record.base_revision > self.wal_revision
                || previous_batch.is_some_and(|batch| record.base_revision < batch)
            {
                return Err("历史增量日志与快照不连续，请检查备份文件。".into());
            }
            previous_batch = Some(record.base_revision);
            if record.base_revision < checkpoint {
                continue;
            }
            self.wal_revision = self
                .wal_revision
                .max(next_wal_revision(record.base_revision)?);
            match record.op {
                WalOperation::Put => self.apply_wal_put(record.entry),
                WalOperation::Review => self.apply_wal_review(record.entry),
            }
        }
        Ok(())
    }

    fn apply_wal_put(&mut self, mut entry: HistoryEntry) {
        entry.source = entry.source.trim().to_owned();
        entry.translation = entry.translation.trim().to_owned();
        let mut removed_positions = Vec::new();
        for (position, existing) in self.entries.iter().enumerate() {
            if same_lookup_key(
                &existing.source,
                &existing.target_lang,
                &entry.source,
                &entry.target_lang,
            ) {
                removed_positions.push(position);
            }
        }
        self.insert_record(entry, &removed_positions);
    }

    fn insert_record(&mut self, entry: HistoryEntry, removed_positions: &[usize]) {
        let old_len = self.entries.len();
        for &position in removed_positions.iter().rev() {
            self.entries.remove(position);
        }
        self.entries.insert(0, Arc::new(entry));
        if self.trim_unstarred() {
            self.invalidate_index();
        } else {
            self.update_index_after_record(old_len, removed_positions);
        }
    }

    fn apply_wal_review(&mut self, entry: HistoryEntry) {
        if let Some(existing) = self.entries.iter_mut().find(|existing| {
            same_lookup_key(
                &existing.source,
                &existing.target_lang,
                &entry.source,
                &entry.target_lang,
            )
        }) {
            *existing = Arc::new(entry);
        }
    }

    fn invalidate_index(&mut self) {
        *self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

    fn update_index_after_record(&self, old_len: usize, removed_positions: &[usize]) {
        let mut guard = self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let Some(current) = guard.as_ref() else {
            return;
        };
        if current.len != old_len {
            *guard = None;
            return;
        }
        if Arc::strong_count(current) > 1 {
            // Another store (for example an older committed snapshot) still
            // shares this index, so update a private copy instead of clearing
            // it and paying a full rebuild on the next lookup.
            let mut copy = current.as_ref().clone();
            copy.apply_record(removed_positions, &self.entries[0], self.entries.len());
            *guard = Some(Arc::new(copy));
            return;
        }
        if let Some(index) = guard.as_mut().and_then(Arc::get_mut) {
            index.apply_record(removed_positions, &self.entries[0], self.entries.len());
        }
    }

    fn cached_index(&self) -> Arc<HistoryIndex> {
        if let Some(index) = self
            .index
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            && index.len == self.entries.len()
        {
            return index.clone();
        }
        let rebuilt = Arc::new(HistoryIndex::build(&self.entries));
        *self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(rebuilt.clone());
        rebuilt
    }

    fn lookup_indexed(&self, source: &str, target_lang: &str) -> Option<&HistoryEntry> {
        let s = source.trim();
        let index = self.cached_index();
        let position = index.find(s, target_lang)?;
        if let Some(entry) = self.entries.get(position)
            && same_lookup_key(&entry.source, &entry.target_lang, s, target_lang)
        {
            return Some(entry);
        }
        let rebuilt = Arc::new(HistoryIndex::build(&self.entries));
        let position = rebuilt.find(s, target_lang)?;
        *self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(rebuilt);
        self.entries.get(position).map(Arc::as_ref)
    }

    /// Merge missing entries, keeping starred status and the latest review
    /// snapshot on matching items. Equal review times keep the destination.
    pub fn merge_missing_from(&mut self, other: &Self) {
        let mut index = HistoryIndex::build(&self.entries);
        for item in &other.entries {
            if let Some(position) = index.find(&item.source, &item.target_lang) {
                let existing = Arc::make_mut(&mut self.entries[position]);
                let newer_translation = (item.timestamp, item.lookup_count)
                    > (existing.timestamp, existing.lookup_count)
                    || (item.timestamp == existing.timestamp
                        && item.starred
                        && item.star_changed_at > existing.star_changed_at);
                if newer_translation && !item.translation.is_empty() {
                    existing.timestamp = item.timestamp;
                    existing.translation.clone_from(&item.translation);
                    existing.service.clone_from(&item.service);
                    existing.source_lang.clone_from(&item.source_lang);
                }
                existing.merge_star(item);
                existing.lookup_count = existing.lookup_count.max(item.lookup_count);
                if item.last_reviewed_at > existing.last_reviewed_at {
                    existing.review_count = item.review_count;
                    existing.mastery = item.mastery;
                    existing.last_reviewed_at = item.last_reviewed_at;
                    existing.stability = item.stability;
                    existing.difficulty = item.difficulty;
                    existing.next_review_at = item.next_review_at;
                }
                if existing.source_app.is_empty() && !item.source_app.is_empty() {
                    existing.source_app.clone_from(&item.source_app);
                }
                if existing.phonetic.is_empty() && !item.phonetic.is_empty() {
                    existing.phonetic = item.phonetic.clone();
                }
                if existing.context_sentence.is_empty() && !item.context_sentence.is_empty() {
                    existing.context_sentence.clone_from(&item.context_sentence);
                }
            } else {
                index.insert(item, self.entries.len());
                self.entries.push(item.clone());
            }
        }
        self.entries.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        self.enforce_capacity();
    }

    /// Record or refresh a lookup at the front of the ring buffer, preserving
    /// any existing star and evicting oldest unstarred entries beyond `MAX_UNSTARRED`.
    #[cfg(test)]
    pub fn record(&mut self, incoming: HistoryEntry) {
        self.record_with_lookup_increment(incoming, 1);
    }

    fn record_with_lookup_increment(
        &mut self,
        mut incoming: HistoryEntry,
        lookup_increment: u32,
    ) -> Option<&HistoryEntry> {
        incoming.source = incoming.source.trim().to_string();
        incoming.translation = incoming.translation.trim().to_string();
        if incoming.source.is_empty() || incoming.translation.is_empty() {
            return None;
        }
        incoming.timestamp = now_secs();

        let mut removed_positions = Vec::new();
        let mut lookup_count = incoming.lookup_count.max(1);
        let mut source_app = String::new();
        let mut prev_phonetic = String::new();
        let mut prev_context = String::new();
        let mut review_count = incoming.review_count;
        let mut mastery = incoming.mastery;
        let mut last_reviewed_at = incoming.last_reviewed_at;
        let mut stability = incoming.stability;
        let mut difficulty = incoming.difficulty;
        let mut next_review_at = incoming.next_review_at;
        for (position, existing) in self.entries.iter().enumerate() {
            let same = same_lookup_key(
                &existing.source,
                &existing.target_lang,
                &incoming.source,
                &incoming.target_lang,
            );
            if same {
                removed_positions.push(position);
                incoming.merge_star(existing);
                lookup_count =
                    lookup_count.max(existing.lookup_count.saturating_add(lookup_increment));
                review_count = review_count.max(existing.review_count);
                mastery = mastery.max(existing.mastery);
                last_reviewed_at = last_reviewed_at.max(existing.last_reviewed_at);
                if stability == 0.0 {
                    stability = existing.stability;
                }
                if difficulty == 0.0 {
                    difficulty = existing.difficulty;
                }
                next_review_at = next_review_at.max(existing.next_review_at);
                if source_app.is_empty() {
                    source_app.clone_from(&existing.source_app);
                }
                if prev_phonetic.is_empty() && !existing.phonetic.is_empty() {
                    prev_phonetic = existing.phonetic.clone();
                }
                if prev_context.is_empty() && !existing.context_sentence.is_empty() {
                    prev_context.clone_from(&existing.context_sentence);
                }
            }
        }
        incoming.lookup_count = lookup_count;
        incoming.review_count = review_count;
        incoming.mastery = mastery;
        incoming.last_reviewed_at = last_reviewed_at;
        incoming.stability = stability;
        incoming.difficulty = difficulty;
        incoming.next_review_at = next_review_at;
        if incoming.source_app.is_empty() {
            incoming.source_app = source_app;
        }
        if incoming.phonetic.is_empty() {
            incoming.phonetic = prev_phonetic;
        }
        if incoming.context_sentence.is_empty() {
            incoming.context_sentence = prev_context;
        }
        self.insert_record(incoming, &removed_positions);
        Some(&self.entries[0])
    }

    #[cfg(test)]
    pub fn record_review(&mut self, source: &str, target_lang: &str, known: bool) -> bool {
        self.record_review_grade(source, target_lang, ReviewGrade::from_bool(known))
    }

    // Kept as public API for callers/tests; the background writer uses
    // `record_review_tracked` so it can persist the resulting entry snapshot.
    #[allow(dead_code)]
    pub fn record_review_grade(
        &mut self,
        source: &str,
        target_lang: &str,
        grade: ReviewGrade,
    ) -> bool {
        matches!(
            self.record_review_tracked(source, target_lang, grade),
            Ok(Some(_))
        )
    }

    fn record_review_tracked(
        &mut self,
        source: &str,
        target_lang: &str,
        grade: ReviewGrade,
    ) -> Result<Option<HistoryEntry>, &'static str> {
        let source = source.trim();
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| same_lookup_key(&entry.source, &entry.target_lang, source, target_lang))
        else {
            return Ok(None);
        };
        entry.validate_for_wal()?;
        let entry = Arc::make_mut(entry);
        apply_fsrs_review(entry, grade, now_secs());
        Ok(Some(entry.clone()))
    }

    pub fn flashcard_deck(&self, limit: usize) -> Vec<HistoryEntry> {
        self.flashcard_deck_at(limit, now_secs())
    }

    fn flashcard_deck_at(&self, limit: usize, now: u64) -> Vec<HistoryEntry> {
        let mut deck: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.starred && entry.validate_for_wal().is_ok())
            .map(Arc::as_ref)
            .collect();
        deck.sort_by(|left, right| {
            let left_due = left.next_review_at == 0 || left.next_review_at <= now;
            let right_due = right.next_review_at == 0 || right.next_review_at <= now;
            right_due
                .cmp(&left_due)
                .then_with(|| left.mastery.cmp(&right.mastery))
                .then_with(|| left.next_review_at.cmp(&right.next_review_at))
                .then_with(|| left.last_reviewed_at.cmp(&right.last_reviewed_at))
                .then_with(|| right.lookup_count.cmp(&left.lookup_count))
        });
        deck.into_iter().take(limit).cloned().collect()
    }

    pub fn lookup(&self, source: &str, target_lang: &str) -> Option<&HistoryEntry> {
        self.lookup_indexed(source, target_lang)
    }

    pub fn search_indices(&self, query: &str, starred_only: bool) -> Vec<usize> {
        let normalized = query.trim().to_lowercase();
        let tokens: Vec<&str> = normalized.split_whitespace().collect();
        if tokens.is_empty() {
            return self
                .entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| (!starred_only || entry.starred).then_some(index))
                .collect();
        }
        let mut ranked: Vec<(u32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !starred_only || entry.starred)
            .filter_map(|(index, entry)| {
                entry_match_tier(entry, &tokens).map(|score| (score, index))
            })
            .collect();
        ranked.sort_by_key(|&(score, index)| (score, index));
        ranked.into_iter().map(|(_, index)| index).collect()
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
            let entry = Arc::make_mut(entry);
            entry.set_star(!entry.starred);
            if entry.starred
                && let Some(current) = fallback
            {
                entry.translation = current.translation;
                entry.service = current.service;
                entry.source_lang = current.source_lang;
                if !current.phonetic.is_empty() {
                    entry.phonetic = current.phonetic;
                }
            }
            let new_state = entry.starred;
            self.enforce_capacity();
            return new_state;
        }
        if let Some(mut entry) = fallback {
            entry.source = s.to_string();
            entry.set_star(true);
            entry.timestamp = now_secs();
            self.entries.insert(0, Arc::new(entry));
            self.enforce_capacity();
            return true;
        }
        false
    }

    #[cfg(test)]
    pub fn remove(&mut self, source: &str, target_lang: &str) -> bool {
        self.take_entry(source, target_lang).is_ok()
    }

    pub(crate) fn take_entry(
        &mut self,
        source: &str,
        target_lang: &str,
    ) -> Result<(usize, Arc<HistoryEntry>), String> {
        let index = self
            .entries
            .iter()
            .position(|entry| {
                same_lookup_key(&entry.source, &entry.target_lang, source, target_lang)
            })
            .ok_or("该记录已移除，请刷新历史。")?;
        let entry = self.entries.remove(index);
        self.invalidate_index();
        Ok((index, entry))
    }

    pub(crate) fn restore_entry(
        &mut self,
        index: usize,
        entry: Arc<HistoryEntry>,
    ) -> Result<(), String> {
        if self.lookup(&entry.source, &entry.target_lang).is_some() {
            return Err("已有同一词条，请核对当前记录。".into());
        }
        if !entry.starred && self.unstarred_count() >= MAX_UNSTARRED {
            return Err("历史已满，请先腾出一条记录的位置。".into());
        }
        self.entries.insert(index.min(self.entries.len()), entry);
        self.invalidate_index();
        Ok(())
    }

    pub fn starred_count(&self) -> usize {
        self.entries.iter().filter(|e| e.starred).count()
    }

    pub fn unstarred_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.starred).count()
    }

    /// Clear unstarred history while keeping starred vocabulary safe.
    pub fn clear_unstarred(&mut self) {
        let before = self.entries.len();
        self.entries.retain(|e| e.starred);
        if self.entries.len() != before {
            self.invalidate_index();
        }
    }

    /// Format all starred entries into clean Obsidian/Anki-ready Markdown.
    #[cfg(test)]
    pub fn render_starred_markdown(&self) -> String {
        self.render_starred_markdown_with_context(true)
    }

    pub fn render_starred_markdown_with_context(&self, include_context: bool) -> String {
        let mut out = String::from("# Glosyn 生词本\n\n");
        let starred: Vec<_> = self.entries.iter().filter(|e| e.starred).collect();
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
                "- **释义/译文**（{}）：{}\n",
                languages::short_name(&item.target_lang),
                item.translation.replace('\n', "；")
            ));
            let context = item.context_sentence.trim();
            if include_context && !context.is_empty() {
                out.push_str(&format!("- **语境**：{}\n", context.replace('\n', " ")));
            }
            out.push('\n');
        }
        out
    }

    #[cfg(test)]
    pub fn export_starred_markdown(&self) -> Result<(PathBuf, String), String> {
        self.export_starred_markdown_to_with_context(
            &history_path(),
            vocabulary_export_path(),
            true,
        )
    }

    pub fn export_starred_markdown_to_with_context(
        &self,
        history_path: &Path,
        path: PathBuf,
        include_context: bool,
    ) -> Result<(PathBuf, String), String> {
        let md = self
            .snapshot(history_path)?
            .render_starred_markdown_with_context(include_context);
        crate::atomic_file::write_text(&path, &md, "vocabulary", "生词本 Markdown")?;
        Ok((path, md))
    }

    pub fn export_starred_anki_tsv_to(
        &self,
        history_path: &Path,
        out_path: PathBuf,
    ) -> Result<(PathBuf, usize), String> {
        let snapshot = self.snapshot(history_path)?;
        let mut output = String::new();
        let mut count = 0;
        for entry in snapshot.entries.iter().filter(|entry| entry.starred) {
            output.push_str(&escape_tsv(&entry.source));
            output.push('\t');
            output.push_str(&escape_tsv(&entry.phonetic));
            output.push('\t');
            output.push_str(&escape_tsv(&entry.translation));
            output.push_str("\tglosyn\n");
            count += 1;
        }
        crate::atomic_file::write_text(&out_path, &output, "vocabulary-anki", "Anki TSV")?;
        Ok((out_path, count))
    }

    fn trim_unstarred(&mut self) -> bool {
        let before = self.entries.len();
        let mut unstarred_seen = 0usize;
        self.entries.retain(|entry| {
            if entry.starred {
                true
            } else {
                unstarred_seen += 1;
                unstarred_seen <= MAX_UNSTARRED
            }
        });
        self.entries.len() != before
    }

    fn enforce_capacity(&mut self) {
        let _ = self.trim_unstarred();
        self.invalidate_index();
    }
}

// ---------------------------------------------------------------------------
// History / vocabulary search: ASCII substring, pinyin initials, and fuzzy
// subsequence / single-edit tolerance, ranked by match quality.
// ---------------------------------------------------------------------------

const MATCH_PREFIX: u8 = 0;
const MATCH_SUBSTRING: u8 = 1;
const MATCH_PINYIN: u8 = 2;
const MATCH_FUZZY: u8 = 3;

#[derive(Default)]
struct FieldCache {
    lowered: Option<String>,
    initials: Option<Option<String>>,
    words: Option<Vec<String>>,
}

fn pinyin_initial(ch: char) -> Option<char> {
    PINYIN_INITIALS.get(&ch).copied()
}

static PINYIN_INITIALS: LazyLock<HashMap<char, char>> = LazyLock::new(|| {
    let mut map = HashMap::with_capacity(6763);
    for &(initial, chars) in PINYIN_GROUPS {
        for ch in chars.chars() {
            map.insert(ch, initial);
        }
    }
    map
});

fn pinyin_initials(text: &str) -> Option<String> {
    let mut initials = String::new();
    for ch in text.chars() {
        if let Some(initial) = pinyin_initial(ch) {
            initials.push(initial);
        }
    }
    (!initials.is_empty()).then_some(initials)
}

fn within_one_edit(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len().abs_diff(right.len()) > 1 {
        return false;
    }
    let common = left.len().min(right.len());
    let mut prefix = 0;
    while prefix < common && left[prefix].eq_ignore_ascii_case(&right[prefix]) {
        prefix += 1;
    }
    if prefix == left.len() && prefix == right.len() {
        return true;
    }
    if left.len() == right.len() {
        if left[prefix + 1..].eq_ignore_ascii_case(&right[prefix + 1..]) {
            return true;
        }
        return prefix + 1 < left.len()
            && left[prefix].eq_ignore_ascii_case(&right[prefix + 1])
            && left[prefix + 1].eq_ignore_ascii_case(&right[prefix])
            && left[prefix + 2..].eq_ignore_ascii_case(&right[prefix + 2..]);
    }
    if left.len() + 1 == right.len() {
        left[prefix..].eq_ignore_ascii_case(&right[prefix + 1..])
    } else {
        left[prefix + 1..].eq_ignore_ascii_case(&right[prefix..])
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut candidates = haystack.bytes();
    needle
        .bytes()
        .all(|byte| candidates.by_ref().any(|candidate| candidate == byte))
}

fn fuzzy_words(field: &str) -> Vec<String> {
    let chars: Vec<char> = field.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    for (index, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !current.is_empty() {
            let previous = current.chars().last().unwrap_or(ch);
            let next = chars.get(index + 1).copied();
            let camel = ch.is_ascii_uppercase()
                && (previous.is_ascii_lowercase()
                    || previous.is_ascii_digit()
                    || (previous.is_ascii_uppercase()
                        && next.is_some_and(|n| n.is_ascii_lowercase())));
            let digits = (ch.is_ascii_digit() && previous.is_ascii_alphabetic())
                || (ch.is_ascii_alphabetic() && previous.is_ascii_digit());
            if camel || digits {
                words.push(std::mem::take(&mut current));
            }
        }
        current.push(ch.to_ascii_lowercase());
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn near_word_match(lowered: &str, words: &[String], token: &str) -> bool {
    if !(2..=12).contains(&token.len()) {
        return false;
    }
    let slack = usize::from(token.len() >= 3);
    if token.len() >= 3
        && lowered.is_ascii()
        && lowered.len().abs_diff(token.len()) <= 1
        && within_one_edit(lowered, token)
    {
        return true;
    }
    words
        .iter()
        .any(|word| word.len().abs_diff(token.len()) <= slack && within_one_edit(word, token))
}

fn near_initials_match(initials: &str, token: &str) -> bool {
    if !(2..=12).contains(&token.len()) || !initials.is_ascii() {
        return false;
    }
    let slack = usize::from(token.len() >= 3);
    let min_length = token.len().saturating_sub(slack);
    let max_length = (token.len() + slack).min(initials.len());
    if min_length > max_length {
        return false;
    }
    (min_length..=max_length).any(|length| {
        initials
            .get(..length)
            .is_some_and(|prefix| within_one_edit(prefix, token))
    })
}

fn field_match_tier(field: &str, token: &str, cache: &mut FieldCache) -> Option<u8> {
    if field.is_empty() {
        return None;
    }
    let lowered = cache.lowered.get_or_insert_with(|| field.to_lowercase());
    if lowered.starts_with(token) {
        return Some(MATCH_PREFIX);
    }
    if lowered.contains(token) {
        return Some(MATCH_SUBSTRING);
    }
    if !token.is_ascii() {
        return None;
    }
    if let Some(initials) = cache
        .initials
        .get_or_insert_with(|| pinyin_initials(field))
        .as_deref()
        && !initials.is_empty()
    {
        if initials.contains(token) {
            return Some(MATCH_PINYIN);
        }
        if token.len() >= 2
            && (near_initials_match(initials, token)
                || (token.len() >= 3 && is_subsequence(token, initials)))
        {
            return Some(MATCH_FUZZY);
        }
    }
    if token.len() < 2 {
        return None;
    }
    if token.len() >= 3 && is_subsequence(token, lowered) {
        return Some(MATCH_FUZZY);
    }
    let words = cache.words.get_or_insert_with(|| fuzzy_words(field));
    near_word_match(lowered, words, token).then_some(MATCH_FUZZY)
}

fn entry_match_tier(entry: &HistoryEntry, tokens: &[&str]) -> Option<u32> {
    let fields = [
        entry.source.as_str(),
        entry.translation.as_str(),
        entry.context_sentence.as_str(),
        entry.source_app.as_str(),
    ];
    let mut caches: [FieldCache; 4] = std::array::from_fn(|_| FieldCache::default());
    let mut score = 0u32;
    for token in tokens {
        let mut best: Option<u8> = None;
        for (field, cache) in fields.iter().zip(caches.iter_mut()) {
            let Some(tier) = field_match_tier(field, token, cache) else {
                continue;
            };
            best = Some(best.map_or(tier, |current| current.min(tier)));
            if tier == MATCH_PREFIX {
                break;
            }
        }
        score += u32::from(best?);
    }
    Some(score)
}

fn escape_tsv(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

#[rustfmt::skip]
static PINYIN_GROUPS: &[(char, &str)] = &[
    ('a', "啊阿埃挨哎唉哀皑癌蔼矮艾碍爱隘鞍氨安俺按暗岸胺案肮昂盎凹敖熬翱袄傲奥懊澳谙坳埯拗捱揞嗷嗄嗳嗌岙犴庵廒遨媪嫒骜瑷桉獒暧砹铵锕锿鹌聱螯霭鏊鳌鏖黯"),
    ('b', "芭捌扒叭吧笆八疤巴拔跋靶把耙坝霸罢爸白柏百摆佰败拜稗斑班搬扳般颁板版扮拌伴瓣半办绊邦帮梆榜膀绑棒磅蚌镑傍谤苞胞包褒剥薄雹保堡饱宝抱报暴豹鲍爆杯碑悲卑北辈背贝钡倍狈备惫焙被奔苯本笨崩绷甭泵蹦迸逼鼻比鄙笔彼碧蓖蔽毕毙毖币庇痹闭敝弊必壁臂避陛鞭边编贬扁便变卞辨辩辫遍标彪膘表鳖憋别瘪彬斌濒滨宾摈兵冰柄丙秉饼炳病并玻菠播拨钵波博勃搏铂箔伯帛舶脖膊渤驳捕卜哺补埠不布步簿部怖匕孛匾俾傧勹亳禀冫阪陂邴邶弁畚坌坂苄茇荜荸菝萆葆蓓蒡薜捭摒卟吡呗哔啵嘣岜豳狴饽庳忭悖愎汴浜滗濞灞逋弼妣婊婢嬖孢骠缏缤玢璧杓槟檗殡瓿甏晡贲掰擘膑飑飙飚煲煸灬砭碚碥礴畀钚钣钯钸钹铋锛镔镖镳秕鸨鹁鹎瘢瘭癍窆裱裨褙褓褊蝙笾筚箅篦簸舭舨襞粑醭蹩趵跛跸踣龅鐾鲅鳊鳔鞴髀髌魃髟鬓"),
    ('c', "擦猜裁材才财睬踩采彩菜蔡餐参蚕残惭惨灿苍舱仓沧藏操糙槽曹草厕策侧册测层蹭插叉茬茶查碴搽察岔差诧拆柴豺搀掺蝉馋谗缠铲产阐颤昌猖场尝常偿肠厂敞畅唱倡超抄钞朝嘲潮巢吵炒车扯撤掣彻澈郴臣辰尘晨忱沉陈趁衬撑称城橙成呈乘程惩澄诚承逞骋秤吃痴持池迟弛驰耻齿侈尺赤翅斥炽充冲虫崇宠抽酬畴踌稠愁筹仇绸瞅丑臭初出橱厨躇锄雏滁除楚础储矗搐触处揣川穿椽传船喘串疮窗幢床闯创吹炊捶锤垂春椿醇唇淳纯蠢戳绰疵茨磁雌辞慈瓷词此刺赐次聪葱囱匆从丛凑粗醋簇促蹿篡窜摧崔催脆瘁粹淬翠村存寸磋撮搓措挫错伺畜曾椎亍丞厝伥伧侪俦傺汆冁谄谌谶陲刍鬯坼坻埕墀艹苌苁茌茈茺莼菖萃蒇蔟抻搋撺叱呲哧啐啜啻嗔嗤嘈嘬噌嚓帱岑嵯彳徂徜猝猹舛饬馇廛忖忏忡怅怆怵怊恻惝惆悴憧憷阊汊涔淙漕潺澶宸辶遄孱羼屮姹娼婵媸嫦骖骢骣绌巛琮琛璀璁璨杈杵枨枞柽楮棰槌榇槎榱樗檫殂辍辏昶晟晁觇毳氅氚敕脞腠塍膪焯爨祠禅砗碜礤眵瞠钏钗铖铳锉锸镡镩镲矬鸱鹑鹚痤瘥瘛瘳衩裎褚褫皴耖虿蚩蛏蜍蝽螭螬蟾笞篪舂舡艚艟粲糍酢酲鹾蹙踔踟踹蹉蹰蹴躔龀龊雠鲳魑黜黪"),
    ('d', "搭达答瘩打大呆歹傣戴带殆代贷袋待逮怠耽担丹单郸掸胆旦氮但惮淡诞弹蛋当挡党荡档刀捣蹈倒岛祷导到稻悼道盗德得的蹬灯登等瞪凳邓堤低滴迪敌笛狄涤翟嫡抵底地蒂第帝弟递缔颠掂滇碘点典靛垫电佃甸店惦奠淀殿碉叼雕凋刁掉吊钓调跌爹碟蝶迭谍叠丁盯叮钉顶鼎锭定订丢东冬董懂动栋侗恫冻洞兜抖斗陡豆逗痘都督毒犊独读堵睹赌杜镀肚度渡妒端短锻段断缎堆兑队对墩吨蹲敦顿囤钝盾遁掇哆多夺垛躲朵跺舵剁惰堕氐刂仃儋籴诋谛谠阽邸凼坫垤垌埭堞芏荻萏菪蔸耷揲甙叨呔咚咄哒哚啖啶喋嗒嘟嗲嘀噔岽岱峒嶝巅忉怛沌渎澹宕迨妲娣骀绐缍玎玷玳柢柁椟棣椴殚戥赕觌氘氡牍牒胨胴腚炖煅焘怼憝沓砀砘砥硐碓碇碡碲礅磴盹眈睇钿铎铛铞铤铥铫锝镝镦镫瓞鸫疔疸瘅癜癫窦裆裰褡耋耵聃蚪蠹笃笪箪篼簖簟簦羝纛酊趸踮蹀踱貂鲷鲽靼鞑骶髑黛黩"),
    ('e', "蛾峨鹅俄额讹娥恶厄扼遏鄂饿恩而儿耳尔饵洱二贰噩佴诶谔垩苊莪萼蒽摁呃愕阏迩屙婀珥轭腭铒锇锷鸸鹗颚鲕鳄"),
    ('f', "发罚筏伐乏阀法珐藩帆番翻樊矾钒繁凡烦反返范贩犯饭泛坊芳方肪房防妨仿访纺放菲非啡飞肥匪诽吠肺废沸费芬酚吩氛分纷坟焚汾粉奋份忿愤粪丰封枫蜂峰锋风疯烽逢冯缝讽奉凤佛否夫敷肤孵扶拂辐幅氟符伏俘服浮涪福袱弗甫抚辅俯釜斧腑府腐赴副覆赋复傅付阜父腹负富讣附妇缚咐匚俸偾匐凫阝邡郛酆垡芙芾苻茯莩菔葑蕃蘩拊呋唪幞幡狒怫悱沣淝滏瀵艴妃孚驸绂绋绯枋梵桴棼榧赙腓斐燔扉祓砜砝砩黻黼畈罘钫镄稃馥痱蚨蜉蜚蝠蝮缶篚舫翡麸趺跗蹯霏鲂鲋鲱鲼鳆鼢"),
    ('g', "噶嘎该改概钙盖溉干甘杆柑竿肝赶感秆敢赣冈刚钢缸肛纲岗港杠篙皋高膏羔糕搞镐稿告哥歌搁戈鸽胳疙割革葛格阁隔铬个各给根跟耕更庚羹埂耿梗工攻功恭龚供躬公宫弓巩汞拱贡共钩勾沟苟狗垢构购够辜菇咕箍估沽孤姑鼓古蛊骨谷股故顾固雇刮瓜剐寡挂褂乖拐怪棺关官冠观管馆罐惯灌贯光广逛瑰规圭硅归龟闺轨鬼诡癸桂柜跪贵刽辊滚棍锅郭国果裹过咯傀炔丐亘鬲丨睾嘏匦卦刿仡佝伽倌馘衮诂诖诟诰陔郜哿圪坩垓埚塥苷茛莞菰藁廾尬尴掴掼擀呙呷呱咣哏哽嗝帼岣崮崞犷猓庋赓汩泔淦涫澉宄遘妫媾尕尜纥绀绠绲缑缟珙枸桄栝桧梏椁槔槁橄轱戤旮旰杲晷赅觏牯牿搿虢肱胍胱膈臌彀毂戆矸硌磙瞽罡罟盥钆钴锆锢镉皈鸪鸹鹄鹳疳痼袼聒虼蚣蛄蜾蝈笱筻篝簋舸艮酐酤觚觥鲑鲠鲧鲴鳏鳜鞲鹘骼"),
    ('h', "蛤哈骸孩海氦亥害骇酣憨邯韩含涵寒函喊罕翰撼捍旱憾悍焊汗汉夯杭航壕嚎豪毫郝好耗号浩呵喝荷菏核禾和何合盒貉阂河涸赫褐鹤贺嘿黑痕很狠恨哼亨横衡恒轰哄烘虹鸿洪宏弘红喉侯猴吼厚候后呼乎忽瑚壶葫胡蝴狐糊湖弧虎唬护互沪户花哗华猾滑画划化话槐徊怀淮坏欢环桓还缓换患唤痪豢焕涣宦幻荒慌黄磺蝗簧皇凰惶煌晃幌恍谎灰挥辉徽恢蛔回毁悔慧卉惠晦贿秽会烩汇讳诲绘荤昏婚魂浑混豁活伙火获或惑霍货祸劐黉訇冱讧诃诙诨隍邗郇奂劾壑堠茴荟荭萑菡蒿蕙蕻薨薅藿蘅撖擐攉咴哕唿喙嗬嗥嗨嚆嚯囫圜岵後徨猢獾夥馄怙惚隳闳阍阖阚沆泓洹洄浍浒浣湟溷潢滹漶濠瀚灏寰逅逭遑彗骅绗缋缳珩珲琥璜桦桁槲轷昊曷晖晗肓胲觳烀焓煳戽扈祜恚砉盍钬铧铪锪锾镬皓瓠鹕鹱瘊癀耠顸颃颌颔颢虍虺蚝蚶蚵蟥蟪蠖笏篁篌糇翮醐醢踝斛鲎鲩鳇骺鬟麾鼾"),
    ('j', "击圾基机畸稽积箕肌饥迹激讥鸡姬绩缉吉极棘辑籍集及急疾汲即嫉级挤几脊己蓟技冀季伎祭剂悸济寄寂计记既忌际妓继纪嘉枷夹佳家加荚颊贾甲钾假稼价架驾嫁歼监坚尖笺间煎兼肩艰奸缄茧检柬碱硷拣捡简俭剪减荐鉴践贱见键箭件健舰剑饯渐溅涧建僵姜将浆江疆蒋桨奖讲匠酱降蕉椒礁焦胶交郊浇骄娇嚼搅铰矫侥脚狡角饺缴绞剿教酵轿较叫窖揭接皆秸街阶截劫节桔杰捷睫竭洁结解姐戒藉芥界借介疥诫届巾筋斤金今津襟紧锦仅谨进靳晋禁近烬浸尽劲荆兢茎睛晶鲸京惊精粳经井警景颈静境敬镜径痉靖竟竞净炯窘揪究纠玖韭久灸九酒厩救旧臼舅咎就疚鞠拘狙疽居驹菊局咀矩举沮聚拒据巨具距踞锯俱句惧炬剧捐鹃娟倦眷卷绢撅攫抉掘倔爵觉决诀绝均菌钧军君峻俊竣浚郡骏茄丌亟乩厥刭剞劂冂佶佼倨偈儆僭僬僦讦讵诘谏谫谲卩卺阱郏鄄矍墼艽芨芰苣苴莒荠茭茳荩菁堇菹菅葭蒺蒹蕨蕺拮挢捃掎掬搛叽咭哜唧喈啾嗟噘噍噤噱囝岌岬峤崛嵴徼狷獍獗馑廑憬阄泾浃洎洚涓湫湔蹇謇迥迦迳遽彐屐屦弪妗姣婧婕孑孓骥绛缙缣缰畿玑珏珈琚瑾枧柩桕桀桊桷楗椐楫榘榉槿橛橘殛戋戛戟戢戬炅赆赍觊觐牮犟犄犋犍毽敫肼胛胫腈腱飓齑旌爝扃恝矶碣礓睑羁蠲钅钜铗锏锔锩镌镓镢嵇稷皎鸠鹣鹪鹫疖痂瘕瘠窭衿袷裥裾皲矜耩颉虮蚧蛱蛟笈笄笕笳袈羯糨暨翦赳趄豇醮醵趼跏跻跤跽踺踽蹶觖靓霁龃隽雎鲒鲚鲛鲣鲫鞯鞫骱髻鬏麂麇"),
    ('k', "槛喀咖卡开揩楷凯慨刊堪勘坎砍看康慷糠扛抗亢炕考拷烤靠坷苛柯棵磕颗科壳咳可渴克刻客课肯啃垦恳坑吭空恐孔控抠口扣寇枯哭窟苦酷库裤夸垮挎跨胯块筷侩快宽款匡筐狂框矿眶旷况亏盔岿窥葵奎魁馈愧溃坤昆捆困括扩廓阔馗匮刳剀蒯伉佧侉侃倥夔诓诳隗邝郐圹垲堀芤莰蒈蒉蔻夼揆叩咔哐哙喹喟喾嗑岢崆狯忾恺恪悝悃愦闶阃溘逵尻骒纩绔缂珂琨栲轲戡暌贶犒氪胩脍龛眍睽瞌瞰钪钶铐铠铿锎锞锟锴稞疴窠裉聩颏蛞蝰蝌筘箜篑醌跬龈鲲骷髁髋髡"),
    ('l', "垃拉喇蜡腊辣啦莱来赖蓝婪栏拦篮阑兰澜谰揽览懒缆烂滥琅榔狼廊郎朗浪捞劳牢老佬姥酪烙涝勒乐雷镭蕾磊累儡垒擂肋类泪棱楞冷厘梨犁黎篱狸离漓理李里鲤礼莉荔吏栗丽厉励砾历利傈例俐痢立粒沥隶力璃哩俩联莲连镰廉怜涟帘敛脸链恋炼练粮凉梁粱良两辆量晾亮谅撩聊僚疗燎寥辽潦了撂镣廖料列裂烈劣猎琳林磷霖临邻鳞淋凛赁吝拎玲菱零龄铃伶羚凌灵陵岭领另令溜琉榴硫馏留刘瘤流柳六龙聋咙笼窿隆垄拢陇楼娄搂篓漏陋芦卢颅庐炉掳卤虏鲁麓碌露路赂鹿潞禄录陆戮驴吕铝侣旅履屡缕虑氯律率滤绿峦挛孪滦卵乱掠略抡轮伦仑沦纶论萝螺罗逻锣箩骡裸落洛骆络剌仂俪俚倮偻脔蠃羸冽诔郦酃坜垅垆埒塄墚苈茏苓荦莅莨蒌蓠蒗蔹蔺蓼藜奁尥捋捩摞撸叻呖呤咧唠啉啷唳喱喽嘞嘹噜囵囹岚崂崃嵝嶙徕猁猡獠廪愣懔闾阆泐泷泸泠泺洌浏涞渌溧漤漯潋漉濑澧濂寮逦逯遛遴邋娈娌嫠嫘骊骝绫绺缡缧缭珑珞琏璐枥栊栌柃栎栳栾棂椤椋楝榄榈橹檑檩殓轳轹辂辘辚瓴旯赉氇胧胪脶膂臁膦斓旒熘戾砺砻砬睐瞵詈罱罹钌铑铹铼锂锊锍锒镂镏镙镥镧稆稂鸬鸾鹂鹨鹩鹭疠疬痨瘌瘘瘰癃癞裢裣褛褴耒耢耧聆蛎蛉蜊螂蝼蠊蠡笠篥簏籁舻粝粼翎趔酹醪醴跞踉躏躐雳雒銮鎏鲈鲡鲢鲮鳓鳢髅魉鬣麟黧"),
    ('m', "妈麻玛码蚂马骂嘛吗埋买麦卖迈脉瞒馒蛮满蔓曼慢漫谩芒茫盲氓忙莽猫茅锚毛矛铆卯茂冒帽貌贸么玫枚梅酶霉煤没眉媒镁每美昧寐妹媚门闷们萌蒙檬盟锰猛梦孟眯醚靡糜迷谜弥米秘觅泌蜜密幂棉眠绵冕免勉娩缅面苗描瞄藐秒渺庙妙蔑灭民抿皿敏悯闽明螟鸣铭名命谬摸摹蘑模膜磨摩魔抹末莫墨默沫漠寞陌谋牟某拇牡亩姆母墓暮幕募慕木目睦牧穆乜芈仫侔袤冖冥谟谧邙劢勐坶墁茉苜茆苠茗荬莓蓦甍瞢蘼扪咩咪哞唛喵嘧幔峁岷嵋犸猕猸馍懵闵沐沔汨泖泯浼渑湎湄漭溟宀宓邈弭嫫嬷缈缗缦缪珉瑁杩杪楣殁昴暝牦耄毪脒腼朦旄焖熳祢愍懋懑淼硭礞眄眇眸瞀瞑钔钼镅镆镘秣鹋鹛瘼袂耱颟虻蛑蜢蝥螨蟒蟆蟊蠓蠛篾艋艨敉糸酩貊貘霾黾鍪鳗鳘鞔魅髦麽縻麋"),
    ('n', "拿哪呐钠那娜纳氖乃奶耐奈南男难囊挠脑恼闹淖呢馁内嫩能妮霓倪泥尼拟你匿腻逆溺蔫拈年碾撵捻念娘酿鸟尿捏聂孽啮镊镍涅您柠狞凝宁拧泞牛扭钮纽脓浓农弄奴努怒女暖虐疟挪懦糯诺辗廿孬鼐佞伲侬傩讷陧坭垴埝艿茑萘蘖捺搦攮咛呶哝喏喃嗫嗯囔囡狃猊猱馕忸怩甯弩妞胬嬲孥驽瑙柰楠辇昵曩肭脲腩旎恧恁硇睨钕铌铙锘镎黏疒衲耨聍颞蛲蝻臬衄袅赧蹑鲇鲵鲶"),
    ('o', "哦欧鸥殴藕呕偶沤讴喔噢怄瓯耦"),
    ('p', "辟泊脯啪趴爬帕怕琶拍排牌徘湃派攀潘盘磐盼畔判叛乓庞旁耪胖抛咆刨炮袍跑泡呸胚培裴赔陪配佩沛喷盆砰抨烹澎彭蓬棚硼篷膨朋鹏捧碰坯砒霹批披劈琵毗啤脾疲皮匹痞僻屁譬篇偏片骗飘漂瓢票撇瞥拼频贫品聘乒坪苹萍平凭瓶评屏坡泼颇婆破魄迫粕剖扑铺仆莆葡菩蒲埔朴圃普浦谱曝瀑丕丿叵剽仳俜俳匍裒谝陴邳郫鄱圮埤堋鼙芘苤葩蒎匏拚掊擗哌辔嘌嘭噗噼帔彷狍庀庖怦爿泮淠湓溥滂濮逄姘娉媲嫔嫖骈纰缥珀璞枇杷枰榀殍甓攴牝犏氆氕攵胼脬旆睥瞟罴钋钷铍锫镤镨皤疱癖袢襻疋颦蚍蜱螃螵蟛蟠笸筢翩醅蹁蹒蹼貔霈鲆"),
    ('q', "期欺栖戚妻七凄漆柒沏其棋奇歧畦崎脐齐旗祈祁骑起岂乞企启契砌器气迄弃汽泣讫掐恰洽牵扦钎铅千迁签仟谦乾黔钱钳前潜遣浅谴堑嵌欠歉枪呛腔羌墙蔷强抢橇锹敲悄桥瞧乔侨巧鞘撬翘峭俏窍切且怯窃钦侵亲秦琴勤芹擒禽寝沁青轻氢倾卿清擎晴氰情顷请庆琼穷秋丘邱球求囚酋泅趋区蛆曲躯屈驱渠取娶龋趣去圈颧权醛泉全痊拳犬券劝缺瘸却鹊榷确雀裙群亓劁俅俟倩佥诎诠诮谯阡邛郄劬凵巯圻芊芎芑芩芡芪苘茕茜荞荃萁萋葜葺蕖蕲蘧掮揿吣嗪嘁噙圊屺岍岐岖衢犭犰悭悛惬愀慊憔阒阕阙丬戕汔淇溱骞搴褰逑逡遒妾嫱骐绮绻缱缲琪琦璩杞桤椠楸樯槭檠樵檎辁戗耆赇觑挈氍肷朐炝祛祺悫愆憩硗碛磬磲畎钤铨锓锖锲锵镪鸲癯穹襁颀虔虬蚯蛩蛐蛴蜣蜻蜞蜷蝤螓蠼罄筇筌箐箧箝衾裘羟糗綦綮麴跫跄跷蹊謦瞿銎鲭鳅鳍鞒髂鬈麒黢黥鼽"),
    ('r', "然燃冉染瓤壤攘嚷让饶扰绕惹热壬仁人忍韧任认刃妊纫扔仍日戎茸蓉荣融熔溶容绒冗揉柔肉茹蠕儒孺如辱乳汝入褥软阮蕊瑞锐闰润若弱亻仞偌芮苒荛荏葚蓐蕤薷嚅嵘狨饪洳溽濡娆缛枘桡榕轫肜朊禳睿铷稔穰衽襦颥蚋蚺蝾箬糅蹂鞣髯"),
    ('s', "匙撒洒萨腮鳃塞赛三叁伞散桑嗓丧搔骚扫嫂瑟色涩森僧莎砂杀刹沙纱傻啥煞筛晒珊苫杉山删煽衫闪陕擅赡膳善汕扇缮墒伤商赏晌上尚裳梢捎稍烧芍勺韶少哨邵绍奢赊蛇舌舍赦摄射慑涉社设砷申呻伸身深娠绅神沈审婶甚肾慎渗声生甥牲升绳省盛剩胜圣师失狮施湿诗尸虱十石拾时什食蚀实识史矢使屎驶始式示士世柿事拭誓逝势是嗜噬适仕侍释饰氏市恃室视试收手首守寿授售受瘦兽蔬枢梳殊抒输叔舒淑疏书赎孰熟薯暑曙署蜀黍鼠属术述树束戍竖墅庶数漱恕刷耍摔衰甩帅栓拴霜双爽谁水睡税吮瞬顺舜说硕朔烁斯撕嘶思私司丝死肆寺嗣四似饲巳松耸怂颂送宋讼诵搜艘擞嗽苏酥俗素速粟僳塑溯宿诉肃酸蒜算虽隋随绥髓碎岁穗遂隧祟孙损笋蓑梭唆缩琐索锁所厦卅啬厍厮剡仨倏佘夙兕凇讪诜谂谇谡谥鄯劭叟厶塾埏垧埘埽芟苕荪莳荽莘菘菽蓍蒴蔌薮扌摅搠搡弑咝哂唢唼唰嗖嗉嗦嗍嗾噻崧嵊嵩彡狩狲狻猞飧饣馊馓忪悚愫闩氵汜沭泗涑淞渖涮溲滠澍澌潸潲濉邃妁姒姗姝娑嬗孀驷骟纟纾绱绶缌缫桫椹榫槊殇轼贳挲毵毹胂脎腧臊膻歃歙飒飕殳炻熵燧礻祀磉眚眭睃睢瞍畲钐铄铈铩铯锶锼矧秫穑鸶疝痧瘙竦耜颡蛳蜃蛸螋螫蟀蟮舐笙笥筮筲簌舢艄艏裟羧糁豉酾豕跚觞觫霎隼稣鲥鲨鲺鳋鳝麝"),
    ('t', "塌他它她塔獭挞蹋踏胎苔抬台泰酞太态汰坍摊贪瘫滩坛檀痰潭谭谈坦毯袒碳探叹炭汤塘搪堂棠膛唐糖倘躺淌趟烫掏涛滔绦萄桃逃淘陶讨套特藤腾疼誊梯剔踢锑提题蹄啼体替嚏惕涕剃屉天添填田甜恬舔腆挑条迢眺跳贴铁帖厅听烃汀廷停亭庭挺艇通桐酮瞳同铜彤童桶捅筒统痛偷投头透凸秃突图徒途涂屠土吐兔湍团推颓腿蜕褪退吞屯臀拖托脱鸵陀驮驼椭妥拓唾乇鼗佟佗佻倜傥僮仝氽亠邰郯坨堍荑茼莛荼萜菟葶薹抟掭忒啕嗵帑饧饨庹恸悌忝闼阗沲沱洮溻溏潼逖遢彖婷绨缇瑭韬柝梃榻樘橐殄昙暾肽豚滕炱煺祧忑忐慝砼砣町畋疃钍钛钭钽铊铴铽锬镗鹈窕裼耥覃蜓蜩螗螳笤箨羰粜酡酴醍醣趿跎跆霆龆鼍鲐鲦鳎骰餮饕髫"),
    ('w', "挖哇蛙洼娃瓦袜歪外豌弯湾玩顽丸烷完碗挽晚皖惋宛婉万腕汪王亡枉网往旺望忘妄威巍微危韦违桅围唯惟为潍维苇萎委伟伪尾纬未蔚味畏胃喂魏位渭谓尉慰卫瘟温蚊文闻纹吻稳紊问嗡翁瓮挝蜗涡窝我斡卧握沃巫呜钨乌污诬屋无芜梧吾吴毋武五捂午舞伍侮坞戊雾晤物勿务悟误兀刎剜罔佤仵倭偎诿阢隈邬圩圬芄芴莴菀葳蓊薇蕹呒唔囗帏帷幄崴嵬猥猬庑怃忤惘闱阌汶沩洧浯涠渥寤迕逶妩娲娓婺骛纨绾玮玟琬璺韪杌辋軎牾肟脘腽炜焐煨硪畹鹉鹜痦痿蜈蜿艉雯龌鋈鲔魍鼯"),
    ('x', "昔熙析西硒矽晰嘻吸锡牺稀息希悉膝夕惜熄烯溪汐犀檄袭席习媳喜铣洗系隙戏细瞎虾匣霞辖暇峡侠狭下夏吓掀锨先仙鲜纤咸贤衔舷闲涎弦嫌显险现献县腺馅羡宪陷限线相厢镶香箱襄湘乡翔祥详想响享项巷橡像向象萧硝霄削哮嚣销消宵淆晓小孝校肖啸笑效楔些歇蝎鞋协挟携邪斜胁谐写械卸蟹懈泄泻谢屑薪芯锌欣辛新忻心信衅星腥猩惺兴刑型形邢行醒幸杏性姓兄凶胸匈汹雄熊休修羞朽嗅锈秀袖绣墟戌需虚嘘须徐许蓄酗叙旭序恤絮婿绪续轩喧宣悬旋玄选癣眩绚靴薛学穴雪血勋熏循旬询寻驯巡殉汛训讯逊迅吁囟偕僖儇兮巽亵冼诩谑谖陉隰郗勖勰燮埙馨芗苋荇荀荥荨莶菥葙葸萱蓰蓿蕈薤薰藓奚揎撷擤哓咻唏岘岫峋崤徇徙狎猃獬獯饩饷馐庥庠廨忄恂悻阋泫洫洵浔浠淅渫溆渲溴潇漩瀣逍遐暹邂屣娴嬉骁骧绁绡缃缬顼玺瑕璇枭柙枵栩楦榭榍樨昕暄曛曦觋氙欷歆炫煊燹煦熹祆禊禧泶硎硖碹盱铉镟皙鸺鹇痃痫穸窨胥蚬蜥螅蟋蟓罅筅筱箫舄舾羲籼粞糈翕酰醑醯醺踅跣跹躞貅霰鑫鲞鲟鳕魈飨髹黠鼷"),
    ('y', "压押鸦鸭呀丫芽牙蚜崖衙涯雅哑亚讶焉咽阉烟淹盐严研蜒岩延言颜阎炎沿奄掩眼衍演艳堰燕厌砚雁唁彦焰宴谚验殃央鸯秧杨扬佯疡羊洋阳氧仰痒养样漾邀腰妖瑶摇尧遥窑谣姚咬舀药要耀椰噎耶爷野冶也页掖业叶曳腋夜液一壹医揖铱依伊衣颐夷遗移仪胰疑沂宜姨彝椅蚁倚已乙矣以艺抑易邑屹亿役臆逸肄疫亦裔意毅忆义益溢诣议谊译异翼翌绎茵荫因殷音阴姻吟银淫寅饮尹引隐印英樱婴鹰应缨莹萤营荧蝇迎赢盈影颖硬映哟拥佣臃痈庸雍踊蛹咏泳涌永恿勇用幽优悠忧尤由邮铀犹油游酉有友右佑釉诱又幼迂淤于盂榆虞愚舆余俞逾鱼愉渝渔隅予娱雨与屿禹宇语羽玉域芋郁遇喻峪御愈欲狱育誉浴寓裕预豫驭鸳渊冤元垣袁原援辕园员圆猿源缘远苑愿怨院曰约越跃钥岳粤月悦阅耘云郧匀陨允运蕴酝晕韵孕轧禺夭爻胤毓厣靥赝卣刈劓伛伢攸佚侑佾俨俣俑偃龠兖嬴讠诒谀谒谕谳邺郓郢郾鄢鄞廴壅圯垭垠垸埸堙塬墉懿芫芸苡茚茔莠莜莸莺萸菸萦蓥蓣薏弈奕尢挹揶揠揄掾撄弋吖吆呓吲呦咦咿唷喁喑嘤噫囿圄圉岈峄崦崾嵛嶷徉徭狁狳狺猗夤饫饴馀庾膺怏怿怡恹恽悒愠慵闫阈沅泱洇湮滟滢潆漪瀛瀹宥迓迤鬻妍妪妤娅媛嫣驿纡纭缢幺邕琊珧瑛琰瑜瑗璎韫杳柚桠楹樾橼檐猷殒殪轶轺昀昱晔晏曜贻觎氩氤氲牖爰刖肴胭腌腴媵欤欹於旖炀烨烊焱煜熨熠燠恙肀聿砑眢眙睚罨钇钰钺铕铘铟镒镛镱甬鸢鹆鹞鹦鹬疣痖痍瘐瘀瘗瘿瘾癔翊窈窬窳衤颍蚓蚰蚴蛘蜮蜴蝓蝣螈罂竽筵筠箢臾舁舣羿翳繇酏酽雩霪龉鼋鱿鳐鳙鞅魇餍饔黝黟鼬鼹"),
    ('z', "长匝砸杂栽哉灾宰载再在咱攒暂赞赃脏葬遭糟凿藻枣早澡蚤躁噪造皂灶燥责择则泽贼怎增憎赠扎喳渣札铡闸眨栅榨咋乍炸诈摘斋宅窄债寨瞻毡詹粘沾盏斩崭展蘸栈占战站湛绽樟章彰漳张掌涨杖丈帐账仗胀瘴障招昭找沼赵照罩兆肇召遮折哲蛰辙者锗蔗这浙珍斟真甄砧臻贞针侦枕疹诊震振镇阵蒸挣睁征狰争怔整拯正政帧症郑证芝枝支吱蜘知肢脂汁之织职直植殖执值侄址指止趾只旨纸志挚掷至致置帜峙制智秩稚质炙痔滞治窒中盅忠钟衷终种肿重仲众舟周州洲诌粥轴肘帚咒皱宙昼骤珠株蛛朱猪诸诛逐竹烛煮拄瞩嘱主著柱助蛀贮铸筑住注祝驻抓爪拽专砖转撰赚篆桩庄装妆撞壮状锥追赘坠缀谆准捉拙卓桌琢茁酌啄着灼浊兹咨资姿滋淄孜紫仔籽滓子自渍字鬃棕踪宗综总纵邹走奏揍租足卒族祖诅阻组钻纂嘴醉最罪尊遵昨左佐柞做作坐座卮丶仄赜仉伫侏倬偬俎冢诏诤诹诼谘谪谮谵阼陟陬郅邾鄣鄹圳埴芷苎茱荮蓁蕞奘拶揸搌摭摺撙擢攥吒咂咤哳唣唑啧啭啁帙帻幛峥崽嵫嶂徵獐夂馔忮怍惴浈洙浞渚涿潴濯迮彘咫姊妯嫜孳驵驺骓骘纣绉缁缒缜缯缵甾璋瓒杼栉柘枳栀桎桢梓棹楱楂榛槠橥樽轵轸轾辄辎臧甑昃昝贽赀赈肫胄胙胗胝朕腙膣旃炷祉祚祗祯禚恣斫砟砦磔黹眦畛罾钊钲铢铮锃锱镞镯锺雉秭稹鸩鸷鹧痄疰痣瘃瘵窀褶耔颛蚱蛭蜇螽蟑竺笊笫笮筝箦箸箴簪籀舯舳舴粢粽糌翥絷趑趱赭酎酯跖踬踯踵躅躜豸觜觯訾龇隹錾鲰鲻鳟髭麈齄"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_history_json_defaults_lookup_count_and_source_app() {
        let history: HistoryStore =
            serde_json::from_str(r#"{"entries":[{"source":"hello","translation":"你好"}]}"#)
                .unwrap();
        assert_eq!(history.entries[0].lookup_count, 1);
        assert!(history.entries[0].source_app.is_empty());
        assert_eq!(history.entries[0].review_count, 0);
        assert_eq!(history.entries[0].mastery, 0);
        assert_eq!(history.entries[0].last_reviewed_at, 0);
    }

    #[test]
    fn recording_same_lookup_increments_count_and_keeps_source_app() {
        let mut history = HistoryStore::default();
        history.record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            source_app: "code.exe".into(),
            ..Default::default()
        });
        history.record(HistoryEntry {
            source: "hello".into(),
            translation: "您好".into(),
            ..Default::default()
        });
        let entry = history.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(entry.lookup_count, 2);
        assert_eq!(entry.source_app, "code.exe");
    }

    #[test]
    fn lookup_dedup_and_merge_preserve_review_metadata() {
        let mut history = HistoryStore::default();
        history.record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            starred: true,
            review_count: 4,
            mastery: 2,
            last_reviewed_at: 50,
            ..Default::default()
        });
        history.record(HistoryEntry {
            source: "hello".into(),
            translation: "您好".into(),
            ..Default::default()
        });
        let entry = history.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(entry.review_count, 4);
        assert_eq!(entry.mastery, 2);
        assert_eq!(entry.last_reviewed_at, 50);

        let mut other = HistoryStore::default();
        other.entries.push(Arc::new(HistoryEntry {
            source: "hello".into(),
            translation: "嗨".into(),
            review_count: 8,
            mastery: 3,
            last_reviewed_at: 90,
            ..Default::default()
        }));
        history.merge_missing_from(&other);
        let entry = history.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(entry.review_count, 8);
        assert_eq!(entry.mastery, 3);
        assert_eq!(entry.last_reviewed_at, 90);
    }

    fn overlapping_review_histories() -> (HistoryStore, HistoryStore) {
        let mut destination = HistoryStore::default();
        destination.entries.push(Arc::new(HistoryEntry {
            source: "reviewed".into(),
            translation: "destination translation".into(),
            lookup_count: 10,
            review_count: 9,
            mastery: 3,
            last_reviewed_at: 100,
            stability: 40.0,
            difficulty: 3.0,
            next_review_at: 100_000,
            ..Default::default()
        }));
        let mut source = HistoryStore::default();
        source.entries.push(Arc::new(HistoryEntry {
            source: "reviewed".into(),
            translation: "source translation".into(),
            lookup_count: 5,
            starred: true,
            review_count: 4,
            mastery: 1,
            last_reviewed_at: 200,
            stability: 6.5,
            difficulty: 7.0,
            next_review_at: 2_000,
            ..Default::default()
        }));
        (source, destination)
    }

    fn assert_newest_review(store: &HistoryStore, term: &str, lookup_count: u32) {
        let entry = store.lookup(term, "zh-HANS").unwrap();
        assert!(entry.starred);
        assert_eq!(entry.lookup_count, lookup_count);
        assert_eq!(
            (
                entry.review_count,
                entry.mastery,
                entry.last_reviewed_at,
                entry.stability,
                entry.difficulty,
                entry.next_review_at,
            ),
            (4, 1, 200, 6.5, 7.0, 2_000)
        );
    }

    #[test]
    fn history_index_and_merge_preserve_word_case_rules_and_first_match() {
        let sources = [
            " hello ", "Hello", "hello", "HELLO", "userId", "userid", "UserId", "UI", "ui",
            "Foo Bar", "foo bar", "Non-Stop", "non-stop", "Äpfel", "äpfel", "中文",
        ];
        let mut original = HistoryStore::default();
        for source in sources {
            original.entries.push(Arc::new(HistoryEntry {
                source: source.to_owned(),
                translation: source.trim().to_owned(),
                ..Default::default()
            }));
        }
        let index = original.cached_index();
        for source in sources {
            let expected = original
                .entries
                .iter()
                .position(|entry| same_lookup_key(&entry.source, "zh-HANS", source, "zh-HANS"));
            assert_eq!(index.find(source, "zh-HANS"), expected, "{source}");
            assert_eq!(index.find(source, "ja"), None);
        }
        let mut merged = HistoryStore::default();
        merged.merge_missing_from(&original);
        assert_eq!(merged.entries.len(), 12);
        assert_eq!(merged.lookup("hello", "zh-HANS").unwrap().source, " hello ");
        assert_eq!(merged.lookup("userId", "zh-HANS").unwrap().source, "userId");
        assert_eq!(merged.lookup("userid", "zh-HANS").unwrap().source, "userid");
    }

    #[test]
    fn repeated_migration_preserves_new_lookup_and_explicit_unstar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut original = HistoryStore::default();
        original.record(HistoryEntry {
            source: "hello".into(),
            translation: "旧译文".into(),
            service: "dictionary".into(),
            starred: true,
            ..Default::default()
        });
        let mut current = original.clone();
        assert!(!current.toggle_star("hello", "zh-HANS", None));
        current.record(HistoryEntry {
            source: "hello".into(),
            translation: "新译文".into(),
            service: "google".into(),
            ..Default::default()
        });
        current.save_to(&path).unwrap();
        let current = HistoryStore::try_load_from(&path).unwrap();
        for (mut destination, incoming) in
            [(original.clone(), &current), (current.clone(), &original)]
        {
            destination.merge_missing_from(incoming);
            let entry = destination.lookup("hello", "zh-HANS").unwrap();
            assert!(!entry.starred);
            assert_eq!(entry.translation, "新译文");
            assert_eq!(entry.service, "google");
            assert_eq!(entry.lookup_count, 2);
            assert!(destination.toggle_star("hello", "zh-HANS", None));
            let mut restored = current.clone();
            restored.merge_missing_from(&destination);
            assert!(restored.is_starred("hello", "zh-HANS"));
        }
    }

    #[test]
    fn merge_missing_from_keeps_the_newest_review_as_a_complete_snapshot() {
        let (source, destination) = overlapping_review_histories();
        for (mut target, incoming) in [
            (destination.clone(), &source),
            (source.clone(), &destination),
        ] {
            target.merge_missing_from(incoming);
            assert_newest_review(&target, "reviewed", 10);
        }
    }

    #[test]
    fn migration_merges_the_newest_review_as_a_complete_snapshot() {
        const CHILD: &str = "GLOSYN_TEST_ISOLATED_REVIEW_MIGRATION";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success(), "isolated migration test failed: {status}");
            return;
        }

        config::isolate_data_dir();
        let root = config::default_data_dir();
        let paths = |name: &str| config::StoragePaths {
            data_dir: root.join(name).display().to_string(),
            ..Default::default()
        };
        let old = paths("old-data");
        let new = paths("new-data");
        let old_dir = old.effective_data_dir();
        let new_dir = new.effective_data_dir();
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();
        let old_path = old_dir.join("history.json");
        let new_path = new_dir.join("history.json");
        let (mut source, destination) = overlapping_review_histories();
        let source_only = HistoryEntry {
            source: "source only".into(),
            translation: "source-only translation".into(),
            lookup_count: 3,
            ..source.entries[0].as_ref().clone()
        };
        source.entries.push(Arc::new(source_only));
        source.save_to(&old_path).unwrap();
        destination.save_to(&new_path).unwrap();
        fs::write(old_dir.join("vocabulary.md"), "# Vocabulary\n").unwrap();

        let source = HistoryStore::try_load_from(&old_path).unwrap();
        let migrated =
            config::save_migrated_settings(&old, &new, &config::Settings::default(), &source)
                .unwrap()
                .unwrap();

        let bootstrap = fs::read_to_string(config::bootstrap_path()).unwrap();
        assert_eq!(
            serde_json::from_str::<config::StoragePaths>(&bootstrap).unwrap(),
            new
        );
        assert_eq!(history_path(), new_path);
        assert_eq!(
            fs::read_to_string(new_dir.join("vocabulary.md")).unwrap(),
            "# Vocabulary\n"
        );
        let saved = HistoryStore::try_load_from(&new_path).unwrap();
        for store in [&saved, &migrated] {
            assert_newest_review(store, "source only", 3);
            assert_newest_review(store, "reviewed", 10);
        }
    }

    #[test]
    fn pending_lookup_dedup_preserves_review_metadata() {
        let mut pending = PendingHistory::default();
        pending
            .record(HistoryEntry {
                source: "hello".into(),
                translation: "你好".into(),
                context_sentence: "Hello, how are you?".into(),
                review_count: 5,
                mastery: 1,
                last_reviewed_at: 80,
                ..Default::default()
            })
            .unwrap();
        pending
            .record(HistoryEntry {
                source: "hello".into(),
                translation: "您好".into(),
                ..Default::default()
            })
            .unwrap();
        let entry = &pending.entries[0].entry;
        assert_eq!(entry.context_sentence, "Hello, how are you?");
        assert_eq!(entry.review_count, 5);
        assert_eq!(entry.mastery, 1);
        assert_eq!(entry.last_reviewed_at, 80);
    }

    #[test]
    fn pending_history_budget_counts_context_before_accepting_another_lookup() {
        let mut pending = PendingHistory::default();
        let mut entry = HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            ..Default::default()
        };
        entry.context_sentence = "a".repeat(MAX_PENDING_BYTES - history_entry_bytes(&entry));
        pending.record(entry).unwrap();
        let extra = HistoryEntry {
            source: "bye".into(),
            translation: "再见".into(),
            ..Default::default()
        };
        assert!(pending.record(extra).is_err());
        assert_eq!(pending.entries.len(), 1);
        assert_eq!(pending.entries[0].entry.source, "hello");
    }

    #[test]
    fn reviews_advance_mastery_reset_unknown_and_reject_missing_entries() {
        let mut history = HistoryStore::default();
        history.record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            starred: true,
            ..Default::default()
        });
        assert!(!history.record_review("missing", "zh-HANS", true));
        for _ in 0..5 {
            assert!(history.record_review("hello", "zh-HANS", true));
        }
        let entry = history.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(entry.review_count, 5);
        assert_eq!(entry.mastery, 3);
        assert!(entry.last_reviewed_at > 0);
        assert!(history.record_review("hello", "zh-HANS", false));
        let entry = history.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(entry.review_count, 6);
        assert_eq!(entry.mastery, 0);
    }

    #[test]
    fn flashcard_deck_orders_stars_by_mastery_review_age_and_lookup_count() {
        let history = HistoryStore {
            entries: [
                HistoryEntry {
                    source: "mastered".into(),
                    translation: "a".into(),
                    starred: true,
                    mastery: 3,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "recent".into(),
                    translation: "b".into(),
                    starred: true,
                    mastery: 1,
                    last_reviewed_at: 20,
                    lookup_count: 20,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "old-often-looked-up".into(),
                    translation: "c".into(),
                    starred: true,
                    mastery: 1,
                    last_reviewed_at: 10,
                    lookup_count: 5,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "old-frequently-looked-up".into(),
                    translation: "d".into(),
                    starred: true,
                    mastery: 1,
                    last_reviewed_at: 10,
                    lookup_count: 9,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "unstarred".into(),
                    translation: "e".into(),
                    ..Default::default()
                },
            ]
            .map(Arc::new)
            .into(),
            ..Default::default()
        };
        let deck = history.flashcard_deck(3);
        assert_eq!(
            deck.iter()
                .map(|entry| entry.source.as_str())
                .collect::<Vec<_>>(),
            ["old-frequently-looked-up", "old-often-looked-up", "recent"]
        );
        assert!(history.flashcard_deck(0).is_empty());
    }

    #[test]
    fn history_writer_persists_flashcard_reviews() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut initial = HistoryStore::default();
        initial.record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            starred: true,
            ..Default::default()
        });
        let mut current = Arc::new(initial);
        let writer = HistoryWriter::new(path, current.clone(), || {}).unwrap();
        writer.save_review("hello", "zh-HANS", true).unwrap();
        writer.flush(&mut current).unwrap();
        writer.stop().unwrap();
        let entry = current.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(entry.review_count, 1);
        assert_eq!(entry.mastery, 1);
    }

    #[test]
    fn anki_tsv_export_escapes_fields_and_reports_rows() {
        let dir = tempfile::tempdir().unwrap();
        let history_path = dir.path().join("history.json");
        let out_path = dir.path().join("vocabulary.tsv");
        let mut history = HistoryStore::default();
        history.record(HistoryEntry {
            source: "line\tword".into(),
            phonetic: "\"x\"\\\n".into(),
            translation: "first\r\nsecond".into(),
            starred: true,
            ..Default::default()
        });
        history.save_to(&history_path).unwrap();
        let (path, count) = history
            .export_starred_anki_tsv_to(&history_path, out_path.clone())
            .unwrap();
        assert_eq!(path, out_path);
        assert_eq!(count, 1);
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "line\\tword\t\"x\"\\\\\\n\tfirst\\r\\nsecond\tglosyn\n"
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(24))]

        #[test]
        fn export_commits_all_bytes_or_preserves_the_previous_file(
            old in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512),
            source in "[^\\p{C}]{1,60}",
            translation in "[^\\p{C}]{1,100}",
        ) {
            use std::os::windows::fs::OpenOptionsExt;
            use proptest::prelude::*;
            crate::config::isolate_data_dir();
            let path = vocabulary_export_path();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &old).unwrap();
            let mut store = HistoryStore::default();
            store.record(HistoryEntry {
                source,
                translation,
                starred: true,
                ..Default::default()
            });
            // Permit in-place writes but deny replacing the destination. An export must
            // never truncate the old file before it can commit the complete new one.
            let locked = fs::OpenOptions::new()
                .read(true)
                .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE, without FILE_SHARE_DELETE
                .open(&path)
                .unwrap();
            let result = store.export_starred_markdown();
            let after_failure = fs::read(&path).unwrap();
            drop(locked);
            prop_assert!(result.is_err());
            prop_assert_eq!(after_failure, old);
            let (exported, markdown) = store.export_starred_markdown().unwrap();
            prop_assert_eq!(exported, path.clone());
            prop_assert_eq!(fs::read_to_string(path).unwrap(), markdown);
        }
    }

    #[test]
    fn readonly_export_preserves_the_previous_file_and_can_retry() {
        crate::config::isolate_data_dir();
        let path = vocabulary_export_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"previous export").unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();
        let store = HistoryStore::default();
        let result = store.export_starred_markdown();
        let after = fs::read(&path).unwrap();
        fs::set_permissions(&path, original_permissions).unwrap();
        assert!(result.is_err());
        assert_eq!(after, b"previous export");
        let (_, markdown) = store.export_starred_markdown().unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), markdown);
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(48))]
        #[test]
        fn failed_history_writes_coalesce_by_key_and_preserve_stars(repeats in 2usize..600, starred_at in 0usize..600) {
            let mut pending = PendingHistory::default();
            for n in 0..repeats {
                pending.record(HistoryEntry { source: "hello".into(), translation: format!("result{n}"),
                    starred: n == starred_at % repeats, ..Default::default() }).unwrap();
            }
            proptest::prop_assert_eq!(pending.entries.len(), 1);
            proptest::prop_assert!(pending.entries[0].entry.starred);
            proptest::prop_assert_eq!(&pending.entries[0].entry.translation, &format!("result{}", repeats - 1));
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(32))]
        #[test]
        fn pending_history_budget_rejects_without_losing_accepted_records(extra in 1usize..80, bytes in 16_000usize..60_000) {
            let mut pending = PendingHistory::default();
            let mut accepted = Vec::new();
            for index in 0..MAX_PENDING_ENTRIES + extra {
                let before = pending.entries.len();
                let version = pending.version;
                let source = format!("word{index}");
                let result = pending.record(HistoryEntry { source: source.clone(), translation: "x".repeat(bytes), starred: true, ..Default::default() });
                if result.is_ok() { accepted.push(source); }
                else {
                    proptest::prop_assert_eq!(pending.entries.len(), before);
                    proptest::prop_assert_eq!(pending.version, version);
                }
                proptest::prop_assert!(pending.bytes() <= MAX_PENDING_BYTES);
                proptest::prop_assert!(pending.entries.len() <= MAX_PENDING_ENTRIES);
            }
            proptest::prop_assert!(accepted.len() < MAX_PENDING_ENTRIES + extra);
            proptest::prop_assert_eq!(pending.entries.iter().map(|pending| pending.entry.source.clone()).collect::<Vec<_>>(), accepted);
        }

        #[test]
        fn acknowledging_an_older_write_keeps_concurrent_changes(count in 1usize..80) {
            let mut pending = PendingHistory::default();
            pending.record(HistoryEntry { source: "same".into(), translation: "old".into(), starred: true, ..Default::default() }).unwrap();
            let saved = pending.version;
            let committed = vec![(pending.entries[0].entry.clone(), pending.entries[0].lookup_increment)];
            for n in 0..count {
                pending.record(HistoryEntry { source: "same".into(), translation: format!("new{n}"), ..Default::default() }).unwrap();
            }
            pending.acknowledge(saved, &committed);
            proptest::prop_assert_eq!(pending.entries.len(), 1);
            proptest::prop_assert_eq!(pending.entries[0].lookup_increment, count as u32);
            proptest::prop_assert!(pending.entries[0].entry.starred);
            proptest::prop_assert_eq!(&pending.entries[0].entry.translation, &format!("new{}", count - 1));
            pending.acknowledge(pending.version, &[]);
            proptest::prop_assert!(pending.entries.is_empty());
        }
    }

    #[test]
    fn worker_exit_fails_a_queued_flush_instead_of_leaving_it_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let (entered_tx, entered_rx) = mpsc::channel();
        let (fail_tx, fail_rx) = mpsc::channel();
        let (exiting_tx, exiting_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first_wake = std::sync::atomic::AtomicBool::new(true);
        let mut current = Arc::new(HistoryStore::default());
        let writer = HistoryWriter::new(path, current.clone(), move || {
            if first_wake.swap(false, std::sync::atomic::Ordering::SeqCst) {
                entered_tx.send(()).unwrap();
                fail_rx.recv().unwrap();
                panic!("injected history worker failure");
            } else {
                exiting_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            }
        })
        .unwrap();
        writer
            .record(HistoryEntry {
                source: "accepted".into(),
                translation: "saved".into(),
                ..Default::default()
            })
            .unwrap();
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        let reply = writer.begin_flush().unwrap();
        fail_tx.send(()).unwrap();
        let result = reply.recv_timeout(std::time::Duration::from_secs(3));
        assert!(
            matches!(result, Ok(Err(_))),
            "flush must receive a worker failure: {result:?}"
        );
        exiting_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        let retry = writer.begin_flush();
        release_tx.send(()).unwrap();
        assert!(writer.poll(&mut current).is_err());
        assert!(current.lookup("accepted", "zh-HANS").is_some());
        assert!(writer.stop().is_err());
        assert!(
            retry.is_err(),
            "a stopping worker must reject new flush requests"
        );
    }

    #[test]
    fn locked_history_accepts_only_a_bounded_backlog_and_recovers_every_star() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        HistoryStore::default().save_to(&path).unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let mut current = Arc::new(HistoryStore::default());
        let writer = HistoryWriter::new(path.clone(), current.clone(), || {}).unwrap();
        for index in 0..MAX_PENDING_ENTRIES {
            writer
                .record(HistoryEntry {
                    source: format!("entry{index}"),
                    translation: "value".into(),
                    starred: true,
                    ..Default::default()
                })
                .unwrap();
        }
        assert!(
            writer
                .record(HistoryEntry {
                    source: "overflow".into(),
                    translation: "value".into(),
                    starred: true,
                    ..Default::default()
                })
                .is_err()
        );
        assert!(writer.flush(&mut current).is_err());
        assert!(current.entries.is_empty());
        drop(locked);
        writer.flush(&mut current).unwrap();
        writer.stop().unwrap();
        assert_eq!(current.starred_count(), MAX_PENDING_ENTRIES);
        assert_eq!(
            HistoryStore::try_load_from(&path).unwrap().starred_count(),
            MAX_PENDING_ENTRIES
        );
    }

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

    #[test]
    fn lookup_index_recovers_after_direct_entries_push_and_compact_save_round_trips() {
        let mut store = HistoryStore::default();
        store.record(HistoryEntry {
            source: "Alpha".into(),
            translation: "甲".into(),
            target_lang: "zh-HANS".into(),
            ..Default::default()
        });
        assert!(store.lookup("alpha", "zh-HANS").is_some());
        store.entries.push(Arc::new(HistoryEntry {
            source: "Beta".into(),
            translation: "乙".into(),
            target_lang: "zh-HANS".into(),
            starred: true,
            ..Default::default()
        }));
        assert!(store.is_starred("beta", "zh-HANS"));
        assert_eq!(store.lookup("alpha", "zh-HANS").unwrap().translation, "甲");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let pretty = serde_json::to_string_pretty(&store).unwrap();
        fs::write(&path, pretty).unwrap();
        let legacy = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(legacy.lookup("beta", "zh-HANS").unwrap().translation, "乙");

        legacy.save_to(&path).unwrap();
        let compact = fs::read_to_string(&path).unwrap();
        assert_eq!(compact.lines().count(), 1);
        assert!(compact.len() < serde_json::to_string_pretty(&legacy).unwrap().len());
        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert!(reloaded.is_starred("beta", "zh-HANS"));
        assert_eq!(
            reloaded.lookup("alpha", "zh-HANS").unwrap().translation,
            "甲"
        );
    }

    #[test]
    fn writer_debounces_records_but_flush_latches_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let current = Arc::new(HistoryStore::default());
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wake_count = wakes.clone();
        let writer = HistoryWriter::with_timings(
            path.clone(),
            current.clone(),
            move || {
                wake_count.fetch_add(1, Ordering::SeqCst);
            },
            Timings {
                debounce: Duration::from_millis(250),
                retry: Duration::from_millis(100),
                idle_exit: Duration::from_secs(30),
            },
        )
        .unwrap();
        for index in 0..5 {
            writer
                .record(HistoryEntry {
                    source: format!("batched{index}"),
                    translation: format!("批量{index}"),
                    ..Default::default()
                })
                .unwrap();
        }
        thread::sleep(Duration::from_millis(80));
        assert!(
            HistoryStore::try_load_from(&path)
                .unwrap()
                .entries
                .is_empty()
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !HistoryStore::try_load_from(&path)
            .unwrap()
            .lookup("batched0", "zh-HANS")
            .is_some()
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(HistoryStore::try_load_from(&path).unwrap().entries.len(), 5);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        writer
            .record(HistoryEntry {
                source: "urgent".into(),
                translation: "立即".into(),
                ..Default::default()
            })
            .unwrap();
        let started = Instant::now();
        let mut live = current.clone();
        writer.begin_flush().unwrap().recv().unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_millis(200));
        writer.poll(&mut live).unwrap();
        assert!(live.lookup("urgent", "zh-HANS").is_some());
        assert!(
            HistoryStore::try_load_from(&path)
                .unwrap()
                .lookup("urgent", "zh-HANS")
                .is_some()
        );
        writer.stop().unwrap();
    }

    #[test]
    fn writer_replays_each_lookup_in_a_coalesced_batch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut initial = HistoryStore::default();
        initial.record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            starred: true,
            lookup_count: 1,
            ..Default::default()
        });
        initial.save_to(&path).unwrap();

        let mut live = Arc::new(initial);
        let writer = HistoryWriter::new(path.clone(), live.clone(), || {}).unwrap();
        for translation in ["你好", "哈喽"] {
            writer
                .record(HistoryEntry {
                    source: "hello".into(),
                    translation: translation.into(),
                    ..Default::default()
                })
                .unwrap();
        }
        writer
            .record(HistoryEntry {
                source: "hello".into(),
                translation: "bonjour".into(),
                target_lang: "fr".into(),
                ..Default::default()
            })
            .unwrap();

        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();

        for history in [
            &live,
            &Arc::new(HistoryStore::try_load_from(&path).unwrap()),
        ] {
            let chinese = history.lookup("hello", "zh-HANS").unwrap();
            assert_eq!(chinese.lookup_count, 3);
            assert!(chinese.starred);
            assert_eq!(history.lookup("hello", "fr").unwrap().lookup_count, 1);
        }
    }

    #[test]
    fn idle_writer_exits_and_restarts_lazily_on_next_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut current = Arc::new(HistoryStore::default());
        let writer = HistoryWriter::with_timings(
            path.clone(),
            current.clone(),
            || {},
            Timings {
                debounce: Duration::from_millis(20),
                retry: Duration::from_millis(50),
                idle_exit: Duration::from_millis(100),
            },
        )
        .unwrap();
        writer
            .record(HistoryEntry {
                source: "first".into(),
                translation: "第一".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut current).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !writer.worker_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(writer.worker_finished());
        writer
            .record(HistoryEntry {
                source: "second".into(),
                translation: "第二".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut current).unwrap();
        assert!(!writer.worker_finished());
        assert!(current.lookup("second", "zh-HANS").is_some());
        writer.stop().unwrap();
        let disk = HistoryStore::try_load_from(&path).unwrap();
        assert!(disk.lookup("first", "zh-HANS").is_some());
        assert!(disk.lookup("second", "zh-HANS").is_some());
    }

    #[test]
    fn old_history_json_defaults_context_sentence_and_fsrs_fields() {
        let history: HistoryStore = serde_json::from_str(
            r#"{"entries":[{"source":"hello","translation":"你好","starred":true,"lookupCount":3,"sourceApp":"code.exe"}]}"#,
        )
        .unwrap();
        let entry = &history.entries[0];
        assert!(entry.context_sentence.is_empty());
        assert_eq!(entry.stability, 0.0);
        assert_eq!(entry.difficulty, 0.0);
        assert_eq!(entry.next_review_at, 0);
        assert_eq!(entry.lookup_count, 3);
        assert_eq!(entry.source_app, "code.exe");
    }

    #[test]
    fn fsrs_reviews_grow_interval_and_forgetting_resets_schedule() {
        let mut entry = HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            starred: true,
            ..Default::default()
        };
        let mut now = 1_700_000_000;
        apply_fsrs_review(&mut entry, ReviewGrade::Good, now);
        assert_eq!(entry.review_count, 1);
        assert_eq!(entry.mastery, 1);
        assert_eq!(entry.last_reviewed_at, now);
        assert_eq!(entry.stability, FSRS_INITIAL_STABILITY);
        assert!((entry.difficulty - 4.7).abs() < 1e-4);
        assert_eq!(entry.next_review_at, now + SECS_PER_DAY);

        let mut previous_interval = entry.next_review_at - now;
        for _ in 0..6 {
            now += previous_interval;
            apply_fsrs_review(&mut entry, ReviewGrade::Good, now);
            let interval = entry.next_review_at - now;
            assert!(
                interval > previous_interval,
                "interval {interval} did not grow past {previous_interval}"
            );
            assert!(entry.stability > FSRS_INITIAL_STABILITY);
            assert!(entry.stability <= FSRS_MAX_STABILITY);
            previous_interval = interval;
        }
        assert_eq!(entry.review_count, 7);
        assert_eq!(entry.mastery, 3);
        assert!(entry.difficulty < 4.7);
        assert!(entry.difficulty >= FSRS_MIN_DIFFICULTY);

        now += previous_interval;
        let difficulty_before_lapse = entry.difficulty;
        apply_fsrs_review(&mut entry, ReviewGrade::Again, now);
        assert_eq!(entry.review_count, 8);
        assert_eq!(entry.mastery, 0);
        assert_eq!(entry.last_reviewed_at, now);
        assert_eq!(entry.stability, FSRS_RELEARN_STABILITY);
        assert!(
            entry.difficulty > difficulty_before_lapse && entry.difficulty <= FSRS_MAX_DIFFICULTY
        );
        assert_eq!(entry.next_review_at, now + FSRS_LAPSE_INTERVAL_SECS);

        now += FSRS_LAPSE_INTERVAL_SECS;
        apply_fsrs_review(&mut entry, ReviewGrade::Good, now);
        assert_eq!(entry.review_count, 9);
        assert_eq!(entry.mastery, 1);
        assert!(entry.stability > FSRS_RELEARN_STABILITY);
        assert!(entry.next_review_at >= now + SECS_PER_DAY);

        let mut bounded = HistoryEntry {
            stability: FSRS_MAX_STABILITY,
            difficulty: 1.0,
            ..Default::default()
        };
        apply_fsrs_review(&mut bounded, ReviewGrade::Good, now);
        assert_eq!(bounded.stability, FSRS_MAX_STABILITY);
        assert_eq!(bounded.difficulty, FSRS_MIN_DIFFICULTY);
        assert_eq!(
            bounded.next_review_at,
            now + FSRS_MAX_STABILITY as u64 * SECS_PER_DAY
        );
    }

    #[test]
    fn flashcard_deck_at_schedules_due_cards_before_future_reviews() {
        let now = 1_700_000_000;
        let history = HistoryStore {
            entries: [
                HistoryEntry {
                    source: "future-later".into(),
                    translation: "a".into(),
                    starred: true,
                    mastery: 1,
                    next_review_at: now + 50,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "never".into(),
                    translation: "b".into(),
                    starred: true,
                    mastery: 1,
                    next_review_at: 0,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "due-now".into(),
                    translation: "c".into(),
                    starred: true,
                    mastery: 1,
                    next_review_at: now,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "future-easy".into(),
                    translation: "d".into(),
                    starred: true,
                    mastery: 0,
                    next_review_at: now + 100,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "future-soon".into(),
                    translation: "e".into(),
                    starred: true,
                    mastery: 1,
                    next_review_at: now + 20,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "unstarred".into(),
                    translation: "f".into(),
                    next_review_at: 0,
                    ..Default::default()
                },
            ]
            .map(Arc::new)
            .into(),
            ..Default::default()
        };
        let deck = history.flashcard_deck_at(10, now);
        assert_eq!(
            deck.iter()
                .map(|entry| entry.source.as_str())
                .collect::<Vec<_>>(),
            [
                "never",
                "due-now",
                "future-easy",
                "future-soon",
                "future-later"
            ]
        );
        assert_eq!(
            history
                .flashcard_deck_at(2, now)
                .iter()
                .map(|entry| entry.source.as_str())
                .collect::<Vec<_>>(),
            ["never", "due-now"]
        );
    }

    #[test]
    fn starred_markdown_and_merge_preserve_context_sentence() {
        let mut store = HistoryStore::default();
        store.record(HistoryEntry {
            source: "ephemeral".into(),
            translation: "短暂的".into(),
            context_sentence: "The joy was ephemeral.".into(),
            starred: true,
            ..Default::default()
        });
        let markdown = store.render_starred_markdown();
        assert!(markdown.contains("- **释义/译文**（"));
        assert!(markdown.contains("- **语境**：The joy was ephemeral.\n"));

        store.record(HistoryEntry {
            source: "ephemeral".into(),
            translation: "转瞬即逝的".into(),
            starred: false,
            ..Default::default()
        });
        assert_eq!(
            store
                .lookup("ephemeral", "zh-HANS")
                .unwrap()
                .context_sentence,
            "The joy was ephemeral."
        );

        let mut other = HistoryStore::default();
        other.entries.push(Arc::new(HistoryEntry {
            source: "ephemeral".into(),
            translation: "短暂的".into(),
            ..Default::default()
        }));
        other.entries.push(Arc::new(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            context_sentence: "Say hello to everyone.".into(),
            ..Default::default()
        }));
        store.merge_missing_from(&other);
        assert_eq!(
            store
                .lookup("ephemeral", "zh-HANS")
                .unwrap()
                .context_sentence,
            "The joy was ephemeral."
        );
        assert_eq!(
            store.lookup("hello", "zh-HANS").unwrap().context_sentence,
            "Say hello to everyone."
        );

        let mut plain = HistoryStore::default();
        plain.record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            starred: true,
            ..Default::default()
        });
        let plain_markdown = plain.render_starred_markdown();
        assert!(!plain_markdown.contains("**语境**"));
        assert!(plain_markdown.ends_with("你好\n\n"));
    }

    #[test]
    fn search_matches_english_chinese_substrings_and_starred_filter() {
        let store = HistoryStore {
            entries: [
                HistoryEntry {
                    source: "configuration".into(),
                    translation: "配置项".into(),
                    context_sentence: "The configuration is loaded.".into(),
                    source_app: "code.exe".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "翻译".into(),
                    translation: "translate".into(),
                    source_app: "browser.exe".into(),
                    starred: true,
                    ..Default::default()
                },
                HistoryEntry {
                    source: "user profile".into(),
                    translation: "用户资料".into(),
                    starred: true,
                    ..Default::default()
                },
            ]
            .map(Arc::new)
            .into(),
            ..Default::default()
        };
        assert_eq!(store.search_indices("", false), vec![0, 1, 2]);
        assert_eq!(store.search_indices("   ", true), vec![1, 2]);
        assert_eq!(store.search_indices("config", false), vec![0]);
        assert_eq!(store.search_indices("翻译", false), vec![1]);
        assert_eq!(store.search_indices("用户", false), vec![2]);
        assert_eq!(store.search_indices("CODE", false), vec![0]);
        assert_eq!(store.search_indices("loaded", false), vec![0]);
        assert_eq!(store.search_indices("translate", true), vec![1]);
        assert_eq!(store.search_indices("translate", false), vec![1]);
        assert!(store.search_indices("不存在", false).is_empty());
    }

    #[test]
    fn search_matches_pinyin_initials_for_common_vocabulary() {
        let sources = [
            "翻译",
            "配置",
            "用户配置",
            "测试",
            "设置",
            "数据",
            "网络",
            "系统",
            "接口",
            "文件",
            "错误",
            "成功",
            "开始",
            "结束",
            "语言",
            "词典",
            "历史",
            "生词",
            "截图",
            "替换",
            "窗口",
            "颜色",
            "深色",
            "浅色",
            "快捷",
            "复制",
            "粘贴",
        ];
        let entries = sources
            .iter()
            .map(|source| HistoryEntry {
                source: (*source).into(),
                translation: "x".into(),
                ..Default::default()
            })
            .map(Arc::new)
            .collect();
        let store = HistoryStore {
            entries,
            ..Default::default()
        };
        let expect = |query: &str, expected: usize| {
            assert!(
                store.search_indices(query, false).contains(&expected),
                "{query} should match {}",
                sources[expected]
            );
        };
        expect("fy", 0);
        expect("pz", 1);
        expect("pz", 2);
        expect("yhpz", 2);
        expect("cs", 3);
        expect("sz", 4);
        expect("wj", 9);
        expect("cw", 10);
        expect("cg", 11);
        expect("ks", 12);
        expect("js", 13);
        expect("yy", 14);
        expect("cd", 15);
        expect("ls", 16);
        expect("sc", 17);
        expect("jt", 18);
        expect("th", 19);
        expect("ck", 20);
        expect("ys", 21);
        expect("ss", 22);
        expect("qs", 23);
        expect("kj", 24);
        expect("fz", 25);
        expect("zt", 26);

        // `sj` is the exact pinyin initials of 数据 and one edit away from 设置 (sz).
        let pinyin_hits = store.search_indices("sj", false);
        assert!(pinyin_hits.contains(&4), "设置 via single-edit pinyin");
        assert!(pinyin_hits.contains(&5), "数据 via exact pinyin");
        assert!(
            pinyin_hits.iter().position(|&i| i == 5) < pinyin_hits.iter().position(|&i| i == 4),
            "exact pinyin ranks before fuzzy pinyin: {pinyin_hits:?}"
        );
    }

    #[test]
    fn search_supports_ascii_subsequence_and_short_word_edits() {
        let store = HistoryStore {
            entries: [
                HistoryEntry {
                    source: "ephemeral".into(),
                    translation: "短暂的".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "config".into(),
                    translation: "配置".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "retry_interval_ms".into(),
                    translation: "重试间隔".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "userId".into(),
                    translation: "用户编号".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "HTTPServer".into(),
                    translation: "服务".into(),
                    ..Default::default()
                },
            ]
            .map(Arc::new)
            .into(),
            ..Default::default()
        };
        assert_eq!(store.search_indices("ephml", false), vec![0]);
        assert_eq!(store.search_indices("cfg", false), vec![1]);
        assert_eq!(store.search_indices("rtry", false), vec![2]);
        assert_eq!(store.search_indices("confgi", false), vec![1]);
        assert_eq!(store.search_indices("retrry", false), vec![2]);
        assert_eq!(store.search_indices("userid", false), vec![3]);
        assert_eq!(store.search_indices("httpsevr", false), vec![4]);
        assert!(store.search_indices("zzzzzz", false).is_empty());
    }

    #[test]
    fn search_combines_multiple_tokens_across_fields() {
        let store = HistoryStore {
            entries: [
                HistoryEntry {
                    source: "翻译".into(),
                    translation: "配置".into(),
                    context_sentence: "Please configure the proxy.".into(),
                    source_app: "code.exe".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "翻译".into(),
                    translation: "translation".into(),
                    context_sentence: "机器翻译".into(),
                    source_app: "browser.exe".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "配置".into(),
                    translation: "settings".into(),
                    source_app: "settings.exe".into(),
                    ..Default::default()
                },
            ]
            .map(Arc::new)
            .into(),
            ..Default::default()
        };
        assert_eq!(store.search_indices("fy pz", false), vec![0]);
        assert_eq!(store.search_indices("翻译 browser", false), vec![1]);
        assert_eq!(store.search_indices("配置 proxy", false), vec![0]);
        assert_eq!(store.search_indices("配置 settings", false), vec![2]);
        assert!(store.search_indices("fy settings", false).is_empty());
    }

    #[test]
    fn search_ranks_prefix_substring_pinyin_then_fuzzy_and_keeps_ties_stable() {
        let store = HistoryStore {
            entries: [
                HistoryEntry {
                    source: "ct".into(),
                    translation: "a".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "测试".into(),
                    translation: "b".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "acsbs".into(),
                    translation: "c".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "csgo".into(),
                    translation: "d".into(),
                    ..Default::default()
                },
                HistoryEntry {
                    source: "csbox".into(),
                    translation: "e".into(),
                    ..Default::default()
                },
            ]
            .map(Arc::new)
            .into(),
            ..Default::default()
        };
        assert_eq!(store.search_indices("cs", false), vec![3, 4, 2, 1, 0]);
    }

    #[test]
    fn search_stays_consistent_with_crud_dedup_and_capacity_trimming() {
        let mut store = HistoryStore::default();
        for index in 0..MAX_UNSTARRED + 10 {
            store.record(HistoryEntry {
                source: format!("word{index}"),
                translation: format!("词{index}"),
                ..Default::default()
            });
        }
        store.record(HistoryEntry {
            source: "翻译".into(),
            translation: "translate".into(),
            starred: true,
            context_sentence: "inline context".into(),
            ..Default::default()
        });
        store.record(HistoryEntry {
            source: "翻译".into(),
            translation: "translate v2".into(),
            ..Default::default()
        });
        assert_eq!(store.entries.len(), MAX_UNSTARRED + 1);
        assert_eq!(store.search_indices("fy", false), vec![0]);
        assert_eq!(
            store.entries[0].context_sentence, "inline context",
            "dedup keeps the contextual example"
        );
        assert_eq!(store.search_indices("fy", true), vec![0]);

        assert!(store.remove("翻译", "zh-HANS"));
        assert!(store.search_indices("fy", false).is_empty());
        assert!(store.search_indices("fy", true).is_empty());

        store.record(HistoryEntry {
            source: "配置".into(),
            translation: "configuration".into(),
            starred: true,
            ..Default::default()
        });
        assert_eq!(store.search_indices("pz", true), vec![0]);
        store.clear_unstarred();
        assert_eq!(store.entries.len(), 1);
        store.record(HistoryEntry {
            source: "ephemeral".into(),
            translation: "短暂的".into(),
            ..Default::default()
        });
        assert_eq!(store.entries.len(), 2);
        assert_eq!(store.search_indices("ephml", false), vec![0]);
        assert_eq!(store.search_indices("pz", false)[0], 1);
        for index in store.search_indices("e", false) {
            assert!(index < store.entries.len());
        }
    }

    #[test]
    fn fsrs_three_tier_grades_order_again_hard_good_intervals() {
        let now = 1_750_000_000u64;
        let base = HistoryEntry {
            source: "ephemeral".into(),
            translation: "短暂的".into(),
            starred: true,
            stability: 2.0,
            difficulty: 5.0,
            mastery: 1,
            ..Default::default()
        };
        let mut again = base.clone();
        let mut hard = base.clone();
        let mut good = base;
        apply_fsrs_review(&mut again, ReviewGrade::Again, now);
        apply_fsrs_review(&mut hard, ReviewGrade::Hard, now);
        apply_fsrs_review(&mut good, ReviewGrade::Good, now);

        assert_eq!(again.mastery, 0);
        assert_eq!(hard.mastery, 1);
        assert_eq!(good.mastery, 2);
        assert!(again.next_review_at < hard.next_review_at);
        assert!(hard.next_review_at < good.next_review_at);
        assert!(again.difficulty > hard.difficulty && hard.difficulty > good.difficulty);
    }

    #[test]
    fn render_starred_markdown_respects_include_context_flag() {
        let mut store = HistoryStore::default();
        store.record(HistoryEntry {
            source: "ephemeral".into(),
            translation: "短暂的".into(),
            context_sentence: "Fame is ephemeral.".into(),
            starred: true,
            ..Default::default()
        });
        let with_ctx = store.render_starred_markdown_with_context(true);
        let without_ctx = store.render_starred_markdown_with_context(false);
        assert!(with_ctx.contains("Fame is ephemeral."));
        assert!(!without_ctx.contains("Fame is ephemeral."));
        assert!(without_ctx.contains("ephemeral"));
    }

    fn wal_test_timings() -> Timings {
        Timings {
            debounce: Duration::from_secs(30),
            retry: Duration::from_millis(50),
            idle_exit: Duration::from_secs(60),
        }
    }

    fn entries_json(store: &HistoryStore) -> serde_json::Value {
        serde_json::to_value(&store.entries).unwrap()
    }

    fn seeded_store() -> HistoryStore {
        let mut store = HistoryStore::default();
        store.record(HistoryEntry {
            source: "seed".into(),
            translation: "种子".into(),
            starred: true,
            ..Default::default()
        });
        store
    }

    #[test]
    fn full_history_uses_incremental_records_and_replays_capacity_evictions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut store = seeded_store();
        for index in 0..MAX_UNSTARRED {
            store.record(HistoryEntry {
                source: format!("seed-{index}"),
                translation: "待测".into(),
                ..Default::default()
            });
        }
        store.save_to(&path).unwrap();
        let original = fs::read(&path).unwrap();
        let mut live = Arc::new(store);
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        for word in ["new", "newer", "seed-0"] {
            writer
                .record(HistoryEntry {
                    source: word.into(),
                    translation: "新增".into(),
                    ..Default::default()
                })
                .unwrap();
            writer.flush(&mut live).unwrap();
            assert_eq!(live.unstarred_count(), MAX_UNSTARRED);
            assert!(live.is_starred("seed", "zh-HANS"));
            assert_eq!(
                entries_json(&live),
                entries_json(&HistoryStore::try_load_from(&path).unwrap())
            );
        }
        writer.stop().unwrap();
        assert!(live.lookup("seed-1", "zh-HANS").is_none());
        assert!(live.lookup("seed-2", "zh-HANS").is_none());
        assert_eq!(live.lookup("seed-0", "zh-HANS").unwrap().lookup_count, 1);
        assert!(
            fs::read(&path).unwrap() == original,
            "ring overflow rewrote the entire history"
        );
        let mut edited = (*live).clone();
        edited.edit(&path, HistoryStore::clear_unstarred).unwrap();
        assert!(!wal_path_for(&path).exists());
        let reopened = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(entries_json(&reopened), entries_json(&edited));
        assert_eq!(reopened.entries.len(), 1);
        assert!(reopened.is_starred("seed", "zh-HANS"));
    }

    #[test]
    fn locked_wal_keeps_history_edits_consistent_with_disk() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let wal = wal_path_for(&path);
        seeded_store().save_to(&path).unwrap();
        let pending = WalRecord {
            base_revision: 0,
            op: WalOperation::Put,
            entry: HistoryEntry {
                source: "temporary".into(),
                translation: "临时内容".into(),
                ..Default::default()
            },
        };
        fs::write(&wal, encode_wal_records(&[pending]).unwrap()).unwrap();
        let mut store = HistoryStore::try_load_from(&path).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&wal)
            .unwrap();
        let result = store.edit(&path, HistoryStore::clear_unstarred);
        assert!(result.is_err());
        assert_eq!(
            entries_json(&store),
            entries_json(&HistoryStore::try_load_from(&path).unwrap())
        );
        drop(lock);
        store.edit(&path, HistoryStore::clear_unstarred).unwrap();
        assert!(!wal.exists());
        assert!(
            HistoryStore::try_load_from(&path)
                .unwrap()
                .lookup("temporary", "zh-HANS")
                .is_none()
        );
    }

    #[test]
    fn locked_wal_after_compaction_acknowledges_committed_batch_once() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let wal = wal_path_for(&path);
        let mut live = Arc::new(seeded_store());
        live.save_to(&path).unwrap();
        fs::write(&wal, []).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&wal)
            .unwrap();
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        let entry = HistoryEntry {
            source: "large".into(),
            translation: "海".repeat(14_000),
            ..Default::default()
        };
        writer.record(entry.clone()).unwrap();
        assert!(writer.flush(&mut live).unwrap_err().contains("已保存"));
        assert!(writer.flush(&mut live).unwrap_err().contains("已保存"));
        assert_eq!(live.lookup("large", "zh-HANS").unwrap().lookup_count, 1);
        assert_eq!(
            entries_json(&live),
            entries_json(&HistoryStore::try_load_from(&path).unwrap())
        );
        drop(lock);
        writer.flush(&mut live).unwrap();
        assert!(!wal.exists());
        writer.record(entry).unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();
        assert_eq!(live.lookup("large", "zh-HANS").unwrap().lookup_count, 2);
        assert!(!wal.exists());
    }

    #[test]
    fn interrupted_wal_cleanup_does_not_restore_cleared_lookups_or_old_reviews() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let wal = wal_path_for(&path);
        let mut live = Arc::new(seeded_store());
        live.save_to(&path).unwrap();
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        writer
            .record(HistoryEntry {
                source: "cleared".into(),
                translation: "已清除".into(),
                ..Default::default()
            })
            .unwrap();
        writer
            .save_review_grade("seed", "zh-HANS", ReviewGrade::Good)
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();
        let stale = fs::read(&wal).unwrap();
        Arc::make_mut(&mut live)
            .edit(&path, |store| {
                store.clear_unstarred();
                assert!(store.record_review("seed", "zh-HANS", false));
            })
            .unwrap();
        fs::write(&wal, stale).unwrap();
        let mut reopened = Arc::new(HistoryStore::try_load_from(&path).unwrap());
        assert!(reopened.lookup("cleared", "zh-HANS").is_none());
        assert_eq!(entries_json(&reopened), entries_json(&live));
        let writer = HistoryWriter::new(path.clone(), reopened.clone(), || {}).unwrap();
        writer
            .record(HistoryEntry {
                source: "fresh".into(),
                translation: "新增".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut reopened).unwrap();
        writer.stop().unwrap();
        let final_store = HistoryStore::try_load_from(&path).unwrap();
        assert!(final_store.lookup("fresh", "zh-HANS").is_some());
        assert_eq!(entries_json(&final_store), entries_json(&reopened));
    }

    #[test]
    fn writer_appends_wal_incrementally_and_replays_full_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut initial = seeded_store();
        initial.record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            starred: true,
            source_app: "editor.exe".into(),
            ..Default::default()
        });
        initial.save_to(&path).unwrap();
        let base_before = fs::read(&path).unwrap();

        let mut live = Arc::new(initial);
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        writer
            .record(HistoryEntry {
                source: "hello".into(),
                translation: "您好".into(),
                ..Default::default()
            })
            .unwrap();
        writer
            .record(HistoryEntry {
                source: "bonjour".into(),
                translation: "你好".into(),
                target_lang: "fr".into(),
                ..Default::default()
            })
            .unwrap();
        writer
            .record(HistoryEntry {
                source: "walrus".into(),
                translation: "海象".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer
            .save_review_grade("hello", "zh-HANS", ReviewGrade::Good)
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();

        assert_eq!(
            fs::read(&path).unwrap(),
            base_before,
            "incremental writes must not rewrite the base snapshot"
        );
        let wal = wal_path_for(&path);
        let wal_bytes = fs::read(&wal).unwrap();
        let lines: Vec<&[u8]> = wal_bytes
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(lines.len(), 4, "three lookups plus one review");
        for line in &lines {
            serde_json::from_slice::<WalRecord>(line).unwrap();
        }

        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(entries_json(&live), entries_json(&reloaded));
        let hello = reloaded.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(hello.lookup_count, 2);
        assert_eq!(hello.source_app, "editor.exe");
        assert_eq!(hello.review_count, 1);
        assert!(hello.last_reviewed_at > 0);
        assert_eq!(reloaded.lookup("bonjour", "fr").unwrap().lookup_count, 1);
        assert_eq!(
            reloaded.lookup("walrus", "zh-HANS").unwrap().translation,
            "海象"
        );
    }

    #[test]
    fn wal_rejects_regression_to_an_earlier_batch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        HistoryStore::default().save_to(&path).unwrap();
        let records = [0, 1, 0].map(|base_revision| WalRecord {
            base_revision,
            op: WalOperation::Put,
            entry: HistoryEntry {
                source: "hello".into(),
                translation: format!("译文 {base_revision}"),
                ..Default::default()
            },
        });
        fs::write(wal_path_for(&path), encode_wal_records(&records).unwrap()).unwrap();
        assert!(HistoryStore::try_load_from(&path).is_err());
    }

    #[test]
    fn wal_rejects_incomplete_legacy_reviews_before_acknowledging_or_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let snapshot =
            r#"{"entries":[{"source":"cat","translation":"","starred":true,"reviewCount":6}]}"#;
        fs::write(&path, snapshot).unwrap();
        let mut current = Arc::new(HistoryStore::try_load_from(&path).unwrap());
        let writer = HistoryWriter::new(path.clone(), current.clone(), || {}).unwrap();
        let result = writer.save_review_grade("cat", "zh-HANS", ReviewGrade::Good);
        writer.flush(&mut current).unwrap();
        writer.stop().unwrap();
        assert!(result.unwrap_err().contains("译文"));
        assert_eq!(fs::read_to_string(&path).unwrap(), snapshot);
        assert!(!wal_path_for(&path).exists());
        let loaded = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(loaded.lookup("cat", "zh-HANS").unwrap().review_count, 6);
        assert!(loaded.flashcard_deck(1).is_empty());
    }

    #[test]
    fn wal_rejects_invalid_lookups_without_blocking_the_next_valid_review() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let snapshot = r#"{"entries":[{"source":"cat","translation":"猫","starred":true}]}"#;
        fs::write(&path, snapshot).unwrap();
        let mut live = Arc::new(HistoryStore::try_load_from(&path).unwrap());
        let writer = HistoryWriter::new(path.clone(), live.clone(), || {}).unwrap();
        let cat = live.flashcard_deck(1).pop().unwrap();
        for entry in [
            HistoryEntry {
                source: "  ".into(),
                ..cat.clone()
            },
            HistoryEntry {
                translation: "\t".into(),
                ..cat.clone()
            },
            HistoryEntry {
                target_lang: String::new(),
                ..cat.clone()
            },
            HistoryEntry {
                stability: f32::NAN,
                ..cat
            },
        ] {
            assert!(writer.record(entry).is_err());
        }
        writer
            .save_review_grade("cat", "zh-HANS", ReviewGrade::Good)
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), snapshot);
        let restored = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(restored.flashcard_deck(1)[0].review_count, 1);
        assert_eq!(entries_json(&live), entries_json(&restored));
    }

    #[test]
    fn wal_rejects_a_bad_batch_before_append_or_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let wal = wal_path_for(&path);
        let store = seeded_store();
        store.save_to(&path).unwrap();
        let snapshot = fs::read(&path).unwrap();
        let valid = store.flashcard_deck(1).pop().unwrap();
        let records = [
            WalRecord {
                base_revision: 0,
                op: WalOperation::Put,
                entry: valid.clone(),
            },
            WalRecord {
                base_revision: 0,
                op: WalOperation::Review,
                entry: HistoryEntry {
                    translation: " ".into(),
                    ..valid
                },
            },
        ];
        for tail in ["\n", r#"{"op":"put""#] {
            fs::write(&wal, tail).unwrap();
            let state = Mutex::new(WalState::default());
            assert!(commit_snapshot(&store, &path, &records, &state).is_err());
            assert_eq!(fs::read(&path).unwrap(), snapshot);
            assert_eq!(fs::read_to_string(&wal).unwrap(), tail);
        }
    }

    #[test]
    fn wal_duplicate_entry_fields_block_read_and_edit_without_modifying_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let wal = wal_path_for(&path);
        let snapshot =
            r#"{"entries":[{"source":"cat","translation":"猫","starred":true,"reviewCount":6}]}"#;
        fs::write(&path, snapshot).unwrap();
        let saved = HistoryStore::try_load_from(&path).unwrap();
        let cat = serde_json::to_string(saved.lookup("cat", "zh-HANS").unwrap()).unwrap();
        for op in ["review", "put"] {
            for duplicate in [
                r#""starred":false"#,
                r#""\u0073tarred":false"#,
                r#""phonetic":"a","phonetic":"b""#,
            ] {
                let entry = cat.replace(
                    r#""starred":true"#,
                    &format!(r#""starred":true,{duplicate}"#),
                );
                for ending in ["\n", ""] {
                    let damaged = format!(r#"{{"op":"{op}","entry":{entry}}}{ending}"#);
                    fs::write(&wal, &damaged).unwrap();
                    let mut recovered = HistoryStore::load_from(&path);
                    let error = recovered.load_error().unwrap();
                    assert!(
                        error.contains("第 1 行") && error.contains("重复"),
                        "{op}: {duplicate}"
                    );
                    assert!(
                        recovered
                            .edit(&path, HistoryStore::clear_unstarred)
                            .is_err()
                    );
                    assert!(recovered.save_to(&path).is_err());
                    assert_eq!(fs::read_to_string(&path).unwrap(), snapshot);
                    assert_eq!(fs::read_to_string(&wal).unwrap(), damaged);
                }
            }
        }
    }

    #[test]
    fn wal_missing_entry_fields_never_overwrite_saved_reviews() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let wal = wal_path_for(&path);
        let snapshot =
            r#"{"entries":[{"source":"cat","translation":"猫","starred":true,"reviewCount":6}]}"#;
        fs::write(&path, snapshot).unwrap();
        let saved = HistoryStore::try_load_from(&path).unwrap();
        let cat = saved.lookup("cat", "zh-HANS").unwrap();
        assert!(cat.starred && cat.review_count == 6 && cat.translation == "猫");
        for op in ["review", "put"] {
            let mut entry = serde_json::to_value(cat).unwrap();
            for required in [
                "translation",
                "targetLang",
                "source",
                "timestamp",
                "sourceLang",
                "service",
                "lookupCount",
                "reviewCount",
                "mastery",
                "lastReviewedAt",
                "starred",
            ] {
                let removed = entry.as_object_mut().unwrap().remove(required).unwrap();
                let damaged = format!("{}\n", serde_json::json!({"op": op, "entry": entry}));
                fs::write(&wal, &damaged).unwrap();
                assert!(
                    HistoryStore::try_load_from(&path).is_err(),
                    "{op}: {required}"
                );
                assert_eq!(fs::read_to_string(&path).unwrap(), snapshot);
                assert_eq!(fs::read_to_string(&wal).unwrap(), damaged);
                entry[required] = removed;
            }
        }
    }

    #[test]
    fn corrupt_complete_wal_records_block_edits_without_overwriting_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let wal = wal_path_for(&path);
        seeded_store().save_to(&path).unwrap();
        let original = fs::read(&path).unwrap();
        for damaged in [
            b"{invalid}\n".as_slice(),
            b"{\"op\":\"review\",\"entry\":{\"source\":\"seed\"}}\n",
            b"{\"op\":\"put\",\"entry\":{\"source\":\"seed\"}}",
            b"{\"op\":\"put\",\"base_revision\":2,\"entry\":{}}\n",
        ] {
            fs::write(&wal, damaged).unwrap();
            let mut recovered = HistoryStore::load_from(&path);
            assert!(recovered.load_error().is_some());
            assert!(
                recovered
                    .edit(&path, HistoryStore::clear_unstarred)
                    .is_err()
            );
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(fs::read(&wal).unwrap(), damaged);
        }
    }

    #[test]
    fn truncated_wal_tail_is_ignored_and_later_appends_still_replay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let initial = seeded_store();
        initial.save_to(&path).unwrap();

        let mut live = Arc::new(initial);
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        writer
            .record(HistoryEntry {
                source: "first".into(),
                translation: "第一".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer
            .record(HistoryEntry {
                source: "second".into(),
                translation: "第二".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();

        let wal = wal_path_for(&path);
        let bytes = fs::read(&wal).unwrap();
        let end = bytes
            .iter()
            .rposition(|&byte| byte != b'\n')
            .map(|index| index + 1)
            .unwrap();
        let start = bytes[..end]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |index| index + 1);
        assert!(end - start > 8);
        fs::write(&wal, &bytes[..start + (end - start) / 2]).unwrap();

        let recovered = HistoryStore::try_load_from(&path).unwrap();
        assert!(recovered.lookup("seed", "zh-HANS").is_some());
        assert!(recovered.lookup("first", "zh-HANS").is_some());
        assert!(recovered.lookup("second", "zh-HANS").is_none());

        let mut live = Arc::new(recovered);
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        writer
            .record(HistoryEntry {
                source: "third".into(),
                translation: "第三".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();

        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert!(reloaded.lookup("seed", "zh-HANS").is_some());
        assert!(reloaded.lookup("first", "zh-HANS").is_some());
        assert!(reloaded.lookup("second", "zh-HANS").is_none());
        assert!(reloaded.lookup("third", "zh-HANS").is_some());
        assert_eq!(entries_json(&reloaded), entries_json(&live));
    }

    #[test]
    fn wal_compacts_after_line_threshold_and_removes_wal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let initial = seeded_store();
        initial.save_to(&path).unwrap();
        let base_before = fs::read(&path).unwrap();

        let mut live = Arc::new(initial);
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        for index in 0..60 {
            writer
                .record(HistoryEntry {
                    source: format!("term{index}"),
                    translation: format!("词条{index}"),
                    ..Default::default()
                })
                .unwrap();
        }
        writer.flush(&mut live).unwrap();
        let wal = wal_path_for(&path);
        assert_eq!(fs::read(&path).unwrap(), base_before);
        let wal_bytes = fs::read(&wal).unwrap();
        assert!(wal_bytes.len() < WAL_MAX_BYTES as usize);
        assert_eq!(
            wal_bytes
                .split(|&byte| byte == b'\n')
                .filter(|line| !line.is_empty())
                .count(),
            60
        );

        for index in 0..4 {
            writer
                .record(HistoryEntry {
                    source: format!("extra{index}"),
                    translation: format!("附加{index}"),
                    ..Default::default()
                })
                .unwrap();
        }
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();

        assert!(
            !wal.exists(),
            "crossing 64 lines must compact and remove the WAL"
        );
        let base_after = fs::read(&path).unwrap();
        assert_ne!(base_after, base_before);
        assert_eq!(
            String::from_utf8(base_after)
                .unwrap()
                .trim_end()
                .lines()
                .count(),
            1
        );
        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(reloaded.entries.len(), 65);
        assert_eq!(entries_json(&reloaded), entries_json(&live));
        for index in 0..60 {
            assert!(
                reloaded
                    .lookup(&format!("term{index}"), "zh-HANS")
                    .is_some()
            );
        }
        for index in 0..4 {
            assert!(
                reloaded
                    .lookup(&format!("extra{index}"), "zh-HANS")
                    .is_some()
            );
        }
    }

    #[test]
    fn wal_compacts_when_a_single_record_exceeds_byte_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let initial = seeded_store();
        initial.save_to(&path).unwrap();
        let base_before = fs::read(&path).unwrap();

        let mut live = Arc::new(initial);
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        let large = "海".repeat(14_000);
        writer
            .record(HistoryEntry {
                source: "large".into(),
                translation: large.clone(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();

        let wal = wal_path_for(&path);
        assert!(!wal.exists());
        assert_ne!(fs::read(&path).unwrap(), base_before);
        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(
            reloaded.lookup("large", "zh-HANS").unwrap().translation,
            large
        );
        assert_eq!(entries_json(&reloaded), entries_json(&live));
    }

    #[test]
    fn legacy_history_json_loads_and_compact_removes_stale_wal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        fs::write(
            &path,
            "{\n  \"entries\": [\n    { \"source\": \"legacy\", \"translation\": \"旧版\" }\n  ]\n}\n",
        )
        .unwrap();
        let legacy = HistoryStore::load_from(&path);
        assert!(legacy.load_error().is_none());
        assert_eq!(legacy.entries.len(), 1);
        assert_eq!(
            legacy.lookup("legacy", "zh-HANS").unwrap().translation,
            "旧版"
        );

        let mut stale = HistoryStore::default();
        stale.record(HistoryEntry {
            source: "stale".into(),
            translation: "陈旧".into(),
            ..Default::default()
        });
        let records = vec![WalRecord {
            base_revision: 0,
            op: WalOperation::Put,
            entry: stale.entries[0].as_ref().clone(),
        }];
        let buffer = encode_wal_records(&records).unwrap();
        let wal = wal_path_for(&path);
        fs::write(&wal, &buffer).unwrap();

        let with_wal = HistoryStore::try_load_from(&path).unwrap();
        assert!(with_wal.lookup("legacy", "zh-HANS").is_some());
        assert!(with_wal.lookup("stale", "zh-HANS").is_some());

        with_wal.save_to(&path).unwrap();
        assert!(!wal.exists());
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(raw.trim_end().lines().count(), 1);
        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(entries_json(&reloaded), entries_json(&with_wal));

        let mut store = reloaded;
        store.record(HistoryEntry {
            source: "direct".into(),
            translation: "直接".into(),
            ..Default::default()
        });
        let records = vec![WalRecord {
            base_revision: store.wal_revision,
            op: WalOperation::Put,
            entry: store.entries[0].as_ref().clone(),
        }];
        let buffer = encode_wal_records(&records).unwrap();
        fs::write(&wal, &buffer).unwrap();
        store.compact_to(&path).unwrap();
        assert!(!wal.exists());
        let after = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(entries_json(&after), entries_json(&store));
    }

    #[test]
    fn history_snapshots_share_unchanged_entries_and_isolate_edits() {
        let mut original = seeded_store();
        original.record(HistoryEntry {
            source: "other".into(),
            translation: "另一个".into(),
            ..Default::default()
        });
        let mut edited = original.clone();
        assert!(Arc::ptr_eq(&edited.entries[0], &original.entries[0]));
        assert!(Arc::ptr_eq(&edited.entries[1], &original.entries[1]));
        assert!(edited.toggle_star("other", "zh-HANS", None));
        assert!(!original.entries[0].starred);
        assert!(!Arc::ptr_eq(&edited.entries[0], &original.entries[0]));
        assert!(Arc::ptr_eq(&edited.entries[1], &original.entries[1]));
        assert!(edited.record_review("seed", "zh-HANS", true));
        assert_eq!(original.entries[1].review_count, 0);
        assert_eq!(edited.entries[1].review_count, 1);
    }

    #[test]
    fn clone_reuses_cached_index_and_records_keep_it_warm() {
        let mut store = HistoryStore::default();
        for entry in [
            HistoryEntry {
                source: "alpha".into(),
                translation: "甲".into(),
                ..Default::default()
            },
            HistoryEntry {
                source: "beta".into(),
                translation: "乙".into(),
                ..Default::default()
            },
            HistoryEntry {
                source: "alpha".into(),
                translation: "甲二".into(),
                ..Default::default()
            },
        ] {
            store.record(entry);
        }
        let base_index = store.cached_index();
        let cloned = store.clone();
        assert!(Arc::ptr_eq(&base_index, &cloned.cached_index()));
        assert_eq!(cloned.lookup("alpha", "zh-HANS").unwrap().lookup_count, 2);

        store.record(HistoryEntry {
            source: "gamma".into(),
            translation: "丙".into(),
            ..Default::default()
        });
        let updated_index = store.cached_index();
        assert!(!Arc::ptr_eq(&updated_index, &base_index));
        assert!(Arc::ptr_eq(&base_index, &cloned.cached_index()));
        assert_eq!(store.lookup("gamma", "zh-HANS").unwrap().translation, "丙");
        assert_eq!(store.lookup("beta", "zh-HANS").unwrap().translation, "乙");
        assert!(cloned.lookup("gamma", "zh-HANS").is_none());
        assert_eq!(cloned.lookup("alpha", "zh-HANS").unwrap().lookup_count, 2);
        drop(cloned);
        drop(base_index);
        drop(updated_index);

        let before = Arc::as_ptr(&store.cached_index()) as usize;
        store.record(HistoryEntry {
            source: "beta".into(),
            translation: "乙新".into(),
            ..Default::default()
        });
        store.record(HistoryEntry {
            source: "delta".into(),
            translation: "丁".into(),
            ..Default::default()
        });
        let after = Arc::as_ptr(&store.cached_index()) as usize;
        assert_eq!(before, after, "unique index should update in place");
        for (term, expected) in [
            ("delta", "丁"),
            ("beta", "乙新"),
            ("gamma", "丙"),
            ("alpha", "甲二"),
        ] {
            assert_eq!(store.lookup(term, "zh-HANS").unwrap().translation, expected);
        }
        assert_eq!(store.search_indices("delta", false), vec![0]);
    }

    #[test]
    fn concurrent_history_writer_records_flush_without_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let initial = seeded_store();
        initial.save_to(&path).unwrap();
        let base_before = fs::read(&path).unwrap();
        let mut live = Arc::new(initial);
        let writer = Arc::new(
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap(),
        );

        for round in 0..2 {
            let mut handles = Vec::new();
            for thread_index in 0..4 {
                let writer = writer.clone();
                handles.push(thread::spawn(move || {
                    for item in 0..10 {
                        writer
                            .record(HistoryEntry {
                                source: format!("concurrent-{round}-{thread_index}-{item}"),
                                translation: format!("并发-{round}-{thread_index}-{item}"),
                                ..Default::default()
                            })
                            .unwrap();
                    }
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
            writer.flush(&mut live).unwrap();
            if round == 0 {
                assert_eq!(fs::read(&path).unwrap(), base_before);
                let wal = wal_path_for(&path);
                let count = fs::read(&wal)
                    .unwrap()
                    .split(|&byte| byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .count();
                assert_eq!(count, 40);
                assert_eq!(
                    HistoryStore::try_load_from(&path).unwrap().entries.len(),
                    41
                );
            }
        }
        let Ok(writer) = Arc::try_unwrap(writer) else {
            panic!("writer still shared after joining record threads");
        };
        writer.stop().unwrap();

        assert!(!wal_path_for(&path).exists());
        assert_ne!(fs::read(&path).unwrap(), base_before);
        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(reloaded.entries.len(), 81);
        assert_eq!(entries_json(&reloaded), entries_json(&live));
        for round in 0..2 {
            for thread_index in 0..4 {
                for item in 0..10 {
                    let term = format!("concurrent-{round}-{thread_index}-{item}");
                    assert!(reloaded.lookup(&term, "zh-HANS").is_some());
                }
            }
        }
    }
    #[test]
    fn writer_reopens_wal_after_external_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let initial = seeded_store();
        initial.save_to(&path).unwrap();
        let mut live = Arc::new(initial);
        let writer =
            HistoryWriter::with_timings(path.clone(), live.clone(), || {}, wal_test_timings())
                .unwrap();
        writer
            .record(HistoryEntry {
                source: "before".into(),
                translation: "之前".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut live).unwrap();
        let wal = wal_path_for(&path);
        assert!(wal.exists());
        // `flush` polls the latest snapshot into `live`; compact externally
        // while the writer still holds its cached WAL handle.
        live.compact_to(&path).unwrap();
        assert!(!wal.exists());

        writer
            .record(HistoryEntry {
                source: "after".into(),
                translation: "之后".into(),
                ..Default::default()
            })
            .unwrap();
        writer.flush(&mut live).unwrap();
        writer.stop().unwrap();

        assert!(wal.exists());
        let reloaded = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(entries_json(&reloaded), entries_json(&live));
        for term in ["seed", "before", "after"] {
            assert!(reloaded.lookup(term, "zh-HANS").is_some(), "{term}");
        }
    }
}
