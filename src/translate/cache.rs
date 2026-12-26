use super::{DictionaryEntry, ProviderResult, Request, Service};
use crate::config::Settings;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_ENTRIES: usize = 300;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const LIFETIME: Duration = Duration::from_secs(15 * 60);
/// Maximum encoded JSON bytes for a single persisted entry.
const MAX_PERSIST_ENTRY_BYTES: usize = 64 * 1024;
/// Hard cap for the persisted file, including header, digest, and newline.
const MAX_PERSIST_FILE_BYTES: u64 = 4 * 1024 * 1024;
const PERSIST_HEADER_PREFIX: &str = "GLOSYN_TRANSLATE_CACHE_V1 ";
const PERSIST_HEADER_BYTES: usize = PERSIST_HEADER_PREFIX.len() + 64 + 1;
const PERSIST_PAYLOAD_PREFIX: &str = "{\"entries\":[";
const PERSIST_PAYLOAD_SUFFIX: &str = "]}";
const PERSIST_PAYLOAD_OVERHEAD: usize = PERSIST_PAYLOAD_PREFIX.len() + PERSIST_PAYLOAD_SUFFIX.len();

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct PersistedCache {
    entries: Vec<PersistedEntry>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct PersistedEntry {
    key: String,
    expires_at: u64,
    result: PersistedResult,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct PersistedResult {
    text: String,
    detected_lang: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dictionary: Option<DictionaryEntry>,
}

/// Borrowed write view so persistence never clones result payloads or thinking.
#[derive(Serialize)]
struct PersistedEntryRef<'a> {
    key: String,
    expires_at: u64,
    result: PersistedResultRef<'a>,
}

#[derive(Serialize)]
struct PersistedResultRef<'a> {
    text: &'a str,
    detected_lang: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dictionary: Option<&'a DictionaryEntry>,
}

impl PersistedResult {
    fn into_provider_result(self) -> ProviderResult {
        ProviderResult {
            text: self.text,
            detected_lang: self.detected_lang,
            dictionary: self.dictionary,
            thinking: None,
        }
    }
}

