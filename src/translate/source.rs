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
    LazyLock::new(|| Regex::new(r#"\b(?:https?|ftp|mailto):[^\x00\s<>"')]+"#).unwrap());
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

// Literal payloads are attached to offsets, never identified by their text.
// The one-byte shadow is only for syntax matching; user NUL/PUA characters are ordinary text.
#[derive(Default)]
struct InlineText {
    text: String,
    literals: Vec<(usize, String)>,
}

impl InlineText {
    fn rewrite(&mut self, changes: Vec<(std::ops::Range<usize>, Option<String>)>) {
        if changes.is_empty() {
            return;
        }
        let old = std::mem::take(self);
        self.text.reserve(old.text.len());
        let mut literals = old.literals.into_iter().peekable();
        let mut cursor = 0;
        for (range, replacement) in changes
            .into_iter()
            .chain(std::iter::once((old.text.len()..old.text.len(), None)))
        {
            let offset = self.text.len();
            while literals.peek().is_some_and(|(pos, _)| *pos < range.start) {
                let (pos, value) = literals.next().unwrap();
                self.literals.push((offset + pos - cursor, value));
            }
            self.text.push_str(&old.text[cursor..range.start]);
            while literals.peek().is_some_and(|(pos, _)| *pos < range.end) {
                literals.next();
            }
            if let Some(value) = replacement {
                self.literals.push((self.text.len(), value));
                self.text.push('\0');
            }
            cursor = range.end;
        }
    }

    fn remove(&mut self, ranges: Vec<std::ops::Range<usize>>) {
        self.rewrite(ranges.into_iter().map(|range| (range, None)).collect());
    }

    fn finish(self) -> String {
        let mut out = String::with_capacity(self.text.len());
        let mut cursor = 0;
        for (offset, literal) in self.literals {
            out.push_str(&self.text[cursor..offset]);
            out.push_str(&literal);
            cursor = offset + 1;
        }
        out.push_str(&self.text[cursor..]);
        out
    }
}

#[cfg(test)]
thread_local! {
    static INLINE_SCAN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn inline_scan_step() {
    #[cfg(test)]
    INLINE_SCAN_STEPS.with(|steps| steps.set(steps.get() + 1));
}

fn extract_inline_code(line: &str) -> InlineText {
    let bytes = line.as_bytes();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        inline_scan_step();
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] == b'`' {
            inline_scan_step();
            i += 1;
        }
        runs.push(start..i);
    }
    let mut following = std::collections::HashMap::new();
    let mut next = vec![None; runs.len()];
    let mut escaped_next = vec![None; runs.len()];
    for (index, run) in runs.iter().enumerate().rev() {
        inline_scan_step();
        escaped_next[index] = following.get(&(run.len() - 1)).copied();
        next[index] = following.insert(run.len(), index);
    }
    let mut changes = Vec::new();
    let mut index = 0;
    while index < runs.len() {
        inline_scan_step();
        let run = &runs[index];
        let escaped = run.start > 0 && bytes[run.start - 1] == b'\\';
        let close = if escaped {
            escaped_next[index]
        } else {
            next[index]
        };
        if let Some(close) = close {
            let mut inner = &line[run.end..runs[close].start];
            if inner.len() >= 2
                && inner.starts_with(' ')
                && inner.ends_with(' ')
                && inner.bytes().any(|b| b != b' ')
            {
                inner = &inner[1..inner.len() - 1];
            }
            changes.push((
                run.start + usize::from(escaped)..runs[close].end,
                Some(inner.to_owned()),
            ));
            index = close + 1;
        } else {
            index += 1;
        }
    }
    let mut out = InlineText {
        text: line.to_owned(),
        literals: Vec::new(),
    };
    out.rewrite(changes);
    out
}

fn strip_links_and_images(text: &mut InlineText) {
    let bytes = text.text.as_bytes();
    if !bytes.contains(&b'[') {
        return;
    }
    let mut pairs = vec![usize::MAX; bytes.len()];
    let (mut brackets, mut parens) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < bytes.len() {
        inline_scan_step();
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'[' => brackets.push(i),
            b'(' => parens.push(i),
            b']' => {
                if let Some(open) = brackets.pop() {
                    pairs[open] = i;
                }
            }
            b')' => {
                if let Some(open) = parens.pop() {
                    pairs[open] = i;
                }
            }
            _ => (),
        }
        i += 1;
    }
    let mut skip = vec![0; bytes.len()];
    let mut removed = Vec::new();
    i = 0;
    while i < bytes.len() {
        inline_scan_step();
        if skip[i] > i {
            removed.push(i..skip[i]);
            i = skip[i];
            continue;
        }
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        let open = if bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[') {
            i + 1
        } else {
            i
        };
        if bytes[open] == b'[' {
            let close = pairs[open];
            if close != usize::MAX
                && bytes.get(close + 1) == Some(&b'(')
                && pairs[close + 1] != usize::MAX
            {
                removed.push(i..open + 1);
                skip[close] = pairs[close + 1] + 1;
                i = open + 1;
                continue;
            }
        }
        i += 1;
    }
    text.remove(removed);
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn strip_underscore_emphasis(text: &mut InlineText, count: usize) {
    let s = &text.text;
    let bytes = s.as_bytes();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        inline_scan_step();
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] != b'_' {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] == b'_' {
            inline_scan_step();
            i += 1;
        }
        if i - start == count {
            runs.push(start..i);
        }
    }
    let mut next = vec![None; runs.len()];
    let mut closer = None;
    for (index, run) in runs.iter().enumerate().rev() {
        inline_scan_step();
        next[index] = closer;
        if s[..run.start]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
            && s[run.end..]
                .chars()
                .next()
                .is_none_or(|c| !is_ascii_word_char(c))
        {
            closer = Some(index);
        }
    }
    let mut removed = Vec::new();
    let mut index = 0;
    while index < runs.len() {
        inline_scan_step();
        let run = &runs[index];
        if s[..run.start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ascii_word_char(c))
            && s[run.end..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace())
            && let Some(close) = next[index]
        {
            removed.push(run.clone());
            removed.push(runs[close].clone());
            index = close + 1;
        } else {
            index += 1;
        }
    }
    text.remove(removed);
}

