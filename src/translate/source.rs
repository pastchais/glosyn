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
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[ \t]{0,3}#{1,6}[ \t]+").unwrap());
static TRAILING_HEADING_HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ \t]+#+[ \t]*$").unwrap());
static QUOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[ \t]{0,3}(?:>[ \t]?)+").unwrap());
static LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t]*(?:[-*+]|\d+[.)])[ \t]+(?:\[[ xX]\][ \t]+)?").unwrap());
static HORIZONTAL_RULE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[ \t]{0,3}(?:(?:-[ \t]*){3,}|(?:\*[ \t]*){3,}|(?:_[ \t]*){3,})$").unwrap()
});
static STRIKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"~~([^\s~](?:[^~\n]*?[^\s~])?)~~").unwrap());
static BOLD_ITALIC_STAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*\*([^\s*](?:[^*\n]*?[^\s*])?)\*\*\*").unwrap());
static BOLD_STAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*([^\s*](?:[^*\n]*?[^\s*])?)\*\*").unwrap());
static ITALIC_STAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*([^\s*](?:[^*\n]*?[^\s*])?)\*").unwrap());
static BARE_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\b(?:https?|ftp|mailto):[^\s<>"')]+"#).unwrap());
static BLOCK_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/").unwrap());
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

    if cfg.strip_code_comments {
        out = strip_comments(&out);
    }
    if cfg.strip_markdown {
        out = strip_markdown(&out);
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

fn fence_opener(line: &str) -> Option<(char, usize)> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let ch = rest.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = rest.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    let info = &rest[len..];
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, len))
}

fn is_fence_closer(line: &str, ch: char, min_len: usize) -> bool {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let len = rest.chars().take_while(|&c| c == ch).count();
    len >= min_len && rest[len..].trim_matches([' ', '\t']).is_empty()
}

fn extract_inline_code(line: &str, placeholders: &mut Vec<String>) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'`' {
            out.push_str("\\`");
            i += 2;
            continue;
        }
        if bytes[i] != b'`' {
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let run_start = i;
        while i < bytes.len() && bytes[i] == b'`' {
            i += 1;
        }
        let ticks = i - run_start;
        let mut scan = i;
        let mut found = None;
        while scan < bytes.len() {
            if bytes[scan] == b'`' {
                let close_start = scan;
                while scan < bytes.len() && bytes[scan] == b'`' {
                    scan += 1;
                }
                if scan - close_start == ticks {
                    found = Some((close_start, scan));
                    break;
                }
            } else {
                scan += 1;
            }
        }
        if let Some((close_start, close_end)) = found {
            let mut inner = &line[i..close_start];
            if inner.len() >= 2
                && inner.starts_with(' ')
                && inner.ends_with(' ')
                && inner.bytes().any(|b| b != b' ')
            {
                inner = &inner[1..inner.len() - 1];
            }
            let idx = placeholders.len();
            placeholders.push(inner.to_string());
            out.push('\u{E000}');
            out.push_str(&idx.to_string());
            out.push('\u{E001}');
            i = close_end;
        } else {
            out.push_str(&line[run_start..i]);
        }
    }
    out
}

