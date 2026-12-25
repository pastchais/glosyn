use super::{ProviderResult, Request, Service};
use crate::config::Settings;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 300;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const LIFETIME: Duration = Duration::from_secs(15 * 60);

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
        while let Some(index) = self.head {
            let expired = self.entries[index]
                .as_ref()
                .is_some_and(|entry| entry.inserted.elapsed() >= LIFETIME);
            if !expired {
                break;
            }
            self.detach(index);
        }
    }

    fn evict_oldest(&mut self) {
        if let Some(index) = self.head {
            self.detach(index);
        }
    }

    fn detach(&mut self, index: usize) {
        let Some(entry) = self.entries[index].take() else {
            return;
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
    }

    pub fn remove(&mut self, key: QueryKey) {
        if let Some(index) = self.index.get(&key).copied() {
            self.detach(index);
        }
    }

    pub fn insert(&mut self, key: QueryKey, result: &ProviderResult) {
        if result.text.trim().is_empty() {
            return;
        }
        let bytes = result.text.len()
            + result.detected_lang.len()
            + result.dictionary.as_ref().map_or(0, |d| d.storage_bytes());
        if bytes > MAX_BYTES {
            return;
        }
        self.remove(key);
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
            result: result.clone(),
            inserted: Instant::now(),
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
