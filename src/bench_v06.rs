//! Reproducible Wave 0 -> Wave 3 Release performance & memory baseline harness.
//! Run alone in release mode:
//!   cargo test --release --locked bench_v06::measure_v06_baseline -- --ignored --exact --nocapture --test-threads=1

use std::hint::black_box;
use std::time::Instant;

use crate::config::Settings;
use crate::history::{HistoryEntry, HistoryStore};
use crate::translate::cache::{QueryKey, TranslationCache};
use crate::translate::{ProviderResult, Request, Service, dictionary};

#[repr(C)]
#[allow(non_snake_case)]
struct ProcessMemoryCountersEx {
    cb: u32,
    PageFaultCount: u32,
    PeakWorkingSetSize: usize,
    WorkingSetSize: usize,
    QuotaPeakPagedPoolUsage: usize,
    QuotaPagedPoolUsage: usize,
    QuotaPeakNonPagedPoolUsage: usize,
    QuotaNonPagedPoolUsage: usize,
    PagefileUsage: usize,
    PeakPagefileUsage: usize,
    PrivateUsage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn K32GetProcessMemoryInfo(
        process: isize,
        ppsmem_counters: *mut ProcessMemoryCountersEx,
        cb: u32,
    ) -> i32;
}

fn process_memory_bytes() -> (u64, u64) {
    let mut counters = ProcessMemoryCountersEx {
        cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        PageFaultCount: 0,
        PeakWorkingSetSize: 0,
        WorkingSetSize: 0,
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: 0,
        PeakPagefileUsage: 0,
        PrivateUsage: 0,
    };
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &raw mut counters,
            std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        )
    };
    if ok != 0 {
        (counters.WorkingSetSize as u64, counters.PrivateUsage as u64)
    } else {
        (0, 0)
    }
}

fn measure_us(rounds: usize, repeats: usize, mut run: impl FnMut()) -> (f64, f64) {
    let mut samples = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let start = Instant::now();
        for _ in 0..repeats {
            run();
        }
        samples.push(start.elapsed().as_secs_f64() * 1_000_000.0 / repeats as f64);
    }
    samples.sort_by(f64::total_cmp);
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
    (p50, p95)
}

