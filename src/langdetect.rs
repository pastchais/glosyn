fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF |
        0x20000..=0x2A6DF | 0x2A700..=0x2B73F | 0x2B740..=0x2B81F |
        0x2B820..=0x2CEAF | 0x2CEB0..=0x2EBEF | 0x30000..=0x3134F)
}

fn is_kana(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x3096 | 0x309D..=0x309F | 0x30A1..=0x30FA | 0x30FD..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF)
}

fn is_cyrillic(c: char) -> bool {
    matches!(c as u32, 0x0400..=0x04FF | 0x0500..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F)
}

fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

fn is_thai(c: char) -> bool {
    matches!(c as u32, 0x0E00..=0x0E7F)
}

fn is_hebrew(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x05FF | 0xFB1D..=0xFB4F)
}

fn is_greek(c: char) -> bool {
    matches!(c as u32, 0x0370..=0x03FF | 0x1F00..=0x1FFF)
}

fn is_latin(c: char) -> bool {
    matches!(c as u32,
        0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x00FF |
        0x0100..=0x017F | 0x0180..=0x024F | 0x1E00..=0x1EFF |
        0x2C60..=0x2C7F | 0xA720..=0xA7FF)
}

fn reliable_language(text: &str) -> Option<&'static str> {
    use whatlang::Lang;
    let info = whatlang::detect(text).filter(|info| info.is_reliable())?;
    Some(match info.lang() {
        Lang::Eng => "en",
        Lang::Fra => "fr",
        Lang::Deu => "de",
        Lang::Spa => "es",
        Lang::Por => "pt",
        Lang::Ita => "it",
        Lang::Rus => "ru",
        Lang::Ara => "ar",
        _ => return None,
    })
}

/// Whether `text` contains alphabetic characters from two or more distinct
/// script groups (e.g. Latin + Han in `"i need 爱你"`). Han + Kana are grouped
/// together so normal Japanese prose is not treated as mixed-language text.
pub fn is_mixed_language(text: &str) -> bool {
    let mut cjk = false;
    let mut ko = false;
    let mut ru = false;
    let mut ar = false;
    let mut th = false;
    let mut he = false;
    let mut el = false;
    let mut latin = false;
    for c in text.chars().filter(|c| c.is_alphabetic()) {
        if is_kana(c) || is_han(c) {
            cjk = true;
        } else if is_hangul(c) {
            ko = true;
        } else if is_cyrillic(c) {
            ru = true;
        } else if is_arabic(c) {
            ar = true;
        } else if is_thai(c) {
            th = true;
        } else if is_hebrew(c) {
            he = true;
        } else if is_greek(c) {
            el = true;
        } else if is_latin(c) {
            latin = true;
        }
    }
    [cjk, ko, ru, ar, th, he, el, latin]
        .into_iter()
        .filter(|&present| present)
        .count()
        >= 2
}

/// Lightweight script-based language detection, good enough to choose a
/// sensible default translation direction.
pub fn detect(text: &str) -> String {
    let mut zh = 0usize;
    let mut kana = 0usize;
    let mut ko = 0usize;
    let mut ru = 0usize;
    let mut ar = 0usize;
    let mut th = 0usize;
    let mut he = 0usize;
    let mut el = 0usize;
    let mut latin = 0usize;

    for c in text.chars().filter(|c| c.is_alphabetic()) {
        if is_kana(c) {
            kana += 1;
        } else if is_han(c) {
            zh += 1;
        } else if is_hangul(c) {
            ko += 1;
        } else if is_cyrillic(c) {
            ru += 1;
        } else if is_arabic(c) {
            ar += 1;
        } else if is_thai(c) {
            th += 1;
        } else if is_hebrew(c) {
            he += 1;
        } else if is_greek(c) {
            el += 1;
        } else if is_latin(c) {
            latin += 1;
        }
    }

    // Han characters are shared by Chinese and Japanese. Kana contributes to
    // the Japanese score alongside Han, without outweighing an entire Latin passage.
    let han_language = if kana == 0 {
        "zh"
    } else if kana * 6 >= zh + kana {
        "ja"
    } else {
        "unknown"
    };
    let counts = [
        (han_language, zh + kana),
        ("ko", ko),
        ("ru", ru),
        ("ar", ar),
        ("th", th),
        ("he", he),
        ("el", el),
        ("latin", latin),
    ];
    let total: usize = counts.iter().map(|(_, n)| n).sum();
    let (script, count) = counts.into_iter().max_by_key(|(_, n)| *n).unwrap();
    if total == 0 || count * 4 < total * 3 {
        return "unknown".into();
    }
    if script == "latin" && count == total {
        // A trigram classifier has little evidence for short greetings and UI commands.
        let common_english = text
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| !w.is_empty())
            .all(|w| {
                matches!(
                    w.to_ascii_lowercase().as_str(),
                    "hello"
                        | "world"
                        | "goodbye"
                        | "good"
                        | "morning"
                        | "thanks"
                        | "thank"
                        | "you"
                        | "welcome"
                        | "please"
                        | "file"
                        | "folder"
                        | "settings"
                        | "error"
                        | "warning"
                        | "save"
                        | "cancel"
                )
            });
        if common_english {
            return "en".into();
        }
        if let Some(language) = reliable_language(text) {
            return language.into();
        }
    }
    script.into()
}

