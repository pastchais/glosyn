//! Dictionary human pronunciation streaming (UK/US) with automatic offline
//! SAPI TTS fallback, active playback tracking, and click-to-stop cancellation.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows::Media::Core::MediaSource;
use windows::Media::Playback::{MediaPlaybackState, MediaPlayer};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceAccent {
    Auto,
    Us,
    Uk,
}

struct SpeakJob {
    seq: u64,
    target_id: String,
    text: String,
    accent: VoiceAccent,
    allow_youdao_audio: bool,
    expected_privacy_epoch: Option<u64>,
    ctx: crate::desktop::Wake,
}

#[derive(Default)]
struct AudioWorkerSlot {
    sender: Option<mpsc::SyncSender<()>>,
    pending: std::sync::Arc<Mutex<Option<SpeakJob>>>,
}

impl AudioWorkerSlot {
    fn submit(
        &mut self,
        job: SpeakJob,
        start: impl FnOnce(
            mpsc::Receiver<()>,
            std::sync::Arc<Mutex<Option<SpeakJob>>>,
        ) -> Result<(), String>,
    ) -> Result<(), String> {
        *self.pending.lock().expect("audio pending") = Some(job);
        if let Some(sender) = &self.sender {
            match sender.try_send(()) {
                Ok(()) | Err(mpsc::TrySendError::Full(())) => return Ok(()),
                Err(mpsc::TrySendError::Disconnected(())) => self.sender = None,
            }
        }
        let (tx, rx) = mpsc::sync_channel(1);
        if let Err(error) = start(rx, self.pending.clone()) {
            self.pending.lock().expect("audio pending").take();
            return Err(error);
        }
        if tx.try_send(()).is_err() {
            self.pending.lock().expect("audio pending").take();
            return Err("朗读线程启动后已退出，请重试。".into());
        }
        self.sender = Some(tx);
        Ok(())
    }
}

#[derive(Default)]
struct PlaybackState {
    active: Option<(u64, String)>,
    error: Option<String>,
}

impl PlaybackState {
    fn finish(&mut self, seq: u64, target: &str, result: Result<(), String>) -> bool {
        if !self
            .active
            .as_ref()
            .is_some_and(|(current, id)| *current == seq && id == target)
        {
            return false;
        }
        self.active = None;
        self.error = result.err();
        true
    }
}

fn finish_playback(
    seq: u64,
    target: &str,
    result: Result<(), String>,
    wake: &crate::desktop::Wake,
) {
    if active_slot()
        .lock()
        .expect("audio state")
        .finish(seq, target, result)
    {
        wake.send();
    }
}

pub fn take_error() -> Option<String> {
    active_slot().lock().expect("audio state").error.take()
}

static CURRENT_GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_TARGET: OnceLock<Mutex<PlaybackState>> = OnceLock::new();
static AUDIO_TX: OnceLock<Mutex<AudioWorkerSlot>> = OnceLock::new();
static AUDIO_PRIVACY_GATE: Mutex<()> = Mutex::new(());
static LOCAL_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LOCAL_SESSION_EPOCH: AtomicU64 = AtomicU64::new(0);

fn active_slot() -> &'static Mutex<PlaybackState> {
    ACTIVE_TARGET.get_or_init(Default::default)
}

/// Whether `target_id` (e.g. `"source"`, `"minimal"`, `"card:OpenAI"`, `"phonetic:us"`)
/// is currently playing audio.
pub fn is_playing(target_id: &str) -> bool {
    active_slot()
        .lock()
        .ok()
        .and_then(|g| g.active.as_ref().map(|(_, id)| id == target_id))
        .unwrap_or(false)
}

/// Stop any in-progress speech or dictionary audio stream immediately.
pub fn stop(ctx: Option<&crate::desktop::Wake>) {
    CURRENT_GEN.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut guard) = active_slot().lock() {
        guard.active = None;
    }
    if let Some(c) = ctx {
        c.send();
    }
}

pub fn set_local_only(local_only: bool) {
    let _guard = AUDIO_PRIVACY_GATE.lock().expect("audio privacy gate");
    if LOCAL_ONLY.swap(local_only, Ordering::AcqRel) != local_only {
        LOCAL_SESSION_EPOCH.fetch_add(1, Ordering::AcqRel);
    }
}

