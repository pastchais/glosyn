//! Dictionary human pronunciation streaming (UK/US) with automatic offline
//! SAPI TTS fallback, active playback tracking, and click-to-stop cancellation.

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
    ctx: egui::Context,
}

static CURRENT_GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_TARGET: OnceLock<Mutex<Option<(u64, String)>>> = OnceLock::new();
static AUDIO_TX: OnceLock<mpsc::Sender<SpeakJob>> = OnceLock::new();

fn active_slot() -> &'static Mutex<Option<(u64, String)>> {
    ACTIVE_TARGET.get_or_init(|| Mutex::new(None))
}

/// Whether `target_id` (e.g. `"source"`, `"minimal"`, `"card:OpenAI"`, `"phonetic:us"`)
/// is currently playing audio.
pub fn is_playing(target_id: &str) -> bool {
    active_slot()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|(_, id)| id == target_id))
        .unwrap_or(false)
}

/// Stop any in-progress speech or dictionary audio stream immediately.
pub fn stop(ctx: Option<&egui::Context>) {
    CURRENT_GEN.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut guard) = active_slot().lock() {
        *guard = None;
    }
    if let Some(c) = ctx {
        c.request_repaint();
    }
}

/// Toggle playback for `target_id`: if `target_id` is already speaking, stops it;
/// otherwise cancels any other active speech and plays `text`.
pub fn toggle_speak(
    target_id: &str,
    text: String,
    accent: VoiceAccent,
    allow_youdao_audio: bool,
    ctx: egui::Context,
) {
    if is_playing(target_id) {
        stop(Some(&ctx));
        return;
    }
    let trimmed = text.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    let seq = CURRENT_GEN.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    if let Ok(mut guard) = active_slot().lock() {
        *guard = Some((seq, target_id.to_owned()));
    }
    ctx.request_repaint();

    let tx = AUDIO_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SpeakJob>();
        std::thread::spawn(move || audio_worker(rx));
        tx
    });
    let _ = tx.send(SpeakJob {
        seq,
        target_id: target_id.to_owned(),
        text: trimmed,
        accent,
        allow_youdao_audio,
        ctx,
    });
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

fn audio_http_client() -> Option<reqwest::Client> {
    static CLIENT: OnceLock<Mutex<(Option<String>, Option<reqwest::Client>)>> = OnceLock::new();
    let proxy = crate::platform::system_proxy_url();
    let build = |proxy_url: &Option<String>| -> Option<reqwest::Client> {
        let mut builder = reqwest::Client::builder().timeout(Duration::from_millis(2600));
        if let Some(url) = proxy_url
            && let Ok(p) = reqwest::Proxy::all(url)
        {
            builder = builder.proxy(p);
        }
        builder.build().ok()
    };
    let cache = CLIENT.get_or_init(|| Mutex::new((proxy.clone(), build(&proxy))));
    if let Ok(mut guard) = cache.lock() {
        if guard.0 != proxy || guard.1.is_none() {
            guard.0 = proxy.clone();
            guard.1 = build(&proxy);
        }
        return guard.1.clone();
    }
    build(&proxy)
}

fn fetch_dictionary_mp3(word: &str, accent: VoiceAccent) -> Option<Vec<u8>> {
    static RT: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    let rt = RT
        .get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()?;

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
    let client = audio_http_client()?;

    rt.block_on(async move {
        let resp = client.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        if bytes.len() < 128 {
            return None;
        }
        Some(bytes.to_vec())
    })
}

fn play_mp3_in_memory(bytes: &[u8], seq: u64, ctx: &egui::Context) -> bool {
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
            ctx.request_repaint_after(Duration::from_millis(36));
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
        Ok(saw_playing)
    };
    run().unwrap_or(false)
}

fn audio_worker(rx: mpsc::Receiver<SpeakJob>) {
    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut engine = tts::Tts::default().ok();

    while let Ok(mut job) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            job = newer;
        }
        if CURRENT_GEN.load(Ordering::SeqCst) != job.seq {
            if let Some(tts) = engine.as_mut() {
                let _ = tts.stop();
            }
            continue;
        }
        if let Some(tts) = engine.as_mut() {
            let _ = tts.stop();
        }

        let mut played_online = false;
        if job.allow_youdao_audio
            && is_english_pronounceable(&job.text)
            && let Some(mp3) = fetch_dictionary_mp3(&job.text, job.accent)
        {
            if CURRENT_GEN.load(Ordering::SeqCst) == job.seq {
                played_online = play_mp3_in_memory(&mp3, job.seq, &job.ctx);
            } else {
                played_online = true;
            }
        }

        if !played_online && CURRENT_GEN.load(Ordering::SeqCst) == job.seq {
            if engine.is_none() {
                engine = tts::Tts::default().ok();
            }
            if let Some(tts) = engine.as_mut() {
                let _ = tts.stop();
                if tts.speak(job.text.clone(), true).is_ok() {
                    let started = Instant::now();
                    let min_hold = Duration::from_millis(240);
                    let max_hold = Duration::from_secs(45);
                    while started.elapsed() < max_hold {
                        if CURRENT_GEN.load(Ordering::SeqCst) != job.seq {
                            let _ = tts.stop();
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(45));
                        job.ctx.request_repaint_after(Duration::from_millis(60));
                        let speaking = tts.is_speaking().unwrap_or(false);
                        if !speaking && started.elapsed() >= min_hold {
                            break;
                        }
                    }
                }
            }
        }

        let mut cleared = false;
        if let Ok(mut guard) = active_slot().lock()
            && guard
                .as_ref()
                .is_some_and(|(g, id)| *g == job.seq && *id == job.target_id)
        {
            *guard = None;
            cleared = true;
        }
        if cleared {
            job.ctx.request_repaint();
        }
    }

    if com_hr.is_ok() {
        unsafe { CoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