#[test]
#[ignore = "v0.6 performance and memory baseline; run alone in release mode with --nocapture"]
fn measure_v06_baseline() {
    crate::config::isolate_data_dir();

    let (ws_before_dict, priv_before_dict) = process_memory_bytes();

    // 1. Dictionary cold English lookup
    let t0 = Instant::now();
    let entry = dictionary::lookup("hello").expect("embedded hello");
    assert!(!entry.meanings.is_empty());
    let dict_cold_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let (ws_after_dict, priv_after_dict) = process_memory_bytes();

    // 2. Dictionary cold CJK reverse lookup
    let t1 = Instant::now();
    let rev = dictionary::lookup_cjk_pos("记录").expect("reverse lookup");
    assert!(rev.is_some());
    let reverse_cold_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let (ws_after_rev, priv_after_rev) = process_memory_bytes();

    // 3. Warm dictionary lookup (lemmatized)
    let (dict_warm_p50_us, dict_warm_p95_us) = measure_us(21, 500, || {
        black_box(dictionary::lookup(black_box("configured")).unwrap());
    });

    // 4. Prefix completions
    let (prefix_p50_us, prefix_p95_us) = measure_us(15, 20, || {
        let hits = dictionary::prefix_completions(black_box("config"), 8);
        assert!(!hits.is_empty());
        black_box(hits);
    });

    // 5. Spelling correction suggestions
    let (spell_p50_us, spell_p95_us) = measure_us(11, 5, || {
        let hits = dictionary::suggest_corrections(black_box("ephemerl"), 4);
        assert!(hits.iter().any(|w| w == "ephemeral"));
        black_box(hits);
    });

    // 6. TranslationCache lookup at full capacity (300 entries)
    let settings = Settings::default();
    let mut cache = TranslationCache::default();
    let mut keys = Vec::with_capacity(300);
    for i in 0..300 {
        let req = Request {
            text: format!("cached source text number {i}"),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            translation_only: false,
            polish: false,
        };
        let key = QueryKey::new(&req, Service::Google, &settings);
        cache.insert(
            key,
            &ProviderResult {
                text: format!("缓存译文内容 {i}"),
                detected_lang: "en".into(),
                dictionary: None,
                thinking: None,
            },
        );
        keys.push(key);
    }
    let target_key = keys[150];
    let (cache_hit_p50_us, cache_hit_p95_us) = measure_us(21, 1000, || {
        black_box(cache.get(black_box(target_key)).unwrap());
    });

    // 7. HistoryStore lookup & save (500 entries: 300 starred + 200 unstarred)
    let mut store = HistoryStore::default();
    for i in 0..500 {
        store.entries.push(std::sync::Arc::new(HistoryEntry {
            timestamp: 1_700_000_000 + i as u64,
            source: format!("sample phrase number {i}"),
            translation: format!("示例译文内容编号 {i}，用于评估历史查找与落盘性能。"),
            phonetic: String::new(),
            lookup_count: 1,
            source_app: "code.exe".into(),
            review_count: 0,
            mastery: 0,
            last_reviewed_at: 0,
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            service: "google".into(),
            starred: i < 300,
            ..Default::default()
        }));
    }
    let (hist_lookup_p50_us, hist_lookup_p95_us) = measure_us(21, 500, || {
        black_box(store.lookup(black_box("sample phrase number 450"), "zh-HANS"));
        black_box(store.is_starred(black_box("sample phrase number 250"), "zh-HANS"));
    });
    let tmp = tempfile::tempdir().unwrap();
    let hist_path = tmp.path().join("history.json");
    let (hist_save_p50_us, hist_save_p95_us) = measure_us(11, 3, || {
        store.save_to(&hist_path).unwrap();
    });
    let hist_file_bytes = std::fs::metadata(&hist_path).map(|m| m.len()).unwrap_or(0);

    let report = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "git_hash": env!("GLOSYN_GIT_HASH"),
        "memory_bytes": {
            "ws_before_dict": ws_before_dict,
            "priv_before_dict": priv_before_dict,
            "ws_after_dict": ws_after_dict,
            "priv_after_dict": priv_after_dict,
            "ws_dict_delta": ws_after_dict.saturating_sub(ws_before_dict),
            "priv_dict_delta": priv_after_dict.saturating_sub(priv_before_dict),
            "ws_after_reverse": ws_after_rev,
            "priv_after_reverse": priv_after_rev,
            "ws_total_dict_delta": ws_after_rev.saturating_sub(ws_before_dict),
            "priv_total_dict_delta": priv_after_rev.saturating_sub(priv_before_dict),
        },
        "latency": {
            "dictionary_cold_ms": dict_cold_ms,
            "reverse_cold_ms": reverse_cold_ms,
            "dictionary_warm_p50_us": dict_warm_p50_us,
            "dictionary_warm_p95_us": dict_warm_p95_us,
            "prefix_completions_p50_us": prefix_p50_us,
            "prefix_completions_p95_us": prefix_p95_us,
            "suggest_corrections_p50_us": spell_p50_us,
            "suggest_corrections_p95_us": spell_p95_us,
            "cache_hit_p50_us": cache_hit_p50_us,
            "cache_hit_p95_us": cache_hit_p95_us,
            "history_lookup_p50_us": hist_lookup_p50_us,
            "history_lookup_p95_us": hist_lookup_p95_us,
            "history_save_p50_ms": hist_save_p50_us / 1000.0,
            "history_save_p95_ms": hist_save_p95_us / 1000.0,
            "history_file_bytes": hist_file_bytes,
        }
    });
    println!(
        "V06_BASELINE {}",
        serde_json::to_string_pretty(&report).unwrap()
    );
}
