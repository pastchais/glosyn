//! Source text preprocessors prior to translation:
//! - `strip_markdown`: removes Markdown syntax markers while keeping prose text.
//! - `strip_code_comments`: strips `//`, `/* */`, and leading `#` comment delimiters
//!   without breaking URL schemes such as `https://`.
//! - `auto_split`: splits `camelCase`, `PascalCase`, `snake_case`, `kebab-case`,
//!   and mixed alphanumeric identifiers into natural words.
//! - `flatten_newlines`: merges intra-paragraph hard line wraps (common in PDFs
//!   and narrow columns) while preserving blank-line paragraph boundaries.

use std::sync::LazyLock;

use regex::Regex;

use crate::config::IdentifierSettings;

static PARA_BREAK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n[ \t]*\n+").unwrap());
static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)```[^\n]*\n.*?```").unwrap());
static INLINE_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`]*)`").unwrap());
static IMAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!\[([^\]]*)\]\([^)]*\)").unwrap());
static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\([^)]*\)").unwrap());
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s{0,3}#{1,6}\s*").unwrap());
static QUOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s{0,3}>\s?").unwrap());
static LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s{0,3}([-*+]|\d+[.)])\s+").unwrap());
static EMPHASIS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\*\*|__)(.*?)(\*\*|__)").unwrap());
static ITALIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\*|_)([^*_\n]+)(\*|_)").unwrap());
static BLOCK_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/").unwrap());
static LINE_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)(^|[^:])//[^\n]*").unwrap());
static HASH_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*#[^\n]*$").unwrap());
static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?P<url>(?:\b[A-Za-z][A-Za-z0-9+.-]*://|[?&#])[^\s<>"']+)|\b[A-Za-z][A-Za-z0-9_-]*[A-Za-z0-9]\b"#).unwrap()
});

#[cfg(test)]
pub fn prepare(text: &str, cfg: &IdentifierSettings) -> String {
    prepare_with_protected(text, cfg, &[])
}

pub fn prepare_with_protected(
    text: &str,
    cfg: &IdentifierSettings,
    protected_terms: &[String],
) -> String {
    let mut out = text
        .replace("\r\n", "\n")
        .replace(['\r', '\u{0085}', '\u{2028}', '\u{2029}'], "\n");

    if cfg.strip_markdown {
        out = strip_markdown(&out);
    }
    if cfg.strip_code_comments {
        out = strip_comments(&out);
    }
    if cfg.auto_split {
        out = split_identifiers(&out, protected_terms);
    }
    if cfg.flatten_newlines {
        out = merge_hard_line_breaks(&out);
    }
    out.trim().to_string()
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xFF00..=0xFFEF
    )
}

fn merge_hard_line_breaks(text: &str) -> String {
    let paragraphs: Vec<String> = PARA_BREAK
        .split(text)
        .map(|para| {
            let mut merged = String::with_capacity(para.len());
            for line in para.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(prev) = merged.chars().last()
                    && let Some(next) = trimmed.chars().next()
                {
                    if prev == '-' && prev.is_ascii() && next.is_ascii_lowercase() {
                        // Rejoin hyphenated PDF line-wrap (`trans-\nlation` -> `translation`).
                        merged.pop();
                    } else if !(is_cjk(prev) && is_cjk(next)) {
                        merged.push(' ');
                    }
                }
                merged.push_str(trimmed);
            }
            merged
        })
        .filter(|p| !p.is_empty())
        .collect();
    paragraphs.join("\n\n")
}

/// Heuristic for `lowerCamelCase` inside prose sentences (`getUserId`, `maxHeight`),
/// excluding brand/OS names like `iPhone`, `eBay`, `macOS`, `iOS`, `tvOS`.
fn is_unmistakable_camel_in_prose(token: &str) -> bool {
    let chars: Vec<char> = token.chars().collect();
    let Some(&first) = chars.first() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let Some(first_upper) = chars.iter().position(|c| c.is_ascii_uppercase()) else {
        return false;
    };
    // Skip `iPhone` / `eBay` (only 1 lowercase char before uppercase).
    if first_upper < 2 {
        return false;
    }
    // Skip `macOS` / `watchOS` (trailing 2-letter all-caps OS suffix).
    let tail: String = chars[first_upper..].iter().collect();
    !(matches!(tail.as_str(), "OS" | "UI" | "DB") || tail == "ID" && first_upper <= 3)
}

fn is_standard_tech_hyphen_code(token: &str) -> bool {
    let Some((head, tail)) = token.split_once('-') else {
        return false;
    };
    head.len() >= 2
        && head.chars().all(|c| c.is_ascii_uppercase())
        && !tail.is_empty()
        && tail.chars().all(|c| c.is_ascii_alphanumeric())
        && tail.chars().any(|c| c.is_ascii_digit())
}