fn unescape_markdown(text: &mut InlineText) {
    let mut removed = Vec::new();
    let mut chars = text.text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\\'
            && let Some(&(_, next)) = chars.peek()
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
            removed.push(i..i + 1);
            chars.next();
        }
    }
    text.remove(removed);
}

fn strip_inline_markdown(line: &str) -> String {
    if !line
        .bytes()
        .any(|b| matches!(b, b'`' | b'[' | b'*' | b'_' | b'~' | b'\\'))
    {
        return line.to_owned();
    }
    let mut out = extract_inline_code(line);
    strip_links_and_images(&mut out);
    let urls = BARE_URL
        .find_iter(&out.text)
        .map(|m| (m.range(), Some(m.as_str().to_owned())))
        .collect();
    out.rewrite(urls);
    for pattern in [&*STRIKE, &*BOLD_ITALIC_STAR, &*BOLD_STAR, &*ITALIC_STAR] {
        let mut removed = Vec::new();
        for caps in pattern.captures_iter(&out.text) {
            let whole = caps.get(0).unwrap();
            let inner = caps.get(1).unwrap();
            removed.push(whole.start()..inner.start());
            removed.push(inner.end()..whole.end());
        }
        out.remove(removed);
    }
    for count in [3, 2, 1] {
        strip_underscore_emphasis(&mut out, count);
    }
    unescape_markdown(&mut out);
    out.finish()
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
    fn protected_literals_never_replace_user_unicode() {
        assert_eq!(
            strip_markdown("glyph \u{E000}0\u{E001} and `value`"),
            "glyph \u{E000}0\u{E001} and value"
        );
        assert_eq!(
            strip_markdown("**`a_*[b]`** and [a [nested] label](url_(x))"),
            "a_*[b] and a [nested] label"
        );
    }

    proptest::proptest! {
        #[test]
        fn inline_code_keeps_arbitrary_unicode_and_private_use_markers(
            content in "[^`\\r\\n]{1,180}",
            index in 0usize..1000,
        ) {
            let literal = format!("x{content}x");
            let marker = format!("\u{E000}{index}\u{E001}");
            let input = format!("glyph {marker} **`{literal}`** `second` end");
            proptest::prop_assert_eq!(strip_markdown(&input), format!("glyph {marker} {literal} second end"));
        }
    }

    proptest::proptest! {
        #[test]
        fn malformed_delimiters_have_a_linear_scan_budget(n in 1usize..20_000) {
            for input in ["[".repeat(n), "_ ".repeat(n), "`x` ".repeat(n), "[x](".repeat(n)] {
                INLINE_SCAN_STEPS.with(|steps| steps.set(0));
                let _ = strip_inline_markdown(&input);
                let steps = INLINE_SCAN_STEPS.with(|steps| steps.get());
                proptest::prop_assert!(steps <= 32 * input.len() + 32, "{steps} scans for {} bytes", input.len());
            }
            proptest::prop_assert_eq!(strip_inline_markdown(&"[".repeat(n)), "[".repeat(n));
            let nested = format!("{}x{}", "[".repeat(n), "](u)".repeat(n));
            INLINE_SCAN_STEPS.with(|steps| steps.set(0));
            proptest::prop_assert_eq!(strip_inline_markdown(&nested), "x");
            proptest::prop_assert!(INLINE_SCAN_STEPS.with(|steps| steps.get()) <= 32 * nested.len() + 32);
        }

        #[test]
        fn unicode_labels_and_nested_links_preserve_literal_text(label in "[\\p{L}\\p{N}\\p{M}\\p{So}\\p{Co}]{1,100}") {
            let input = format!("[outer [{label}](url_(inner))](url_(outer)) end");
            proptest::prop_assert_eq!(strip_markdown(&input), format!("outer {label} end"));
        }

        #[test]
        fn preprocessing_all_flags_accepts_arbitrary_unicode(text in ".{0,500}") {
            for flags in 0..16 {
                let cfg = IdentifierSettings {
                    strip_markdown: flags & 1 != 0,
                    strip_code_comments: flags & 2 != 0,
                    auto_split: flags & 4 != 0,
                    flatten_newlines: flags & 8 != 0,
                };
                let _ = prepare(&text, &cfg);
            }
        }
    }

    #[test]
    fn inline_delimiters_keep_escapes_urls_and_unmatched_text() {
        for (input, expected) in [
            (r"\``code`", "`code"),
            ("` a_b `", "a_b"),
            ("``a`b``", "a`b"),
            ("start `unfinished end", "start `unfinished end"),
            (r"\[visible\] and \_plain\_", "[visible] and _plain_"),
            ("_`a_b`_ and __bold__", "a_b and bold"),
            (
                "https://example.com/a_b_c and `a_b`",
                "https://example.com/a_b_c and a_b",
            ),
            ("literal \0 and **`code`**", "literal \0 and code"),
            (
                "![image](url_(x)) and [unfinished](url",
                "image and [unfinished](url",
            ),
        ] {
            assert_eq!(strip_inline_markdown(input), expected, "{input:?}");
        }
    }

    proptest::proptest! {
        #[test]
        fn mixed_delimiters_never_break_utf8(
            chars in proptest::collection::vec(proptest::prop_oneof![
                3 => proptest::sample::select(vec!['[', ']', '(', ')', '`', '\\', '_', '*', '!', '~', '\0', ' ', '\n']),
                1 => proptest::prelude::any::<char>(),
            ], 0..400),
        ) {
            let input: String = chars.into_iter().collect();
            let _ = strip_markdown(&input);
        }
    }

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