fn strip_links_and_images(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = s[i + 1..].chars().next().unwrap();
            out.push('\\');
            out.push(next);
            i += 1 + next.len_utf8();
            continue;
        }
        let is_image = bytes[i] == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'[';
        if is_image || bytes[i] == b'[' {
            let label_start = if is_image { i + 2 } else { i + 1 };
            let mut j = label_start;
            let mut bracket_depth = 1usize;
            while j < bytes.len() && bracket_depth > 0 {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                match bytes[j] {
                    b'[' => bracket_depth += 1,
                    b']' => bracket_depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if bracket_depth == 0 && j < bytes.len() && bytes[j] == b'(' {
                let label_end = j - 1;
                let mut k = j + 1;
                let mut paren_depth = 1usize;
                while k < bytes.len() && paren_depth > 0 {
                    if bytes[k] == b'\\' && k + 1 < bytes.len() {
                        k += 2;
                        continue;
                    }
                    match bytes[k] {
                        b'(' => paren_depth += 1,
                        b')' => paren_depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                if paren_depth == 0 {
                    let label = strip_links_and_images(&s[label_start..label_end]);
                    out.push_str(&label);
                    i = k;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn strip_underscore_emphasis(s: &str, count: usize) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = s[i + 1..].chars().next().unwrap();
            out.push('\\');
            out.push(next);
            i += 1 + next.len_utf8();
            continue;
        }
        let prev = s[..i].chars().next_back();
        if bytes[i] == b'_' && prev.is_none_or(|c| !is_ascii_word_char(c)) {
            let mut run_end = i;
            while run_end < bytes.len() && bytes[run_end] == b'_' {
                run_end += 1;
            }
            if run_end - i == count {
                let content_start = run_end;
                let mut scan = content_start;
                let mut matched = None;
                while scan < bytes.len() {
                    if bytes[scan] == b'\\' && scan + 1 < bytes.len() {
                        scan += 2;
                        continue;
                    }
                    if bytes[scan] == b'_' {
                        let close_start = scan;
                        while scan < bytes.len() && bytes[scan] == b'_' {
                            scan += 1;
                        }
                        let after = s[scan..].chars().next();
                        if scan - close_start == count
                            && after.is_none_or(|c| !is_ascii_word_char(c))
                        {
                            let inner = &s[content_start..close_start];
                            if !inner.is_empty()
                                && inner.chars().next().is_some_and(|c| !c.is_whitespace())
                                && inner
                                    .chars()
                                    .next_back()
                                    .is_some_and(|c| !c.is_whitespace())
                            {
                                matched = Some((inner, scan));
                                break;
                            }
                        }
                    } else {
                        scan += 1;
                    }
                }
                if let Some((inner, next_i)) = matched {
                    out.push_str(inner);
                    i = next_i;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unescape_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && matches!(
                next,
                '\\' | '`'
                    | '*'
                    | '_'
                    | '{'
                    | '}'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | '#'
                    | '+'
                    | '-'
                    | '.'
                    | '!'
                    | '~'
                    | '>'
                    | '|'
            )
        {
            out.push(chars.next().unwrap());
            continue;
        }
        out.push(c);
    }
    out
}

fn strip_inline_markdown(line: &str) -> String {
    let mut placeholders = Vec::new();
    let mut out = extract_inline_code(line, &mut placeholders);
    out = strip_links_and_images(&out);
    out = BARE_URL
        .replace_all(&out, |caps: &regex::Captures| {
            let idx = placeholders.len();
            placeholders.push(caps[0].to_string());
            format!("\u{E000}{idx}\u{E001}")
        })
        .into_owned();
    out = STRIKE.replace_all(&out, "$1").into_owned();
    out = BOLD_ITALIC_STAR.replace_all(&out, "$1").into_owned();
    out = BOLD_STAR.replace_all(&out, "$1").into_owned();
    out = ITALIC_STAR.replace_all(&out, "$1").into_owned();
    out = strip_underscore_emphasis(&out, 3);
    out = strip_underscore_emphasis(&out, 2);
    out = strip_underscore_emphasis(&out, 1);
    out = unescape_markdown(&out);
    for (idx, value) in placeholders.into_iter().enumerate() {
        let token = format!("\u{E000}{idx}\u{E001}");
        out = out.replace(&token, &value);
    }
    out
}

/// Remove Markdown syntax markers while preserving prose, code identifiers, and URLs.
pub(crate) fn strip_markdown(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    let mut in_fence: Option<(char, usize)> = None;

    for raw_line in normalized.split('\n') {
        if let Some((ch, min_len)) = in_fence {
            if is_fence_closer(raw_line, ch, min_len) {
                in_fence = None;
            } else {
                lines.push(raw_line.to_string());
            }
            continue;
        }
        if let Some(opener) = fence_opener(raw_line) {
            in_fence = Some(opener);
            continue;
        }
        if HORIZONTAL_RULE.is_match(raw_line) {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        let mut line = QUOTE.replace(raw_line, "").into_owned();
        if HEADING.is_match(&line) {
            line = HEADING.replace(&line, "").into_owned();
            line = TRAILING_HEADING_HASH.replace(&line, "").into_owned();
        }
        line = LIST.replace(&line, "").into_owned();
        let cleaned = strip_inline_markdown(&line);
        let cleaned = cleaned.trim_end().to_string();
        if cleaned.is_empty() && lines.last().is_some_and(|l| l.is_empty()) {
            continue;
        }
        lines.push(cleaned);
    }

    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn strip_block_comment_delimiters(comment: &str) -> String {
    let inner = comment
        .strip_prefix("/*")
        .unwrap_or(comment)
        .trim_start_matches(['*', '!']);
    let inner = inner
        .strip_suffix("*/")
        .unwrap_or(inner)
        .trim_end_matches('*');
    if !inner.contains('\n') {
        return inner.trim().to_string();
    }
    let mut lines: Vec<String> = inner
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix('*') {
                let rest = rest.trim_start_matches('*');
                rest.strip_prefix(' ')
                    .or_else(|| rest.strip_prefix('\t'))
                    .unwrap_or(rest)
                    .trim_end()
                    .to_string()
            } else {
                trimmed.trim_end().to_string()
            }
        })
        .collect();
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn strip_line_comment_delimiters(line: &str) -> String {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") {
        let rest = trimmed.trim_start_matches('/');
        let rest = rest.strip_prefix('!').unwrap_or(rest);
        return rest
            .strip_prefix(' ')
            .or_else(|| rest.strip_prefix('\t'))
            .unwrap_or(rest)
            .to_string();
    }
    if trimmed.starts_with('#') {
        let rest = trimmed.trim_start_matches('#');
        if rest.is_empty() {
            return String::new();
        }
        if let Some(stripped) = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t')) {
            return stripped.to_string();
        }
    }
    // Strip an inline `//` delimiter preceded by whitespace or `;`, never touching `https://`.
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'/' && bytes[i + 1] == b'/' {
            let preceded_by_colon = i > 0 && bytes[i - 1] == b':';
            let preceded_by_boundary = i > 0 && matches!(bytes[i - 1], b' ' | b'\t' | b';');
            if !preceded_by_colon && preceded_by_boundary {
                let mut end = i + 2;
                while end < bytes.len() && bytes[end] == b'/' {
                    end += 1;
                }
                if end < bytes.len() && bytes[end] == b'!' {
                    end += 1;
                }
                while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
                    end += 1;
                }
                let left = line[..i].trim_end();
                let right = &line[end..];
                return if right.is_empty() {
                    left.to_string()
                } else if left.is_empty() {
                    right.to_string()
                } else {
                    format!("{left} {right}")
                };
            }
        }
        i += 1;
    }
    line.to_string()
}

fn strip_comments(text: &str) -> String {
    let without_blocks = BLOCK_COMMENT.replace_all(text, |caps: &regex::Captures| {
        strip_block_comment_delimiters(&caps[0])
    });
    without_blocks
        .split('\n')
        .map(strip_line_comment_delimiters)
        .collect::<Vec<_>>()
        .join("\n")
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
        assert_eq!(out, "标题\n\n粗体和链接");

        let breakdown = "类型脚本\n\n- **类型 (Type)**: 指变量或数据可以存储的值种类。\n- **脚本 (Script)**: 指按顺序执行的指令。";
        let cleaned = strip_markdown(breakdown);
        assert_eq!(
            cleaned,
            "类型脚本\n\n类型 (Type): 指变量或数据可以存储的值种类。\n脚本 (Script): 指按顺序执行的指令。"
        );
    }

    #[test]
    fn strip_markdown_preserves_snake_case_urls_math_and_fenced_content() {
        let cfg = IdentifierSettings {
            strip_markdown: true,
            auto_split: true,
            ..Default::default()
        };
        assert_eq!(prepare("get_user_name", &cfg), "get user name");
        assert_eq!(
            prepare(
                "See https://example.com/a_b_c and `foo_bar` with 2 * 3 + x_y_z.",
                &IdentifierSettings {
                    strip_markdown: true,
                    auto_split: false,
                    ..Default::default()
                },
            ),
            "See https://example.com/a_b_c and foo_bar with 2 * 3 + x_y_z."
        );
        assert_eq!(
            strip_markdown(
                "> > 引用\n- [x] 已完成 ~~旧方案~~ 与 ***重点***\n---\n```rust\nlet a_b = 1 * 2;\n```"
            ),
            "引用\n已完成 旧方案 与 重点\n\nlet a_b = 1 * 2;"
        );
        assert_eq!(
            strip_markdown("参考 [Rust](https://en.wikipedia.org/wiki/Rust_(lang)) 文档"),
            "参考 Rust 文档"
        );
    }

    #[test]
    fn strip_comments_removes_delimiters_without_deleting_comment_text_or_urls() {
        let cfg = IdentifierSettings {
            strip_code_comments: true,
            auto_split: false,
            ..Default::default()
        };
        assert_eq!(
            prepare("/// Translate the selected text", &cfg),
            "Translate the selected text"
        );
        assert_eq!(
            prepare(
                "/**\n * Compute popup height\n * without extra reflow.\n */",
                &IdentifierSettings {
                    strip_code_comments: true,
                    flatten_newlines: true,
                    auto_split: false,
                    ..Default::default()
                },
            ),
            "Compute popup height without extra reflow."
        );
        assert_eq!(
            prepare("# Retry on transient error\n#include <stdio.h>", &cfg),
            "Retry on transient error\n#include <stdio.h>"
        );
        assert_eq!(
            prepare("https://example.com/a//b // trailing note", &cfg),
            "https://example.com/a//b trailing note"
        );
    }

    #[test]
    fn strip_comments_and_markdown_compose_for_doc_comments() {
        let cfg = IdentifierSettings {
            strip_code_comments: true,
            strip_markdown: true,
            auto_split: false,
            ..Default::default()
        };
        assert_eq!(
            prepare("/// ## Overview\n/// - **Fast** lookup", &cfg),
            "Overview\nFast lookup"
        );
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