fn split_identifiers(text: &str, protected_terms: &[String]) -> String {
    let trimmed = text.trim();
    // Standalone code token or list where every token is a code identifier (no natural prose words).
    let all_code_tokens = !trimmed.is_empty()
        && !trimmed.contains('\n')
        && !trimmed.ends_with(['.', '?', '!', '。', '？', '！'])
        && trimmed.split_whitespace().all(|w| {
            let clean =
                w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            !clean.is_empty()
                && (clean.contains('_')
                    || clean.contains('-')
                    || clean.chars().skip(1).any(|c| c.is_ascii_uppercase()))
        });

    IDENTIFIER
        .replace_all(text, |caps: &regex::Captures| {
            let m = caps.get(0).unwrap();
            if caps.name("url").is_some() {
                return m.as_str().to_owned();
            }
            let prefix = &text[..m.start()];
            let suffix = &text[m.end()..];
            // Do not split hostnames, path segments, emails, or version prefixes (`v0.2.0`).
            if prefix.ends_with("://")
                || prefix.ends_with('/')
                || prefix.ends_with('\\')
                || prefix.ends_with('.')
                || prefix.ends_with('@')
                || suffix.starts_with('@')
                || (suffix.starts_with('.')
                    && suffix[1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit()))
            {
                return m.as_str().to_string();
            }
            let token = m.as_str();
            // Never split user-defined Glossary terms (e.g. `WebGPU`, `TypeScript`) or `UTF-8`/`SHA-256`.
            if is_standard_tech_hyphen_code(token)
                || protected_terms
                    .iter()
                    .any(|term| term.eq_ignore_ascii_case(token))
            {
                return token.to_string();
            }

            let should_split = if all_code_tokens {
                let has_digit_and_alpha = token.chars().any(|c| c.is_ascii_digit())
                    && token.chars().any(|c| c.is_ascii_alphabetic());
                token.contains('_')
                    || token.contains('-')
                    || token.chars().skip(1).any(|c| c.is_ascii_uppercase())
                    || has_digit_and_alpha
            } else {
                // Inside natural prose sentences, only split unmistakable `snake_case`
                // or `lowerCamelCase`, leaving `OpenAI`, `UTF-8`, `TypeScript`, `macOS` intact.
                token.contains('_') || is_unmistakable_camel_in_prose(token)
            };
            if !should_split {
                return token.to_string();
            }
            let words = crate::naming::split_words(token);
            if words.len() > 1 {
                words.join(" ")
            } else {
                token.to_string()
            }
        })
        .to_string()
}

fn strip_markdown(text: &str) -> String {
    let mut out = FENCE.replace_all(text, " ").to_string();
    out = INLINE_CODE.replace_all(&out, "$1").to_string();
    out = IMAGE.replace_all(&out, "$1").to_string();
    out = LINK.replace_all(&out, "$1").to_string();
    out = HEADING.replace_all(&out, "").to_string();
    out = QUOTE.replace_all(&out, "").to_string();
    out = LIST.replace_all(&out, "").to_string();
    out = EMPHASIS.replace_all(&out, "$2").to_string();
    ITALIC.replace_all(&out, "$2").to_string()
}

fn strip_comments(text: &str) -> String {
    let mut out = BLOCK_COMMENT.replace_all(text, " ").to_string();
    out = LINE_COMMENT.replace_all(&out, "$1").to_string();
    HASH_COMMENT.replace_all(&out, "").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_markdown_but_keeps_text() {
        let cfg = IdentifierSettings {
            strip_markdown: true,
            ..Default::default()
        };
        let out = prepare("## 标题\n\n**粗体**和[链接](https://example.com)", &cfg);
        assert!(out.contains("标题"));
        assert!(out.contains("粗体"));
        assert!(out.contains("链接"));
        assert!(!out.contains("##"));
    }

    #[test]
    fn flatten_merges_hard_wraps_and_preserves_paragraphs() {
        let cfg = IdentifierSettings {
            flatten_newlines: true,
            auto_split: false,
            ..Default::default()
        };
        assert_eq!(prepare("a\nb\n\n\nc\nd", &cfg), "a b\n\nc d");
        assert_eq!(
            prepare("第一行\n第二行\n\n下一段", &cfg),
            "第一行第二行\n\n下一段"
        );
    }

    #[test]
    fn splits_camel_snake_and_kebab_identifiers_when_enabled() {
        let url = "https://example.com/aPath?userId=42&sortOrder=asc#mySection";
        assert_eq!(prepare(url, &IdentifierSettings::default()), url);
        let cfg = IdentifierSettings {
            auto_split: true,
            ..Default::default()
        };
        assert_eq!(
            prepare("getUserName user_id max-bubble-height", &cfg),
            "get User Name user id max bubble height"
        );
    }

    #[test]
    fn preserves_glossary_terms_and_prose_proper_nouns() {
        let cfg = IdentifierSettings {
            auto_split: true,
            ..Default::default()
        };
        let protected = vec!["WebGPU".to_string()];
        assert_eq!(prepare_with_protected("WebGPU", &cfg, &protected), "WebGPU");
        assert_eq!(prepare("UTF-8", &cfg), "UTF-8");
        assert_eq!(
            prepare(
                "OpenAI released TypeScript for macOS v0.2.0 using getUserConfig and user_id.",
                &cfg,
            ),
            "OpenAI released TypeScript for macOS v0.2.0 using get User Config and user id."
        );
    }
}
