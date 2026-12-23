use super::{ProviderResult, Request, Service};
use crate::config::Settings;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 300;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const LIFETIME: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

#[derive(Default)]
pub struct TranslationCache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

impl TranslationCache {
    pub fn get(&mut self, key: QueryKey) -> Option<ProviderResult> {
        while self
            .entries
            .front()
            .is_some_and(|entry| entry.inserted.elapsed() >= LIFETIME)
        {
            self.remove_at(0);
        }
        self.entries
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.result.clone())
    }

    fn remove_at(&mut self, index: usize) {
        if let Some(entry) = self.entries.remove(index) {
            self.bytes -= entry.bytes;
        }
    }

    pub fn remove(&mut self, key: QueryKey) {
        if let Some(index) = self.entries.iter().position(|entry| entry.key == key) {
            self.remove_at(index);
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
        while self.entries.len() >= MAX_ENTRIES || self.bytes + bytes > MAX_BYTES {
            self.remove_at(0);
        }
        self.entries.push_back(Entry {
            key,
            result: result.clone(),
            inserted: Instant::now(),
            bytes,
        });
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
        assert!(cache.entries.is_empty());
        result.text = "a".repeat(64 * 1024);
        for i in 0..100 {
            cache.insert(QueryKey([i; 32]), &result);
        }
        assert_eq!(cache.bytes, MAX_BYTES);
        assert!(cache.get(QueryKey([0; 32])).is_none());
        cache.entries.front_mut().unwrap().inserted -= LIFETIME;
        assert!(cache.get(QueryKey([36; 32])).is_none());
        assert!(cache.get(QueryKey([99; 32])).is_some());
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
}