pub(crate) fn local_session_epoch() -> u64 {
    LOCAL_SESSION_EPOCH.load(Ordering::Acquire)
}

fn online_audio_allowed(configured: bool, local_only: bool) -> bool {
    configured && !local_only
}

fn speech_request_is_current(expected_epoch: Option<u64>, current_epoch: u64) -> bool {
    expected_epoch.is_none_or(|expected| expected == current_epoch)
}

fn online_request_allowed(expected_epoch: Option<u64>) -> bool {
    speech_request_is_current(expected_epoch, LOCAL_SESSION_EPOCH.load(Ordering::Acquire))
        && !LOCAL_ONLY.load(Ordering::Acquire)
}

fn poll_online_request_start_with_gate<F: Future>(
    gate: &Mutex<()>,
    allowed: impl FnOnce() -> bool,
    request: &mut std::pin::Pin<Box<F>>,
) -> Option<std::task::Poll<F::Output>> {
    let _guard = gate.lock().expect("audio privacy gate");
    if !allowed() {
        return None;
    }
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    Some(request.as_mut().poll(&mut context))
}

fn poll_online_request_start<F: Future>(
    request: &mut std::pin::Pin<Box<F>>,
    expected_epoch: Option<u64>,
) -> Option<std::task::Poll<F::Output>> {
    poll_online_request_start_with_gate(
        &AUDIO_PRIVACY_GATE,
        || online_request_allowed(expected_epoch),
        request,
    )
}

/// Toggle playback, reporting worker startup failure instead of leaving a playing icon.
pub fn toggle_speak(
    target_id: &str,
    text: String,
    accent: VoiceAccent,
    allow_youdao_audio: bool,
    ctx: crate::desktop::Wake,
) {
    toggle_speak_for_session(target_id, text, accent, allow_youdao_audio, ctx, None);
}

pub(crate) fn toggle_speak_for_session(
    target_id: &str,
    text: String,
    accent: VoiceAccent,
    allow_youdao_audio: bool,
    ctx: crate::desktop::Wake,
    expected_epoch: Option<u64>,
) {
    let _privacy_guard = AUDIO_PRIVACY_GATE.lock().expect("audio privacy gate");
    let epoch = LOCAL_SESSION_EPOCH.load(Ordering::Acquire);
    if !speech_request_is_current(expected_epoch, epoch) {
        return;
    }
    let allow_youdao_audio =
        online_audio_allowed(allow_youdao_audio, LOCAL_ONLY.load(Ordering::Acquire));
    if is_playing(target_id) {
        stop(Some(&ctx));
        return;
    }
    let trimmed = text.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    let seq = CURRENT_GEN.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    {
        let mut state = active_slot().lock().expect("audio state");
        state.active = Some((seq, target_id.to_owned()));
        state.error = None;
    }
    let result = AUDIO_TX
        .get_or_init(Default::default)
        .lock()
        .expect("audio worker")
        .submit(
            SpeakJob {
                seq,
                target_id: target_id.to_owned(),
                text: trimmed,
                accent,
                allow_youdao_audio,
                expected_privacy_epoch: expected_epoch,
                ctx: ctx.clone(),
            },
            |rx, pending| {
                std::thread::Builder::new()
                    .name("audio-player".into())
                    .spawn(move || audio_worker(rx, pending))
                    .map(|_| ())
                    .map_err(|error| format!("无法启动朗读线程：{error}"))
            },
        );
    if let Err(error) = result {
        finish_playback(seq, target_id, Err(error), &ctx);
    }
    ctx.send();
}

fn clean_pronounce_word(text: &str) -> &str {
    text.trim()
        .trim_matches(|c: char| c.is_ascii_punctuation() && !matches!(c, '\'' | '-'))
        .trim()
}

fn is_english_pronounceable(text: &str) -> bool {
    let t = clean_pronounce_word(text);
    if t.is_empty() || t.len() > 48 || t.contains('\n') {
        return false;
    }
    if !t.chars().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    if !t
        .chars()
        .all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '\'' | '’' | ' '))
    {
        return false;
    }
    (1..=4).contains(&t.split_whitespace().count())
}

