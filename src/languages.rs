pub const ZH_HANS: &str = "zh-HANS";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LanguagePair {
    pub native: String,
    pub foreign: String,
}

impl LanguagePair {
    pub fn suggested(previous: &str) -> Self {
        let preferred = windows::Globalization::ApplicationLanguages::Languages()
            .ok()
            .and_then(|values| values.GetAt(0).ok())
            .map(|s| s.to_string());
        Self::from_locale(preferred.as_deref().unwrap_or(""), previous)
    }

    fn from_locale(locale: &str, previous: &str) -> Self {
        let code = locale
            .split('-')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let known = list();
        let native = known
            .iter()
            .find(|s| same_language(s, &code))
            .map(String::as_str)
            .unwrap_or(ZH_HANS);
        let foreign = if !same_language(previous, native)
            && known.iter().any(|s| same_language(s, previous))
        {
            canonical(previous)
        } else if native == "en" {
            ZH_HANS
        } else {
            "en"
        };
        Self {
            native: native.into(),
            foreign: foreign.into(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let supported = list();
        if !supported.contains(&self.native) || !supported.contains(&self.foreign) {
            return Err("请选择支持的母语和常用外语。".into());
        }
        if same_language(&self.native, &self.foreign) {
            return Err("母语和常用外语需要选择不同的语言。".into());
        }
        Ok(())
    }

    pub fn target(&self, source: &str) -> &str {
        if same_language(source, &self.native) {
            &self.foreign
        } else {
            &self.native
        }
    }
}

pub fn list() -> Vec<String> {
    [
        "zh-HANS", "en", "ja", "ko", "fr", "de", "ru", "es", "pt", "it", "ar", "th", "he", "el",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

pub fn name(code: &str) -> &'static str {
    match code {
        "zh-HANS" => "中文（简体）",
        "zh" => "中文（简体）",
        "en" => "英语",
        "ja" => "日语",
        "ko" => "韩语",
        "fr" => "法语",
        "de" => "德语",
        "ru" => "俄语",
        "es" => "西班牙语",
        "pt" => "葡萄牙语",
        "it" => "意大利语",
        "ar" => "阿拉伯语",
        "th" => "泰语",
        "he" => "希伯来语",
        "el" => "希腊语",
        "auto" => "自动检测",
        _ => "未知语言",
    }
}

/// Compact display name for tight header capsules so labels never truncate.
pub fn short_name(code: &str) -> &'static str {
    match code {
        "zh-HANS" | "zh" => "简体中文",
        "auto" => "自动",
        other => name(other),
    }
}

pub fn english_name(code: &str) -> &'static str {
    match code {
        "zh-HANS" => "Simplified Chinese",
        "zh" => "Simplified Chinese",
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "ru" => "Russian",
        "es" => "Spanish",
        "pt" => "Portuguese",
        "it" => "Italian",
        "ar" => "Arabic",
        "th" => "Thai",
        "he" => "Hebrew",
        "el" => "Greek",
        _ => "",
    }
}

/// Normalize internal/detected language aliases (e.g. `"zh"` -> `"zh-HANS"`).
pub fn canonical(code: &str) -> &str {
    match code {
        "zh" | "zh-CN" | "zh-cn" | "zh-Hans" | "zh-hans" | "zh-CHS" | "zh-chs" => ZH_HANS,
        other => other,
    }
}

pub fn same_language(a: &str, b: &str) -> bool {
    let a = canonical(a);
    let b = canonical(b);
    !a.is_empty() && a == b
}

/// Target-language code for a provider, falling back to the BCP-47 tag.
pub fn for_provider(provider: &str, code: &str) -> String {
    let code = canonical(code);
    let mapped = match provider {
        "deepl" => match code {
            "zh-HANS" => "ZH-HANS",
            "en" => "EN-US",
            "ja" => "JA",
            "ko" => "KO",
            "fr" => "FR",
            "de" => "DE",
            "ru" => "RU",
            "es" => "ES",
            "pt" => "PT-BR",
            "it" => "IT",
            "ar" => "AR",
            "el" => "EL",
            _ => return code.to_ascii_uppercase(),
        },
        "baidu" => match code {
            "zh-HANS" => "zh",
            "en" => "en",
            "ja" => "jp",
            "ko" => "kor",
            "fr" => "fra",
            "de" => "de",
            "ru" => "ru",
            "es" => "spa",
            "pt" => "pt",
            "it" => "it",
            "ar" => "ara",
            "th" => "th",
            "he" => "heb",
            "el" => "el",
            _ => return code.to_string(),
        },
        "tencent" => match code {
            "zh-HANS" => "zh",
            "ja" => "ja",
            "ko" => "ko",
            "fr" => "fr",
            "de" => "de",
            "ru" => "ru",
            "es" => "es",
            "pt" => "pt",
            "it" => "it",
            "ar" => "ar",
            "th" => "th",
            _ => return code.to_string(),
        },
        "youdao" | "youdaoweb" => match code {
            "zh-HANS" => "zh-CHS",
            "en" => "en",
            "ja" => "ja",
            "ko" => "ko",
            "fr" => "fr",
            "de" => "de",
            "ru" => "ru",
            "es" => "es",
            "pt" => "pt",
            "it" => "it",
            "ar" => "ar",
            "th" => "th",
            "he" => "he",
            "el" => "el",
            _ => return code.to_string(),
        },
        "azure" => match code {
            "zh-HANS" => "zh-Hans",
            _ => code,
        },
        "google" => match code {
            "zh-HANS" => "zh-CN",
            _ => code,
        },
        "volcengine" => match code {
            "zh-HANS" => "zh",
            _ => code,
        },
        _ => code,
    };
    mapped.to_string()
}

/// Map a provider-detected language tag back to our internal code.
pub fn from_detected(provider: &str, detected: &str) -> String {
    let d = detected.trim();
    if d.is_empty() {
        return String::new();
    }
    let lower = d.to_ascii_lowercase();
    let mapped = match provider {
        "deepl" => match lower.as_str() {
            "en" | "en-us" | "en-gb" => "en",
            "zh" | "zh-hans" | "zh-cn" => "zh-HANS",
            "ja" => "ja",
            "ko" => "ko",
            "fr" => "fr",
            "de" => "de",
            "ru" => "ru",
            "es" => "es",
            "pt" | "pt-br" | "pt-pt" => "pt",
            "it" => "it",
            "ar" => "ar",
            "el" => "el",
            _ => return lower,
        },
        "baidu" => match lower.as_str() {
            "jp" => "ja",
            "kor" => "ko",
            "fra" => "fr",
            "spa" => "es",
            "ara" => "ar",
            "heb" => "he",
            "zh" => "zh-HANS",
            "en" => "en",
            _ => return d.to_string(),
        },
        "google" => match lower.as_str() {
            "zh-cn" | "zh" | "zh-hans" => "zh-HANS",
            _ => return d.to_string(),
        },
        "azure" => match lower.as_str() {
            "zh-hans" | "zh" => "zh-HANS",
            _ => return d.to_string(),
        },
        "tencent" | "volcengine" | "youdao" | "youdaoweb" => match lower.as_str() {
            "zh" | "zh-chs" | "zh-hans" => "zh-HANS",
            _ => return d.to_string(),
        },
        _ => return d.to_string(),
    };
    mapped.to_string()
}

/// Source code suitable for providers that distinguish auto.
pub fn source_for_provider(provider: &str, source: &str) -> String {
    if source.is_empty() || source == "auto" {
        return "auto".into();
    }
    for_provider(provider, source)
}

pub fn default_target(detected: &str) -> &'static str {
    if same_language(detected, ZH_HANS) {
        "en"
    } else {
        ZH_HANS
    }
}