/// Bounded JSON writer that rejects an entry once its encoded bytes exceed the
/// per-entry limit instead of allocating an arbitrarily large temporary buffer.
struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl LimitedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(data.len()) > self.limit {
            return Err(io::Error::other("persisted cache entry exceeds byte limit"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn persisted_payload_bytes(entries_bytes: usize, entry_count: usize) -> usize {
    PERSIST_PAYLOAD_OVERHEAD + entries_bytes + entry_count.saturating_sub(1)
}

fn serialize_persisted_entry(entry: &Entry, now_unix: u64) -> Option<Vec<u8>> {
    let elapsed = entry.inserted.elapsed();
    if elapsed >= LIFETIME || entry.result.text.trim().is_empty() {
        return None;
    }
    let remaining = LIFETIME - elapsed;
    let expires_at = now_unix
        .saturating_add(remaining.as_secs())
        .saturating_add(u64::from(remaining.subsec_nanos() > 0));
    let persisted = PersistedEntryRef {
        key: hex::encode(entry.key.0),
        expires_at,
        result: PersistedResultRef {
            text: &entry.result.text,
            detected_lang: &entry.result.detected_lang,
            dictionary: entry.result.dictionary.as_ref(),
        },
    };
    let mut writer = LimitedWriter::new(MAX_PERSIST_ENTRY_BYTES);
    serde_json::to_writer(&mut writer, &persisted).ok()?;
    Some(writer.bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QueryKey([u8; 32]);

impl QueryKey {
    pub fn new(req: &Request, service: Service, settings: &Settings) -> Self {
        let mut hash = Sha256::new();
        let mut field = |value: &str| {
            hash.update(value.len().to_le_bytes());
            hash.update(value.as_bytes());
        };
        field(&service.name());
        field(&req.text);
        field(&req.source_lang);
        field(&req.target_lang);
        if matches!(
            service,
            Service::IndexTranslate
                | Service::OpenAI
                | Service::SiliconFlow
                | Service::Zhipu
                | Service::Custom(_)
        ) {
            field(&settings.llm_profile);
            field(&settings.glossary);
            if let Some(style) = settings
                .llm_profile
                .strip_prefix("custom:")
                .and_then(|id| uuid::Uuid::parse_str(id).ok())
                .and_then(|id| settings.custom_styles.iter().find(|style| style.id == id))
            {
                field(&style.prompt);
            }
        }
        let services = &settings.services;
        match service {
            Service::IndexTranslate => field(service.model_name(&services.index_translate.model)),
            Service::OpenAI => {
                field(&services.openai.base_url);
                field(&services.openai.model);
            }
            Service::Custom(id) => {
                if let Some(custom) = services.custom.iter().find(|s| s.id == id) {
                    field(&custom.api.base_url);
                    field(&custom.api.model);
                }
            }
            Service::SiliconFlow => field(&services.siliconflow.model),
            Service::Zhipu => field(&services.zhipu.model),
            _ => {}
        }
        hash.update([req.translation_only as u8, req.polish as u8]);
        if service == Service::Dictionary {
            hash.update(env!("CARGO_PKG_VERSION").as_bytes());
            hash.update(super::dictionary::cache_id().as_bytes());
        }
        Self(hash.finalize().into())
    }
}

struct Entry {
    key: QueryKey,
    result: ProviderResult,
    inserted: Instant,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

#[derive(Default)]
pub struct TranslationCache {
    entries: Vec<Option<Entry>>,
    index: HashMap<QueryKey, usize>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
    bytes: usize,
    dirty: bool,
}

fn entry_bytes(result: &ProviderResult) -> usize {
    result.text.len()
        + result.detected_lang.len()
        + result.dictionary.as_ref().map_or(0, |d| d.storage_bytes())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

impl TranslationCache {
    pub fn get(&mut self, key: QueryKey) -> Option<ProviderResult> {
        self.purge_expired();
        let index = *self.index.get(&key)?;
        self.entries[index]
            .as_ref()
            .map(|entry| entry.result.clone())
    }

    fn purge_expired(&mut self) {
        let mut removed = false;
        while let Some(index) = self.head {
            let expired = self.entries[index]
                .as_ref()
                .is_some_and(|entry| entry.inserted.elapsed() >= LIFETIME);
            if !expired {
                break;
            }
            self.detach(index);
            removed = true;
        }
        if removed {
            self.dirty = true;
        }
    }

    fn evict_oldest(&mut self) {
        if let Some(index) = self.head {
            self.detach(index);
        }
    }

    fn detach(&mut self, index: usize) -> bool {
        let Some(entry) = self.entries[index].take() else {
            return false;
        };
        match entry.prev {
            Some(prev) => {
                if let Some(prev_entry) = self.entries[prev].as_mut() {
                    prev_entry.next = entry.next;
                }
            }
            None => self.head = entry.next,
        }
        match entry.next {
            Some(next) => {
                if let Some(next_entry) = self.entries[next].as_mut() {
                    next_entry.prev = entry.prev;
                }
            }
            None => self.tail = entry.prev,
        }
        self.index.remove(&entry.key);
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        self.free.push(index);
        true
    }

    fn remove_internal(&mut self, key: QueryKey) -> bool {
        match self.index.get(&key).copied() {
            Some(index) => self.detach(index),
            None => false,
        }
    }

    pub fn remove(&mut self, key: QueryKey) {
        if self.remove_internal(key) {
            self.dirty = true;
        }
    }

    fn insert_validated(
        &mut self,
        key: QueryKey,
        result: ProviderResult,
        inserted: Instant,
        bytes: usize,
    ) {
        self.remove_internal(key);
        while self.index.len() >= MAX_ENTRIES || self.bytes + bytes > MAX_BYTES {
            self.evict_oldest();
        }
        let index = match self.free.pop() {
            Some(index) => index,
            None => {
                self.entries.push(None);
                self.entries.len() - 1
            }
        };
        let prev = self.tail;
        self.entries[index] = Some(Entry {
            key,
            result,
            inserted,
            bytes,
            prev,
            next: None,
        });
        match prev {
            Some(prev) => {
                if let Some(prev_entry) = self.entries[prev].as_mut() {
                    prev_entry.next = Some(index);
                }
            }
            None => self.head = Some(index),
        }
        self.tail = Some(index);
        self.index.insert(key, index);
        self.bytes += bytes;
    }

    pub fn insert(&mut self, key: QueryKey, result: &ProviderResult) {
        if result.text.trim().is_empty() {
            return;
        }
        // Reasoning drafts are response-only UI data and never belong in cache.
        let cached = ProviderResult {
            text: result.text.clone(),
            detected_lang: result.detected_lang.clone(),
            dictionary: result.dictionary.clone(),
            thinking: None,
        };
        let bytes = entry_bytes(&cached);
        if bytes > MAX_BYTES {
            return;
        }
        self.insert_validated(key, cached, Instant::now(), bytes);
        self.dirty = true;
    }

    /// Load a persisted cache. Missing, oversized, corrupted, tampered, or
    /// version-mismatched files safely fall back to an empty cache.
    pub fn load_from(path: &Path) -> Self {
        let Ok(file) = fs::File::open(path) else {
            return Self::default();
        };
        let Ok(metadata) = file.metadata() else {
            return Self::default();
        };
        if metadata.len() > MAX_PERSIST_FILE_BYTES {
            return Self::default();
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        let mut limited = file.take(MAX_PERSIST_FILE_BYTES + 1);
        if limited.read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_PERSIST_FILE_BYTES {
            return Self::default();
        }
        let Some(header_end) = bytes.iter().position(|&byte| byte == b'\n') else {
            return Self::default();
        };
        let Ok(header) = std::str::from_utf8(&bytes[..header_end]) else {
            return Self::default();
        };
        let Some(expected_digest) = header.strip_prefix(PERSIST_HEADER_PREFIX) else {
            return Self::default();
        };
        let payload = &bytes[header_end + 1..];
        if hex::encode(Sha256::digest(payload)) != expected_digest {
            return Self::default();
        }
        let Ok(persisted) = serde_json::from_slice::<PersistedCache>(payload) else {
            return Self::default();
        };
        let now_unix = unix_now();
        let now = Instant::now();
        let mut cache = Self::default();
        for item in persisted.entries {
            let Ok(key_bytes) = hex::decode(&item.key) else {
                return Self::default();
            };
            let Ok(key_array) = <[u8; 32]>::try_from(key_bytes.as_slice()) else {
                return Self::default();
            };
            if item.expires_at <= now_unix {
                continue;
            }
            let remaining_secs = (item.expires_at - now_unix).min(LIFETIME.as_secs());
            let remaining = Duration::from_secs(remaining_secs);
            let inserted = now.checked_sub(LIFETIME - remaining).unwrap_or(now);
            let result = item.result.into_provider_result();
            if result.text.trim().is_empty() {
                continue;
            }
            let bytes = entry_bytes(&result);
            if bytes > MAX_BYTES {
                continue;
            }
            cache.insert_validated(QueryKey(key_array), result, inserted, bytes);
        }
        cache
    }

    /// Atomically persist non-expired, non-empty entries. Entries are measured
    /// by their actual encoded JSON bytes; the oldest entries are evicted so the
    /// final file, including its header, never exceeds 4 MiB.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let now_unix = unix_now();
        let max_payload = (MAX_PERSIST_FILE_BYTES as usize).saturating_sub(PERSIST_HEADER_BYTES);
        let mut selected: VecDeque<Vec<u8>> = VecDeque::new();
        let mut entries_bytes = 0usize;
        let mut cursor = self.head;
        while let Some(index) = cursor {
            let Some(entry) = self.entries[index].as_ref() else {
                break;
            };
            cursor = entry.next;
            let Some(encoded) = serialize_persisted_entry(entry, now_unix) else {
                continue;
            };
            entries_bytes += encoded.len();
            selected.push_back(encoded);
            while persisted_payload_bytes(entries_bytes, selected.len()) > max_payload {
                let Some(evicted) = selected.pop_front() else {
                    break;
                };
                entries_bytes -= evicted.len();
            }
        }

        let payload_len = persisted_payload_bytes(entries_bytes, selected.len());
        debug_assert!(PERSIST_HEADER_BYTES + payload_len <= MAX_PERSIST_FILE_BYTES as usize);
        let mut bytes = Vec::with_capacity(PERSIST_HEADER_BYTES + payload_len);
        bytes.extend_from_slice(PERSIST_HEADER_PREFIX.as_bytes());
        bytes.extend_from_slice(&[b'0'; 64]);
        bytes.push(b'\n');

        let mut hasher = Sha256::new();
        hasher.update(PERSIST_PAYLOAD_PREFIX.as_bytes());
        bytes.extend_from_slice(PERSIST_PAYLOAD_PREFIX.as_bytes());
        for (index, encoded) in selected.into_iter().enumerate() {
            if index > 0 {
                hasher.update(b",");
                bytes.push(b',');
            }
            hasher.update(&encoded);
            bytes.extend_from_slice(&encoded);
        }
        hasher.update(PERSIST_PAYLOAD_SUFFIX.as_bytes());
        bytes.extend_from_slice(PERSIST_PAYLOAD_SUFFIX.as_bytes());

        let digest = hex::encode(hasher.finalize());
        bytes[PERSIST_HEADER_PREFIX.len()..PERSIST_HEADER_PREFIX.len() + 64]
            .copy_from_slice(digest.as_bytes());
        debug_assert_eq!(bytes.len(), PERSIST_HEADER_BYTES + payload_len);
        debug_assert!(bytes.len() as u64 <= MAX_PERSIST_FILE_BYTES);
        crate::atomic_file::write_bytes(path, &bytes, "translate-cache", "翻译缓存")
    }

    pub fn clear_disk(path: &Path) -> Result<(), String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("删除翻译缓存失败: {error}")),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::{PosItem, SenseItem};

    #[test]
    fn bounded_results_expire_and_empty_results_are_ignored() {
        let mut cache = TranslationCache::default();
        let mut result = ProviderResult::default();
        cache.insert(QueryKey([0; 32]), &result);
        assert!(cache.index.is_empty());
        result.text = "a".repeat(64 * 1024);
        for i in 0..100 {
            cache.insert(QueryKey([i; 32]), &result);
        }
        assert_eq!(cache.bytes, MAX_BYTES);
        assert!(cache.get(QueryKey([0; 32])).is_none());
        for entry in cache.entries.iter_mut().flatten() {
            if entry.key == QueryKey([36; 32]) {
                entry.inserted -= LIFETIME;
            }
        }
        assert!(cache.get(QueryKey([36; 32])).is_none());
        assert!(cache.get(QueryKey([99; 32])).is_some());
    }

    #[test]
    fn remove_and_replace_keep_index_order_and_bytes_consistent() {
        let mut cache = TranslationCache::default();
        let mut result = ProviderResult {
            text: "first".into(),
            ..Default::default()
        };
        for key in 0..10u8 {
            cache.insert(QueryKey([key; 32]), &result);
        }
        cache.remove(QueryKey([4; 32]));
        assert!(cache.get(QueryKey([4; 32])).is_none());
        assert_eq!(cache.index.len(), 9);
        assert_eq!(cache.bytes, 9 * "first".len());
        result.text = "second".into();
        cache.insert(QueryKey([2; 32]), &result);
        assert_eq!(cache.get(QueryKey([2; 32])).unwrap().text, "second");
        assert_eq!(cache.index.len(), 9);
        assert_eq!(cache.bytes, 8 * "first".len() + "second".len());
        assert_eq!(cache.head, cache.index.get(&QueryKey([0; 32])).copied());
        assert_eq!(cache.tail, cache.index.get(&QueryKey([2; 32])).copied());

        for entry in cache.entries.iter_mut().flatten() {
            entry.inserted -= LIFETIME;
        }
        assert!(cache.get(QueryKey([0; 32])).is_none());
        assert!(cache.index.is_empty());
        assert_eq!(cache.bytes, 0);
        assert!(cache.head.is_none() && cache.tail.is_none());
    }

    #[test]
    fn polish_queries_do_not_share_translation_cache_keys() {
        let settings = Settings::default();
        let mut req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "en".into(),
            translation_only: true,
            polish: false,
        };
        let translated = QueryKey::new(&req, Service::OpenAI, &settings);
        req.polish = true;
        let polished = QueryKey::new(&req, Service::OpenAI, &settings);
        assert!(translated != polished);
    }

    #[test]
    fn only_llm_services_hash_profiles_and_glossaries() {
        let req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            translation_only: false,
            polish: false,
        };
        let first = Settings::default();
        let mut second = first.clone();
        second.llm_profile = "academic".into();
        second.glossary = "hello = 你好".into();
        assert_eq!(
            QueryKey::new(&req, Service::Google, &first),
            QueryKey::new(&req, Service::Google, &second)
        );
        assert_ne!(
            QueryKey::new(&req, Service::IndexTranslate, &first),
            QueryKey::new(&req, Service::IndexTranslate, &second)
        );
        assert_ne!(
            QueryKey::new(&req, Service::OpenAI, &first),
            QueryKey::new(&req, Service::OpenAI, &second)
        );
    }

    #[test]
    fn edits_to_a_custom_style_prompt_invalidate_llm_cache_keys() {
        let style = crate::config::CustomLlmStyle {
            prompt: "First prompt".into(),
            ..Default::default()
        };
        let code = style.code();
        let first = Settings {
            llm_profile: code.clone(),
            custom_styles: vec![style.clone()],
            ..Default::default()
        };
        let mut second = first.clone();
        second.custom_styles[0].prompt = "Updated prompt".into();
        let req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            translation_only: false,
            polish: false,
        };
        assert_ne!(
            QueryKey::new(&req, Service::OpenAI, &first),
            QueryKey::new(&req, Service::OpenAI, &second)
        );
    }

    #[test]
    fn bilibili_model_selection_uses_effective_model_for_cache_keys() {
        let req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            translation_only: false,
            polish: false,
        };
        let default_cfg = Settings::default();
        let mut empty_cfg = default_cfg.clone();
        empty_cfg.services.index_translate.model.clear();
        let mut fast_cfg = default_cfg.clone();
        fast_cfg.services.index_translate.model = "Index-Translate-2B".into();
        let mut large_cfg = default_cfg.clone();
        large_cfg.services.index_translate.model = "Index-Translate-35B-A3B".into();

        assert_eq!(
            QueryKey::new(&req, Service::IndexTranslate, &default_cfg),
            QueryKey::new(&req, Service::IndexTranslate, &empty_cfg)
        );
        assert_ne!(
            QueryKey::new(&req, Service::IndexTranslate, &default_cfg),
            QueryKey::new(&req, Service::IndexTranslate, &fast_cfg)
        );
        assert_ne!(
            QueryKey::new(&req, Service::IndexTranslate, &fast_cfg),
            QueryKey::new(&req, Service::IndexTranslate, &large_cfg)
        );
    }

    fn sample_result(text: &str) -> ProviderResult {
        ProviderResult {
            text: text.into(),
            detected_lang: "en".into(),
            dictionary: Some(DictionaryEntry {
                headword: "hello".into(),
                base_lemma: Some("hell".into()),
                meanings: "interj. 你好".into(),
                pos_items: vec![PosItem {
                    pos: "interj.".into(),
                    meaning: "你好".into(),
                    senses: vec![SenseItem {
                        meaning: "用于问候".into(),
                        detail_pos: "".into(),
                        example_en: "Hello!".into(),
                        example_zh: "你好！".into(),
                    }],
                }],
                phonetic: "həˈləʊ".into(),
                uk_phonetic: "həˈləʊ".into(),
                us_phonetic: "həˈloʊ".into(),
                word_forms: vec![("复数".into(), "hellos".into())],
                derivatives: vec![("派生".into(), "hello".into())],
                ..Default::default()
            }),
            thinking: None,
        }
    }

    fn write_persisted(path: &Path, entries: Vec<PersistedEntry>) {
        let payload = serde_json::to_vec(&PersistedCache { entries }).unwrap();
        let digest = hex::encode(Sha256::digest(&payload));
        let mut bytes = format!("{PERSIST_HEADER_PREFIX}{digest}\n").into_bytes();
        bytes.extend_from_slice(&payload);
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn reasoning_is_stripped_from_memory_and_persisted_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("translate-cache.bin");
        let key = QueryKey([42; 32]);
        let mut cache = TranslationCache::default();
        cache.insert(
            key,
            &ProviderResult {
                text: "译文".into(),
                detected_lang: "en".into(),
                dictionary: None,
                thinking: Some("不应缓存的推理秘密 \"plain\"\\n第二行".into()),
            },
        );
        let cached = cache.get(key).unwrap();
        assert_eq!(cached.text, "译文");
        assert!(cached.thinking.is_none());
        assert!(cache.is_dirty());

        cache.save_to(&path).unwrap();
        let raw = fs::read(&path).unwrap();
        let raw_text = String::from_utf8_lossy(&raw);
        assert!(
            !raw_text.contains("不应缓存的推理秘密"),
            "persisted cache must never contain reasoning text"
        );
        assert!(
            !raw_text.contains("\"thinking\""),
            "persisted cache must not serialize a thinking field"
        );
        let mut loaded = TranslationCache::load_from(&path);
        let restored = loaded.get(key).unwrap();
        assert_eq!(restored.text, "译文");
        assert!(restored.thinking.is_none());
    }

    #[test]
    fn persisted_cache_round_trips_entries_dictionary_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/translate-cache.bin");
        let mut cache = TranslationCache::default();
        let first = QueryKey([1; 32]);
        let second = QueryKey([2; 32]);
        let third = QueryKey([3; 32]);
        let first_result = sample_result("你好");
        let second_result = ProviderResult {
            text: "plain translation".into(),
            detected_lang: "fr".into(),
            dictionary: None,
            ..Default::default()
        };
        let third_result = sample_result("您好");
        cache.insert(first, &first_result);
        cache.insert(second, &second_result);
        cache.insert(third, &third_result);
        assert!(cache.is_dirty());

        cache.save_to(&path).unwrap();
        let raw = fs::read(&path).unwrap();
        let header_end = raw.iter().position(|&byte| byte == b'\n').unwrap();
        assert!(
            std::str::from_utf8(&raw[..header_end])
                .unwrap()
                .starts_with("GLOSYN_TRANSLATE_CACHE_V1 ")
        );

        let mut loaded = TranslationCache::load_from(&path);
        assert!(!loaded.is_dirty());
        assert_eq!(loaded.bytes, cache.bytes);
        assert_eq!(loaded.index.len(), 3);
        assert_eq!(loaded.head, loaded.index.get(&first).copied());
        assert_eq!(loaded.tail, loaded.index.get(&third).copied());
        let restored_first = loaded.get(first).unwrap();
        assert_eq!(restored_first.text, "你好");
        assert_eq!(restored_first.detected_lang, "en");
        assert_eq!(restored_first.dictionary, first_result.dictionary);
        let restored_second = loaded.get(second).unwrap();
        assert_eq!(restored_second.text, "plain translation");
        assert!(restored_second.dictionary.is_none());
        assert_eq!(
            loaded.get(third).unwrap().dictionary,
            third_result.dictionary
        );
    }

    #[test]
    fn persisted_cache_filters_expired_entries_across_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("translate-cache.bin");
        let mut cache = TranslationCache::default();
        let expired = QueryKey([10; 32]);
        let fresh = QueryKey([11; 32]);
        cache.insert(expired, &sample_result("过期"));
        cache.insert(fresh, &sample_result("新鲜"));
        for entry in cache.entries.iter_mut().flatten() {
            if entry.key == expired {
                entry.inserted -= LIFETIME;
            }
        }
        cache.save_to(&path).unwrap();
        let mut loaded = TranslationCache::load_from(&path);
        assert!(loaded.get(expired).is_none());
        assert_eq!(loaded.get(fresh).unwrap().text, "新鲜");
        assert_eq!(loaded.index.len(), 1);
        assert_eq!(loaded.bytes, entry_bytes(&sample_result("新鲜")));

        // Also filter an expiration timestamp that elapses on disk.
        let now_unix = unix_now();
        let entries = vec![
            PersistedEntry {
                key: hex::encode([10u8; 32]),
                expires_at: now_unix.saturating_sub(1),
                result: PersistedResult {
                    text: "已过期".into(),
                    detected_lang: "en".into(),
                    dictionary: None,
                },
            },
            PersistedEntry {
                key: hex::encode([11u8; 32]),
                expires_at: now_unix.saturating_add(60),
                result: PersistedResult {
                    text: "新鲜".into(),
                    detected_lang: "en".into(),
                    dictionary: None,
                },
            },
            PersistedEntry {
                key: hex::encode([12u8; 32]),
                // Far-future timestamps are clamped to the 15 minute lifetime.
                expires_at: now_unix.saturating_add(100_000),
                result: PersistedResult {
                    text: "未来".into(),
                    detected_lang: "en".into(),
                    dictionary: None,
                },
            },
        ];
        write_persisted(&path, entries);
        let mut loaded = TranslationCache::load_from(&path);
        assert!(loaded.get(QueryKey([10; 32])).is_none());
        assert_eq!(loaded.get(fresh).unwrap().text, "新鲜");
        assert_eq!(loaded.get(QueryKey([12; 32])).unwrap().text, "未来");
        let future = loaded
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.key == QueryKey([12; 32]))
            .unwrap();
        assert!(future.inserted.elapsed() < LIFETIME);
        let plain = |text: &str| ProviderResult {
            text: text.into(),
            detected_lang: "en".into(),
            dictionary: None,
            ..Default::default()
        };
        assert_eq!(
            loaded.bytes,
            entry_bytes(&plain("新鲜")) + entry_bytes(&plain("未来"))
        );
    }

    #[test]
    fn corrupted_tampered_or_version_mismatched_cache_files_fall_back_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("translate-cache.bin");
        assert!(TranslationCache::load_from(&path).index.is_empty());

        let mut cache = TranslationCache::default();
        cache.insert(QueryKey([7; 32]), &sample_result("你好"));
        cache.save_to(&path).unwrap();
        let valid = fs::read(&path).unwrap();

        fs::write(&path, &valid[..valid.len() / 2]).unwrap();
        assert!(TranslationCache::load_from(&path).index.is_empty());

        let mut tampered = valid.clone();
        let payload_start = tampered.iter().position(|&b| b == b'\n').unwrap() + 1;
        let target = payload_start + 2;
        tampered[target] = if tampered[target] == b'x' { b'y' } else { b'x' };
        fs::write(&path, &tampered).unwrap();
        assert!(TranslationCache::load_from(&path).index.is_empty());

        let version_mismatch = String::from_utf8_lossy(&valid).replacen(
            "GLOSYN_TRANSLATE_CACHE_V1 ",
            "GLOSYN_TRANSLATE_CACHE_V2 ",
            1,
        );
        fs::write(&path, version_mismatch.as_bytes()).unwrap();
        assert!(TranslationCache::load_from(&path).index.is_empty());

        fs::write(&path, b"not a cache file").unwrap();
        assert!(TranslationCache::load_from(&path).index.is_empty());

        let mut appended = valid.clone();
        appended.extend_from_slice(b"garbage");
        fs::write(&path, appended).unwrap();
        assert!(TranslationCache::load_from(&path).index.is_empty());

        let payload = format!(
            "{{\"entries\":[]}}{}",
            " ".repeat(MAX_PERSIST_FILE_BYTES as usize)
        );
        let digest = hex::encode(Sha256::digest(payload.as_bytes()));
        let oversized = format!("{PERSIST_HEADER_PREFIX}{digest}\n{payload}");
        assert!(oversized.len() as u64 > MAX_PERSIST_FILE_BYTES);
        fs::write(&path, oversized).unwrap();
        assert!(TranslationCache::load_from(&path).index.is_empty());
    }

    #[test]
    fn persisted_cache_skips_oversized_entries_and_enforces_capacity_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("translate-cache.bin");

        let mut cache = TranslationCache::default();
        let raw_too_large = QueryKey([20; 32]);
        let encoded_too_large = QueryKey([21; 32]);
        let fits = QueryKey([22; 32]);
        cache.insert(
            raw_too_large,
            &ProviderResult {
                text: "x".repeat(MAX_PERSIST_ENTRY_BYTES + 1),
                ..Default::default()
            },
        );
        // Raw bytes stay under the per-entry cap, but JSON escaping expands
        // each control byte to six bytes and exceeds it after encoding.
        cache.insert(
            encoded_too_large,
            &ProviderResult {
                text: "\u{1}".repeat(MAX_PERSIST_ENTRY_BYTES / 6 + 10),
                ..Default::default()
            },
        );
        cache.insert(
            fits,
            &ProviderResult {
                text: "y".repeat(MAX_PERSIST_ENTRY_BYTES - 512),
                ..Default::default()
            },
        );
        cache.save_to(&path).unwrap();
        let mut loaded = TranslationCache::load_from(&path);
        assert!(loaded.get(raw_too_large).is_none());
        assert!(loaded.get(encoded_too_large).is_none());
        assert_eq!(
            loaded.get(fits).unwrap().text.len(),
            MAX_PERSIST_ENTRY_BYTES - 512
        );
        assert_eq!(loaded.index.len(), 1);

        let now_unix = unix_now();
        let key_for = |index: u16| {
            let mut bytes = [0u8; 32];
            bytes[..2].copy_from_slice(&index.to_le_bytes());
            bytes
        };
        let too_many: Vec<PersistedEntry> = (0..(MAX_ENTRIES as u16) + 10)
            .map(|index| PersistedEntry {
                key: hex::encode(key_for(index)),
                expires_at: now_unix + 600,
                result: PersistedResult {
                    text: format!("entry{index}"),
                    detected_lang: "en".into(),
                    dictionary: None,
                },
            })
            .collect();
        write_persisted(&path, too_many);
        let loaded = TranslationCache::load_from(&path);
        assert_eq!(loaded.index.len(), MAX_ENTRIES);
        assert!(loaded.bytes <= MAX_BYTES);
        assert_eq!(
            loaded.head,
            loaded.index.get(&QueryKey(key_for(10))).copied()
        );
        assert_eq!(
            loaded.tail,
            loaded
                .index
                .get(&QueryKey(key_for((MAX_ENTRIES as u16) + 9)))
                .copied()
        );

        // A valid file under the 4 MiB disk cap can still exceed the in-memory
        // byte budget once dictionary struct overhead is counted on decode.
        let bulky_result = ProviderResult {
            text: "x".into(),
            detected_lang: "en".into(),
            dictionary: Some(DictionaryEntry {
                word_forms: vec![(String::new(), String::new()); 8_000],
                ..Default::default()
            }),
            thinking: None,
        };
        let per_entry = entry_bytes(&bulky_result);
        assert!(per_entry < MAX_BYTES);
        let entry_count = MAX_BYTES / per_entry + 1;
        let bulky_entries: Vec<PersistedEntry> = (0..entry_count as u16)
            .map(|index| PersistedEntry {
                key: hex::encode(key_for(index)),
                expires_at: now_unix + 600,
                result: PersistedResult {
                    text: "x".into(),
                    detected_lang: "en".into(),
                    dictionary: bulky_result.dictionary.clone(),
                },
            })
            .collect();
        write_persisted(&path, bulky_entries);
        let raw = fs::read(&path).unwrap();
        assert!(raw.len() as u64 <= MAX_PERSIST_FILE_BYTES);
        let mut loaded = TranslationCache::load_from(&path);
        let kept = MAX_BYTES / per_entry;
        assert_eq!(loaded.index.len(), kept);
        assert!(loaded.bytes <= MAX_BYTES);
        assert!(loaded.get(QueryKey(key_for(0))).is_none());
        assert_eq!(
            loaded.head,
            loaded.index.get(&QueryKey(key_for(1))).copied()
        );
        assert_eq!(
            loaded.tail,
            loaded
                .index
                .get(&QueryKey(key_for(entry_count as u16 - 1)))
                .copied()
        );
    }

    #[test]
    fn escaped_entries_evict_oldest_to_keep_the_persisted_file_under_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("translate-cache.bin");
        let mut cache = TranslationCache::default();
        // Raw bytes stay well below MAX_BYTES, while JSON escaping expands each
        // entry sixfold and pushes the full cache past the 4 MiB file cap.
        let text = "\u{1}".repeat(10 * 1024);
        let entry_count = 90u8;
        let keys: Vec<QueryKey> = (0..entry_count)
            .map(|index| QueryKey([index; 32]))
            .collect();
        for &key in &keys {
            cache.insert(
                key,
                &ProviderResult {
                    text: text.clone(),
                    detected_lang: "en".into(),
                    dictionary: None,
                    thinking: Some("推理".repeat(1024)),
                },
            );
        }
        assert!(cache.bytes < MAX_BYTES);
        cache.save_to(&path).unwrap();
        let raw = fs::read(&path).unwrap();
        assert!(raw.len() as u64 <= MAX_PERSIST_FILE_BYTES);
        assert!(raw.len() as u64 > MAX_PERSIST_FILE_BYTES - MAX_PERSIST_ENTRY_BYTES as u64);

        let mut loaded = TranslationCache::load_from(&path);
        assert!(!loaded.index.is_empty());
        assert!(loaded.index.len() < keys.len());
        assert!(loaded.get(keys[0]).is_none());
        let newest = *keys.last().unwrap();
        assert!(loaded.get(newest).is_some());
        let first_kept = keys
            .iter()
            .position(|&key| loaded.index.contains_key(&key))
            .expect("some entries retained");
        assert!(first_kept > 0);
        for (offset, &key) in keys[first_kept..].iter().enumerate() {
            assert!(
                loaded.index.contains_key(&key),
                "missing newer key at offset {offset}"
            );
            assert_eq!(loaded.get(key).unwrap().text, text);
        }
        assert_eq!(loaded.head, loaded.index.get(&keys[first_kept]).copied());
        assert_eq!(loaded.tail, loaded.index.get(&newest).copied());
        assert!(loaded.bytes <= MAX_BYTES);
    }

    #[test]
    fn legacy_v1_cache_with_missing_dictionary_fields_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("translate-cache.bin");
        let now_unix = unix_now();
        let first_key = [51u8; 32];
        let second_key = [52u8; 32];
        let legacy = serde_json::json!({
            "entries": [
                {
                    "key": hex::encode(first_key),
                    "expires_at": now_unix + 600,
                    "result": {
                        "text": "旧版译文",
                        "detected_lang": "en",
                        "dictionary": {
                            "headword": "legacy",
                            "meanings": "n. 旧义项",
                            "pos_items": [
                                {
                                    "pos": "n.",
                                    "meaning": "旧义项",
                                    "senses": [{"meaning": "旧义项"}]
                                },
                                {"pos": "v."}
                            ]
                        }
                    }
                },
                {
                    "key": hex::encode(second_key),
                    "expires_at": now_unix + 600,
                    "result": {"text": "无词典"}
                }
            ]
        });
        let payload = serde_json::to_vec(&legacy).unwrap();
        let digest = hex::encode(Sha256::digest(&payload));
        let mut bytes = format!("{PERSIST_HEADER_PREFIX}{digest}\n").into_bytes();
        bytes.extend_from_slice(&payload);
        fs::write(&path, bytes).unwrap();

        let mut loaded = TranslationCache::load_from(&path);
        assert_eq!(loaded.index.len(), 2);
        let first = loaded.get(QueryKey(first_key)).unwrap();
        assert_eq!(first.text, "旧版译文");
        let dictionary = first.dictionary.expect("legacy dictionary");
        assert_eq!(dictionary.headword, "legacy");
        assert_eq!(dictionary.base_lemma, None);
        assert_eq!(dictionary.phonetic, "");
        assert_eq!(dictionary.uk_phonetic, "");
        assert_eq!(dictionary.us_phonetic, "");
        assert!(dictionary.word_forms.is_empty());
        assert!(dictionary.derivatives.is_empty());
        assert_eq!(
            dictionary.pos_items,
            vec![
                PosItem {
                    pos: "n.".into(),
                    meaning: "旧义项".into(),
                    senses: vec![SenseItem {
                        meaning: "旧义项".into(),
                        ..Default::default()
                    }],
                },
                PosItem {
                    pos: "v.".into(),
                    ..Default::default()
                },
            ]
        );
        let second = loaded.get(QueryKey(second_key)).unwrap();
        assert_eq!(second.text, "无词典");
        assert_eq!(second.detected_lang, "");
        assert!(second.dictionary.is_none());
        assert!(second.thinking.is_none());
    }

    #[test]
    fn dirty_tracking_and_clear_disk_follow_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("translate-cache.bin");
        let mut cache = TranslationCache::default();
        assert!(!cache.is_dirty());
        let key = QueryKey([30; 32]);
        cache.remove(key);
        assert!(!cache.is_dirty());
        cache.insert(key, &sample_result("你好"));
        assert!(cache.is_dirty());
        cache.mark_clean();
        assert!(!cache.is_dirty());
        cache.remove(QueryKey([31; 32]));
        assert!(!cache.is_dirty());
        cache.remove(key);
        assert!(cache.is_dirty());
        cache.mark_clean();

        cache.insert(QueryKey([32; 32]), &sample_result("过期"));
        cache.mark_clean();
        for entry in cache.entries.iter_mut().flatten() {
            entry.inserted -= LIFETIME;
        }
        assert!(cache.get(QueryKey([32; 32])).is_none());
        assert!(cache.is_dirty());

        TranslationCache::clear_disk(&path).unwrap();
        cache.save_to(&path).unwrap();
        assert!(path.exists());
        TranslationCache::clear_disk(&path).unwrap();
        assert!(!path.exists());
        TranslationCache::clear_disk(&path).unwrap();
    }
}