static RUNTIME_HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();

/// Inject the application's shared Tokio runtime for audio downloads.
pub fn set_runtime_handle(handle: tokio::runtime::Handle) {
    let _ = RUNTIME_HANDLE.set(handle);
}

fn block_on_audio<F: Future>(
    handle: Option<&tokio::runtime::Handle>,
    future: F,
) -> Option<F::Output> {
    if let Some(handle) = handle {
        return Some(handle.block_on(future));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    Some(runtime.block_on(future))
}

fn run_audio_future<F: Future>(future: F) -> Option<F::Output> {
    block_on_audio(RUNTIME_HANDLE.get(), future)
}

fn fetch_dictionary_mp3(
    word: &str,
    accent: VoiceAccent,
    expected_epoch: Option<u64>,
) -> Option<Vec<u8>> {
    let normalized = clean_pronounce_word(word).replace('’', "'");
    if normalized.is_empty() {
        return None;
    }
    let voice_type = match accent {
        VoiceAccent::Uk => "1",
        VoiceAccent::Us | VoiceAccent::Auto => "2",
    };
    let url = reqwest::Url::parse_with_params(
        "https://dict.youdao.com/dictvoice",
        &[("audio", normalized.as_str()), ("type", voice_type)],
    )
    .ok()?;
    let client = crate::translate::providers::shared_client().ok()?;

    run_audio_future(async move {
        tokio::time::timeout(Duration::from_millis(2600), async {
            let mut request = Box::pin(client.get(url).send());
            let resp = match poll_online_request_start(&mut request, expected_epoch)? {
                std::task::Poll::Ready(result) => result.ok()?,
                std::task::Poll::Pending => request.await.ok()?,
            };
            if !resp.status().is_success() {
                return None;
            }
            let bytes = crate::http_body::read_bytes(resp, 2 * 1024 * 1024)
                .await
                .ok()?;
            if bytes.len() < 128 {
                return None;
            }
            Some(bytes)
        })
        .await
        .ok()
        .flatten()
    })
    .flatten()
}

fn play_mp3_in_memory(bytes: &[u8], seq: u64) -> bool {
    let run = || -> windows::core::Result<bool> {
        let stream = InMemoryRandomAccessStream::new()?;
        let out = stream.GetOutputStreamAt(0)?;
        let writer = DataWriter::CreateDataWriter(&out)?;
        writer.WriteBytes(bytes)?;
        let _ = writer.StoreAsync()?.get()?;
        let _ = writer.FlushAsync()?.get()?;
        let _ = writer.DetachStream()?;
        stream.Seek(0)?;

        let source = MediaSource::CreateFromStream(&stream, &HSTRING::from("audio/mpeg"))?;
        let player = MediaPlayer::new()?;
        player.SetSource(&source)?;
        player.Play()?;

        let session = player.PlaybackSession()?;
        let started = Instant::now();
        let mut saw_playing = false;

        while started.elapsed() < Duration::from_secs(12) {
            if CURRENT_GEN.load(Ordering::SeqCst) != seq {
                let _ = player.Pause();
                let _ = player.Close();
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(32));
            let state = session.PlaybackState().unwrap_or(MediaPlaybackState::None);
            if state == MediaPlaybackState::Playing {
                saw_playing = true;
            } else if saw_playing
                && (state == MediaPlaybackState::Paused || state == MediaPlaybackState::None)
            {
                let _ = player.Close();
                return Ok(true);
            } else if !saw_playing && started.elapsed() > Duration::from_millis(1600) {
                let _ = player.Pause();
                let _ = player.Close();
                return Ok(false);
            }
        }
        let _ = player.Pause();
        let _ = player.Close();
        Ok(false)
    };
    run().unwrap_or(false)
}

fn speak_job(job: &SpeakJob, engine: &mut Option<tts::Tts>) -> Result<(), String> {
    if job.allow_youdao_audio
        && online_request_allowed(job.expected_privacy_epoch)
        && is_english_pronounceable(&job.text)
        && let Some(mp3) = fetch_dictionary_mp3(&job.text, job.accent, job.expected_privacy_epoch)
        && CURRENT_GEN.load(Ordering::SeqCst) == job.seq
        && play_mp3_in_memory(&mp3, job.seq)
    {
        return Ok(());
    }
    if CURRENT_GEN.load(Ordering::SeqCst) != job.seq {
        return Ok(());
    }
    if engine.is_none() {
        *engine = Some(tts::Tts::default().map_err(|error| format!("无法启动系统朗读：{error}"))?);
    }
    let tts = engine.as_mut().expect("initialized speech engine");
    tts.stop()
        .map_err(|error| format!("无法停止上次朗读：{error}"))?;
    tts.speak(job.text.clone(), true)
        .map_err(|error| format!("朗读合成失败：{error}"))?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(45) {
        if CURRENT_GEN.load(Ordering::SeqCst) != job.seq {
            tts.stop()
                .map_err(|error| format!("取消朗读失败：{error}"))?;
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(45));
        let speaking = tts
            .is_speaking()
            .map_err(|error| format!("读取朗读状态失败：{error}"))?;
        if !speaking && started.elapsed() >= Duration::from_millis(240) {
            return Ok(());
        }
    }
    tts.stop()
        .map_err(|error| format!("朗读超时且停止失败：{error}"))?;
    Err("朗读超过 45 秒，已停止，请缩短文本后重试。".into())
}

const AUDIO_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

fn listen_audio_jobs(
    rx: mpsc::Receiver<()>,
    pending: std::sync::Arc<Mutex<Option<SpeakJob>>>,
    idle: Duration,
    handle: &mut impl FnMut(&SpeakJob) -> Result<(), String>,
) {
    let mut rx = Some(rx);
    loop {
        let job = {
            let receiver = rx.as_ref().expect("audio receiver");
            match receiver.recv_timeout(idle) {
                Ok(()) => pending.lock().expect("audio pending").take(),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let mut guard = pending.lock().expect("audio pending");
                    if guard.is_none() {
                        // Dropping the receiver under the pending lock makes submit either
                        // enqueue the job before exit or observe Disconnected and start a new worker.
                        drop(rx.take());
                        break;
                    }
                    guard.take()
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };
        let Some(job) = job else {
            continue;
        };
        if CURRENT_GEN.load(Ordering::SeqCst) != job.seq {
            continue;
        }
        let result = handle(&job);
        finish_playback(job.seq, &job.target_id, result, &job.ctx);
    }
}

fn audio_worker(rx: mpsc::Receiver<()>, pending: std::sync::Arc<Mutex<Option<SpeakJob>>>) {
    let mut com_initialized = false;
    let mut engine = None;
    {
        let mut handle = |job: &SpeakJob| -> Result<(), String> {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if !com_initialized {
                    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
                        .ok()
                        .map_err(|error| format!("朗读 COM 初始化失败：{error}"))?;
                    com_initialized = true;
                }
                speak_job(job, &mut engine)
            }))
            .unwrap_or_else(|_| Err("朗读引擎异常退出，请重试。".into()));
            if result.is_err() {
                if let Some(tts) = engine.as_mut() {
                    let _ = tts.stop();
                }
                engine = None;
            }
            result
        };
        listen_audio_jobs(rx, pending, AUDIO_IDLE_TIMEOUT, &mut handle);
    }
    drop(engine);
    if com_initialized {
        unsafe { CoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_job(seq: u64) -> SpeakJob {
        SpeakJob {
            seq,
            target_id: "test".into(),
            text: "hello".into(),
            accent: VoiceAccent::Auto,
            allow_youdao_audio: false,
            expected_privacy_epoch: None,
            ctx: crate::desktop::Wake::channel().0,
        }
    }

    #[test]
    fn badge_speech_drops_requests_after_privacy_changes_and_disables_online_audio() {
        assert!(speech_request_is_current(Some(8), 8));
        assert!(!speech_request_is_current(Some(8), 9));
        assert!(speech_request_is_current(None, 9));
        assert!(online_audio_allowed(true, false));
        assert!(!online_audio_allowed(true, true));
        assert!(!online_audio_allowed(false, false));
    }

    #[test]
    fn online_request_start_is_serialized_with_local_only_changes() {
        let gate = std::sync::Arc::new(Mutex::new(()));
        let local_only = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let polls = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let gate_for_request = gate.clone();
        let local_for_request = local_only.clone();
        let polls_for_request = polls.clone();
        let request_guard = gate.lock().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let request_thread = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            let mut request = Box::pin(std::future::poll_fn(move |_| {
                polls_for_request.fetch_add(1, Ordering::SeqCst);
                std::task::Poll::<()>::Pending
            }));
            poll_online_request_start_with_gate(
                &gate_for_request,
                || !local_for_request.load(Ordering::Acquire),
                &mut request,
            )
        });
        ready_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        local_only.store(true, Ordering::Release);
        drop(request_guard);
        assert!(request_thread.join().unwrap().is_none());
        assert_eq!(polls.load(Ordering::SeqCst), 0);

        let gate = std::sync::Arc::new(Mutex::new(()));
        let local_only = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let order = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let request_order = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let privacy_order = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (setter_attempt_tx, setter_attempt_rx) = mpsc::channel();
        let gate_for_request = gate.clone();
        let local_for_request = local_only.clone();
        let order_for_request = order.clone();
        let request_order_for_request = request_order.clone();
        let request_thread = std::thread::spawn(move || {
            let mut request = Box::pin(std::future::poll_fn(move |_| {
                request_order_for_request.store(
                    order_for_request.fetch_add(1, Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                std::task::Poll::<()>::Pending
            }));
            poll_online_request_start_with_gate(
                &gate_for_request,
                || !local_for_request.load(Ordering::Acquire),
                &mut request,
            )
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let gate_for_setter = gate.clone();
        let local_for_setter = local_only.clone();
        let order_for_setter = order.clone();
        let privacy_order_for_setter = privacy_order.clone();
        let setter_thread = std::thread::spawn(move || {
            setter_attempt_tx.send(()).unwrap();
            let _guard = gate_for_setter.lock().unwrap();
            local_for_setter.store(true, Ordering::Release);
            privacy_order_for_setter.store(
                order_for_setter.fetch_add(1, Ordering::SeqCst),
                Ordering::SeqCst,
            );
        });
        setter_attempt_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        release_tx.send(()).unwrap();
        assert!(matches!(
            request_thread.join().unwrap(),
            Some(std::task::Poll::Pending)
        ));
        setter_thread.join().unwrap();
        assert_eq!(request_order.load(Ordering::SeqCst), 0);
        assert_eq!(privacy_order.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn worker_start_failure_is_reported_and_retry_can_start_a_new_worker() {
        let mut slot = AudioWorkerSlot::default();
        let error = slot.submit(test_job(1), |_, _| Err("thread creation failed".into()));
        assert!(
            error.is_err(),
            "startup must not report success after discarding the job"
        );
        assert!(slot.pending.lock().unwrap().is_none());
        let mut consumer = None;
        slot.submit(test_job(2), |rx, _| {
            consumer = Some(rx);
            Ok(())
        })
        .unwrap();
        consumer
            .unwrap()
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert_eq!(slot.pending.lock().unwrap().as_ref().unwrap().seq, 2);
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]

        #[test]
        fn queued_audio_keeps_only_the_latest_job_and_restarts_after_disconnect(count in 1u64..100) {
            let mut slot = AudioWorkerSlot::default();
            let mut consumer = None;
            slot.submit(test_job(0), |rx, _| { consumer = Some(rx); Ok(()) }).unwrap();
            for seq in 1..=count {
                slot.submit(test_job(seq), |_, _| panic!("a live worker must be reused")).unwrap();
            }
            proptest::prop_assert_eq!(slot.pending.lock().unwrap().as_ref().unwrap().seq, count);
            let receiver = consumer.take().unwrap();
            receiver.try_recv().unwrap();
            proptest::prop_assert!(receiver.try_recv().is_err());
            drop(receiver);
            slot.submit(test_job(count + 1), |rx, _| { consumer = Some(rx); Ok(()) }).unwrap();
            consumer.unwrap().try_recv().unwrap();
            proptest::prop_assert_eq!(slot.pending.lock().unwrap().as_ref().unwrap().seq, count + 1);
        }

        #[test]
        fn stale_audio_completion_never_clears_new_playback(actions in proptest::collection::vec(0u8..5, 1..150)) {
            let mut state = PlaybackState::default();
            let mut seq = 0;
            for action in actions {
                match action {
                    0 => { seq += 1; state.active = Some((seq, "current".into())); state.error = None; }
                    1 => { state.active = None; }
                    2 => {
                        let before = state.active.clone();
                        let error = state.error.clone();
                        proptest::prop_assert!(!state.finish(seq.wrapping_sub(1), "current", Err("late failure".into())));
                        proptest::prop_assert_eq!(&state.active, &before);
                        proptest::prop_assert_eq!(&state.error, &error);
                    }
                    _ => {
                        let had_active = state.active.is_some();
                        let failure = action == 4;
                        let result = if failure { Err("synthesis failed".into()) } else { Ok(()) };
                        proptest::prop_assert_eq!(state.finish(seq, "current", result), had_active);
                        proptest::prop_assert!(state.active.is_none());
                        if had_active { proptest::prop_assert_eq!(state.error.is_some(), failure); }
                    }
                }
            }
        }
    }

    #[test]
    fn detects_short_english_words_and_phrases_for_dictionary_voice() {
        assert!(is_english_pronounceable("serendipity"));
        assert!(is_english_pronounceable("serendipity,"));
        assert!(is_english_pronounceable("don’t"));
        assert!(is_english_pronounceable("state-of-the-art"));
        assert!(is_english_pronounceable("take off"));
        assert!(!is_english_pronounceable("你好"));
        assert!(!is_english_pronounceable(
            "this sentence has way too many words for word audio"
        ));
    }

    #[test]
    fn audio_futures_use_injected_runtime_or_temporary_fallback() {
        assert_eq!(block_on_audio(None, async { 7u8 }), Some(7));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        assert_eq!(
            block_on_audio(Some(runtime.handle()), async { 8u8 }),
            Some(8)
        );
    }

    #[test]
    fn idle_audio_worker_exits_and_slot_starts_fresh_worker_for_next_job() {
        let (tx, rx) = mpsc::sync_channel(1);
        let pending = std::sync::Arc::new(Mutex::new(None));
        let (done_tx, done_rx) = mpsc::channel();
        let listener_pending = pending.clone();
        std::thread::spawn(move || {
            listen_audio_jobs(rx, listener_pending, Duration::from_millis(30), &mut |_| {
                Ok(())
            });
            done_tx.send(()).unwrap();
        });
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(pending.lock().unwrap().is_none());
        drop(tx);

        let mut slot = AudioWorkerSlot::default();
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (exited_tx, exited_rx) = mpsc::channel();
        let first_starts = starts.clone();
        slot.submit(test_job(0), move |rx, pending| {
            first_starts.fetch_add(1, Ordering::SeqCst);
            std::thread::Builder::new()
                .name("test-audio".into())
                .spawn(move || {
                    listen_audio_jobs(rx, pending, Duration::from_millis(30), &mut |_| Ok(()));
                    exited_tx.send(()).unwrap();
                })
                .map(|_| ())
                .map_err(|error| format!("{error}"))
        })
        .unwrap();
        exited_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(slot.pending.lock().unwrap().is_none());

        let second_starts = starts.clone();
        let (handled_tx, handled_rx) = mpsc::channel();
        slot.submit(test_job(0), move |rx, pending| {
            second_starts.fetch_add(1, Ordering::SeqCst);
            std::thread::Builder::new()
                .name("test-audio".into())
                .spawn(move || {
                    rx.recv_timeout(Duration::from_secs(1)).unwrap();
                    let text = pending.lock().unwrap().take().map(|job| job.text);
                    handled_tx.send(text).unwrap();
                })
                .map(|_| ())
                .map_err(|error| format!("{error}"))
        })
        .unwrap();
        assert_eq!(
            handled_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Some("hello".into())
        );
        assert_eq!(starts.load(Ordering::SeqCst), 2);
    }
}