pub fn resolve_target(detected: &str, requested: &str, configured: &str) -> String {
    if !requested.is_empty() && requested != "auto" {
        return canonical(requested).to_string();
    }
    if configured.is_empty() || configured == "auto" || same_language(configured, detected) {
        return default_target(detected).to_string();
    }
    canonical(configured).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_respects_system_locale_and_previous_target() {
        let pair = LanguagePair::from_locale("ja-JP", "fr");
        assert_eq!(pair.target("ja"), "fr");
        assert_eq!(pair.target("en"), "ja");
        assert_eq!(LanguagePair::from_locale("en-GB", "auto").foreign, ZH_HANS);
        assert_eq!(LanguagePair::from_locale("zh-CN", "zh-HANS").foreign, "en");
        assert!(
            LanguagePair {
                native: "en".into(),
                foreign: "en".into()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn target_falls_back_to_opposite_of_detected() {
        assert_eq!(resolve_target("zh", "", "auto"), "en");
        assert_eq!(resolve_target("zh", "", "zh-HANS"), "en");
        assert_eq!(resolve_target("en", "", "auto"), "zh-HANS");
        assert_eq!(resolve_target("en", "", "ja"), "ja");
    }

    #[test]
    fn detected_codes_have_display_names() {
        assert_eq!(name("zh"), "中文（简体）");
        assert_eq!(name("ar"), "阿拉伯语");
        assert_eq!(english_name("th"), "Thai");
    }

    #[test]
    fn maps_provider_codes_and_detected_aliases() {
        assert_eq!(for_provider("google", "zh-HANS"), "zh-CN");
        assert_eq!(for_provider("baidu", "ar"), "ara");
        assert_eq!(for_provider("deepl", "ar"), "AR");
        assert_eq!(from_detected("youdaoweb", "zh-CHS"), "zh-HANS");
        assert_eq!(from_detected("azure", "zh-Hans"), "zh-HANS");
        assert_eq!(canonical("zh"), "zh-HANS");
    }
}
