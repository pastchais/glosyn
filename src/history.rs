//! Zero-cloud local ring-buffer translation history and starred vocabulary.
//!
//! Persisted exclusively in `%APPDATA%\glosyn\history.json` (never uploaded).
//! Unstarred lookups are capped at `MAX_UNSTARRED` (200) entries; starred
//! vocabulary items are preserved indefinitely and can be exported to Markdown.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{config, languages};

pub const MAX_UNSTARRED: usize = 200;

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
        }
    }
}

#[derive(Debug, Default)]
struct TargetIndex {
    exact: HashMap<String, usize>,
    folded: HashMap<String, usize>,
}

#[derive(Debug, Default)]
struct HistoryIndex {
    len: usize,
    targets: HashMap<String, TargetIndex>,
}

impl HistoryIndex {
    fn build(entries: &[HistoryEntry]) -> Self {
        let mut index = Self {
            len: entries.len(),
            targets: HashMap::new(),
        };
        for (position, entry) in entries.iter().enumerate() {
            let source = entry.source.trim();
            let target = index.targets.entry(entry.target_lang.clone()).or_default();
            target.exact.entry(source.to_owned()).or_insert(position);
            if is_plain_lookup_word(source) {
                target
                    .folded
                    .entry(source.to_ascii_lowercase())
                    .or_insert(position);
            }
        }
        index
    }

    fn find(&self, source: &str, target_lang: &str) -> Option<usize> {
        let target = self.targets.get(target_lang)?;
        let exact = target.exact.get(source).copied();
        let folded = is_plain_lookup_word(source)
            .then(|| target.folded.get(&source.to_ascii_lowercase()).copied())
            .flatten();
        match (exact, folded) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(position), None) | (None, Some(position)) => Some(position),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryStore {
    pub entries: Vec<HistoryEntry>,
    #[serde(skip)]
    load_error: Option<String>,
    #[serde(skip)]
    index: RwLock<Option<Arc<HistoryIndex>>>,
}

impl Clone for HistoryStore {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            load_error: self.load_error.clone(),
            index: RwLock::new(None),
        }
    }
}

const MAX_PENDING_ENTRIES: usize = 512;
const MAX_PENDING_BYTES: usize = 8 * 1024 * 1024;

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
    entries: Vec<(u64, HistoryEntry)>,
    reviews: Vec<(u64, String, String, bool)>,
    version: u64,
}