/// Automatic writing needs stronger evidence than a suggested reading direction.
pub fn clear_direction(text: &str, detected: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic());
    if letters.clone().count() < 8
        || text.contains(['{', '}', '_', '=', '`', '/', '\\', '<', '>', '@'])
    {
        return false;
    }
    match detected {
        "ja" => {
            letters.clone().all(|c| is_han(c) || is_kana(c))
                && letters.clone().filter(|c| is_kana(*c)).count() >= 2
        }
        "ko" => letters.clone().all(is_hangul),
        "th" => letters.clone().all(is_thai),
        "he" => letters.clone().all(is_hebrew),
        "el" => letters.clone().all(is_greek),
        "ru" | "ar" | "en" | "de" | "fr" | "es" | "pt" | "it" => {
            let script = match detected {
                "ru" => is_cyrillic,
                "ar" => is_arabic,
                _ => is_latin,
            };
            text.split_whitespace().count() >= 3
                && letters.clone().all(script)
                && reliable_language(text) == Some(detected)
        }
        // Han-only passages cannot reliably distinguish Japanese from Chinese.
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_replacement_requires_unambiguous_prose() {
        for text in [
            "hello",
            "This is a complete sentence written in English.",
            "中文汉字存在语言歧义",
            "This is a long sentence with 中文",
            "let code = example();",
            "bonjour",
            "foobar_baz",
            "123",
        ] {
            assert!(!clear_direction(text, &detect(text)), "{text}");
        }
        for text in [
            "The quick brown fox jumps over the lazy dog and then runs through the forest to find another place to sleep.",
            "これは日本語で書いた文章です。",
            "La langue française est parlée dans de nombreuses régions du monde.",
        ] {
            assert!(
                clear_direction(text, &detect(text)),
                "{text}: {:?}",
                whatlang::detect(text)
            );
        }
    }

    #[test]
    fn automatic_direction_handles_mixed_text_and_latin_languages() {
        let target =
            |text, configured| crate::languages::resolve_target(&detect(text), "", configured);
        assert_eq!(
            target("The error code is 未找到文件。", "zh-HANS"),
            "zh-HANS"
        );
        assert_eq!(target("This is an English sentence.", "en"), "zh-HANS");
        assert_eq!(target("Bonjour tout le monde", "en"), "en");
        assert_eq!(detect("中文・中文"), "zh");
        assert_eq!(detect("日本語です"), "ja");
        assert_eq!(
            target("这是一段中文文字里面引用了一个あ字符", "zh-HANS"),
            "zh-HANS"
        );
    }

    #[test]
    fn detects_scripts() {
        assert_eq!(
            detect(
                "Die deutsche Sprache wird in vielen europäischen Ländern gesprochen und verstanden."
            ),
            "de"
        );
        assert_eq!(
            detect("La langue française est parlée dans de nombreuses régions du monde."),
            "fr"
        );
        assert_eq!(detect("你好世界"), "zh");
        assert_eq!(detect("こんにちは"), "ja");
        assert_eq!(detect("hello"), "en");
        assert_eq!(detect("안녕하세요"), "ko");
        assert!(is_mixed_language("i need 爱你"));
        assert!(is_mixed_language("fix 这个 bug"));
        assert!(!is_mixed_language("日本語です"));
        assert!(!is_mixed_language("我需要爱你"));
        assert!(!is_mixed_language("hello world"));
    }
}