impl PendingHistory {
    fn bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|(_, entry)| {
                entry.source.len()
                    + entry.translation.len()
                    + entry.phonetic.len()
                    + entry.source_app.len()
                    + entry.source_lang.len()
                    + entry.target_lang.len()
                    + entry.service.len()
            })
            .sum::<usize>()
            + self
                .reviews
                .iter()
                .map(|(_, source, target, _)| source.len() + target.len())
                .sum::<usize>()
    }

    fn record(&mut self, mut entry: HistoryEntry) -> Result<(), String> {
        entry.source = entry.source.trim().to_owned();
        entry.translation = entry.translation.trim().to_owned();
        if entry.source.is_empty() || entry.translation.is_empty() {
            return Ok(());
        }
        let existing = self.entries.iter().position(|(_, old)| {
            same_lookup_key(
                &old.source,
                &old.target_lang,
                &entry.source,
                &entry.target_lang,
            )
        });
        let old_bytes = if let Some(index) = existing {
            let old = &self.entries[index].1;
            entry.starred |= old.starred;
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
        self.entries.push((self.version, entry));
        Ok(())
    }

    fn save_review(&mut self, source: &str, target_lang: &str, known: bool) -> Result<(), String> {
        let source = source.trim();
        if source.is_empty() {
            return Ok(());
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
            known,
        ));
        Ok(())
    }

    fn acknowledge(&mut self, version: u64) {
        self.entries.retain(|(changed, _)| *changed > version);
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

struct WorkerShared {
    path: PathBuf,
    committed: Mutex<Arc<HistoryStore>>,
    pending: Arc<Mutex<PendingHistory>>,
    barrier: Arc<Mutex<Option<HistoryBarrier>>>,
    saved: Arc<Mutex<HistoryUpdates>>,
    wake: Wake,
    failed: Arc<AtomicBool>,
    state: Weak<Mutex<WriterState>>,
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
            if has_pending {
                let (version, batch, reviews) = {
                    let pending = shared.pending.lock().expect("pending history");
                    (
                        pending.version,
                        pending
                            .entries
                            .iter()
                            .map(|(_, entry)| entry.clone())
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
                    for entry in batch {
                        next.record(entry);
                    }
                    for (source, target, known) in reviews {
                        next.record_review(&source, &target, known);
                    }
                    next.save_to(&shared.path)?;
                    Ok(Arc::new(next))
                });
                match result {
                    Ok(next) => {
                        *shared.committed.lock().expect("committed history") = next.clone();
                        let remaining = {
                            let mut pending = shared.pending.lock().expect("pending history");
                            pending.acknowledge(version);
                            !pending.entries.is_empty() || !pending.reviews.is_empty()
                        };
                        let mut saved = shared.saved.lock().expect("history updates");
                        saved.snapshot = Some(next);
                        saved.error = None;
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

    pub fn save_review(&self, source: &str, target_lang: &str, known: bool) -> Result<(), String> {
        if self.shared.failed.load(Ordering::SeqCst) {
            return Err("历史写入线程异常退出。".into());
        }
        self.shared
            .pending
            .lock()
            .expect("pending history")
            .save_review(source, target_lang, known)?;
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
        let _ = self.poll(current);
        result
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
    is_plain_lookup_word(a) && is_plain_lookup_word(b) && a.eq_ignore_ascii_case(b)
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
            index: RwLock::new(None),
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
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        crate::atomic_file::write_text(path, &json, "history", "历史记录")
    }

    fn invalidate_index(&mut self) {
        *self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner()) = None;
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
        self.entries.get(position)
    }

    /// Merge entries from `other` that are not already present, preserving any
    /// starred status on matching items.
    pub fn merge_missing_from(&mut self, other: &Self) {
        for item in &other.entries {
            if let Some(existing) = self.entries.iter_mut().find(|e| {
                same_lookup_key(&e.source, &e.target_lang, &item.source, &item.target_lang)
            }) {
                existing.starred |= item.starred;
                existing.lookup_count = existing.lookup_count.max(item.lookup_count);
                existing.review_count = existing.review_count.max(item.review_count);
                existing.mastery = existing.mastery.max(item.mastery);
                existing.last_reviewed_at = existing.last_reviewed_at.max(item.last_reviewed_at);
                if existing.stability == 0.0 {
                    existing.stability = item.stability;
                }
                if existing.difficulty == 0.0 {
                    existing.difficulty = item.difficulty;
                }
                existing.next_review_at = existing.next_review_at.max(item.next_review_at);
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
        self.entries.retain(|existing| {
            let same = same_lookup_key(
                &existing.source,
                &existing.target_lang,
                &incoming.source,
                &incoming.target_lang,
            );
            if same {
                was_starred |= existing.starred;
                lookup_count = lookup_count.max(existing.lookup_count.saturating_add(1));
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
            !same
        });
        incoming.starred = was_starred;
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
        self.entries.insert(0, incoming);
        self.enforce_capacity();
    }

    pub fn record_review(&mut self, source: &str, target_lang: &str, known: bool) -> bool {
        let source = source.trim();
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| same_lookup_key(&entry.source, &entry.target_lang, source, target_lang))
        else {
            return false;
        };
        entry.review_count = entry.review_count.saturating_add(1);
        entry.mastery = if known {
            entry.mastery.saturating_add(1).min(3)
        } else {
            0
        };
        entry.last_reviewed_at = now_secs();
        true
    }

    pub fn flashcard_deck(&self, limit: usize) -> Vec<HistoryEntry> {
        let mut deck: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.starred)
            .cloned()
            .collect();
        deck.sort_by(|left, right| {
            left.mastery
                .cmp(&right.mastery)
                .then_with(|| left.last_reviewed_at.cmp(&right.last_reviewed_at))
                .then_with(|| right.lookup_count.cmp(&left.lookup_count))
        });
        deck.truncate(limit);
        deck
    }

    pub fn lookup(&self, source: &str, target_lang: &str) -> Option<&HistoryEntry> {
        self.lookup_indexed(source, target_lang)
    }

    pub fn search_indices(&self, query: &str, starred_only: bool) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                let matches = (!starred_only || entry.starred)
                    && (q.is_empty()
                        || entry.source.to_lowercase().contains(&q)
                        || entry.translation.to_lowercase().contains(&q)
                        || entry.source_app.to_lowercase().contains(&q));
                matches.then_some(i)
            })
            .collect()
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
        let changed = self.entries.len() != before;
        if changed {
            self.invalidate_index();
        }
        changed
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

    #[cfg(test)]
    pub fn export_starred_markdown(&self) -> Result<(PathBuf, String), String> {
        self.export_starred_markdown_to(&history_path(), vocabulary_export_path())
    }

    pub fn export_starred_markdown_to(
        &self,
        history_path: &Path,
        path: PathBuf,
    ) -> Result<(PathBuf, String), String> {
        let md = self.snapshot(history_path)?.render_starred_markdown();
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
        self.invalidate_index();
    }
}

fn escape_tsv(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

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
        other.entries.push(HistoryEntry {
            source: "hello".into(),
            translation: "嗨".into(),
            review_count: 8,
            mastery: 3,
            last_reviewed_at: 90,
            ..Default::default()
        });
        history.merge_missing_from(&other);
        let entry = history.lookup("hello", "zh-HANS").unwrap();
        assert_eq!(entry.review_count, 8);
        assert_eq!(entry.mastery, 3);
        assert_eq!(entry.last_reviewed_at, 90);
    }

    #[test]
    fn pending_lookup_dedup_preserves_review_metadata() {
        let mut pending = PendingHistory::default();
        pending
            .record(HistoryEntry {
                source: "hello".into(),
                translation: "你好".into(),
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
        let entry = &pending.entries[0].1;
        assert_eq!(entry.review_count, 5);
        assert_eq!(entry.mastery, 1);
        assert_eq!(entry.last_reviewed_at, 80);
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
            entries: vec![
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
            ],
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
            proptest::prop_assert!(pending.entries[0].1.starred);
            proptest::prop_assert_eq!(&pending.entries[0].1.translation, &format!("result{}", repeats - 1));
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
            proptest::prop_assert_eq!(pending.entries.iter().map(|(_, entry)| entry.source.clone()).collect::<Vec<_>>(), accepted);
        }

        #[test]
        fn acknowledging_an_older_write_keeps_concurrent_changes(count in 1usize..80) {
            let mut pending = PendingHistory::default();
            pending.record(HistoryEntry { source: "same".into(), translation: "old".into(), starred: true, ..Default::default() }).unwrap();
            let saved = pending.version;
            for n in 0..count {
                pending.record(HistoryEntry { source: "same".into(), translation: format!("new{n}"), ..Default::default() }).unwrap();
            }
            pending.acknowledge(saved);
            proptest::prop_assert_eq!(pending.entries.len(), 1);
            proptest::prop_assert!(pending.entries[0].1.starred);
            proptest::prop_assert_eq!(&pending.entries[0].1.translation, &format!("new{}", count - 1));
            pending.acknowledge(pending.version);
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
        store.entries.push(HistoryEntry {
            source: "Beta".into(),
            translation: "乙".into(),
            target_lang: "zh-HANS".into(),
            starred: true,
            ..Default::default()
        });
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
}
