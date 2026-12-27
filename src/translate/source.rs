//! Source text preprocessors prior to translation:
//! - `strip_markdown`: removes Markdown syntax markers while keeping prose text.
//! - `strip_code_comments`: strips `//`, `/* */`, and leading `#` comment delimiters
//!   without breaking URL schemes such as `https://`.
//! - `auto_split`: splits `camelCase`, `PascalCase`, `snake_case`, `kebab-case`,
//!   and mixed alphanumeric identifiers into natural words.
//! - `flatten_newlines`: merges intra-paragraph hard line wraps (common in PDFs
//!   and narrow columns) while preserving blank-line paragraph boundaries.

use crate::config::IdentifierSettings;
use crate::markdown_fence::Fence;
use std::borrow::Cow;

#[cfg(test)]
pub fn prepare(text: &str, cfg: &IdentifierSettings) -> String {
    prepare_with_protected(text, cfg, &[])
}

pub fn prepare_with_protected(
    text: &str,
    cfg: &IdentifierSettings,
    protected_terms: &[String],
) -> String {
    let mut out = normalize_line_endings(text);

    if cfg.strip_code_comments {
        out = strip_comments(&out);
    }
    if cfg.strip_markdown {
        out = strip_markdown(&out);
    }
    if cfg.flatten_newlines && out.contains('\n') {
        out = merge_hard_line_breaks(&out, cfg.auto_split, protected_terms);
    } else if cfg.auto_split {
        out = split_identifiers(&out, protected_terms);
    }
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    let trimmed_start = out.len() - out.trim_start().len();
    if trimmed_start > 0 {
        out.drain(..trimmed_start);
    }
    out
}

fn normalize_line_endings(text: &str) -> String {
    if !has_special_line_endings(text.as_bytes()) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\u{0085}' | '\u{2028}' | '\u{2029}' => out.push('\n'),
            _ => out.push(ch),
        }
    }
    out
}

fn has_special_line_endings(bytes: &[u8]) -> bool {
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'\r' => return true,
            0xC2 if bytes.get(index + 1) == Some(&0x85) => return true,
            0xE2 if bytes.get(index + 1) == Some(&0x80)
                && matches!(bytes.get(index + 2), Some(0xA8 | 0xA9)) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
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

fn merge_hard_line_breaks(text: &str, auto_split: bool, protected_terms: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<Fence> = None;
    let mut paragraph = false;
    let mut preserve_break = false;
    let mut previous = "";
    for raw in text.split('\n') {
        if let Some(active) = fence {
            out.push('\n');
            out.push_str(raw);
            if active.closes(raw) {
                fence = None;
            }
            continue;
        }
        let line = raw.trim();
        if line.is_empty() {
            paragraph = true;
            continue;
        }
        fence = Fence::open(raw);
        let code = fence.is_some() || raw.starts_with("    ") || raw.starts_with('\t');
        let block = code || line.starts_with('|') || heading_prefix_len(line).is_some();
        let list = list_prefix_len(line).is_some() || line.starts_with(['•', '◦', '▪']);
        if let Some(last) = out.chars().next_back() {
            let first = line.chars().next().expect("nonempty line");
            if paragraph {
                out.push_str("\n\n");
            } else if preserve_break || block || list {
                out.push('\n');
            } else if last == '-' && first.is_ascii_lowercase() && hyphenated_word(previous) {
                out.pop();
            } else if !(is_cjk(last) && is_cjk(first)) {
                out.push(' ');
            }
        }
        if code || list {
            out.push_str(raw);
        } else if auto_split {
            append_identifiers(line, protected_terms, false, &mut out);
        } else {
            out.push_str(line);
        }
        previous = line;
        preserve_break = block;
        paragraph = false;
    }
    out
}

fn hyphenated_word(line: &str) -> bool {
    line.split_whitespace()
        .next_back()
        .and_then(|word| word.strip_suffix('-'))
        .is_some_and(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_alphabetic()))
}

/// Heuristic for `lowerCamelCase` inside prose sentences (`getUserId`, `maxHeight`),
/// excluding brand/OS names like `iPhone`, `eBay`, `macOS`, `iOS`, `tvOS`.
fn is_unmistakable_camel_in_prose(token: &str) -> bool {
    let mut chars = token.char_indices().enumerate();
    let Some((_, (_, first))) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let Some((first_upper, byte_index)) =
        chars.find_map(|(index, (byte, ch))| ch.is_ascii_uppercase().then_some((index, byte)))
    else {
        return false;
    };
    // Skip `iPhone` / `eBay` (only 1 lowercase char before uppercase).
    if first_upper < 2 {
        return false;
    }
    // Skip `macOS` / `watchOS` (trailing 2-letter all-caps OS suffix).
    let tail = &token[byte_index..];
    !(matches!(tail, "OS" | "UI" | "DB") || tail == "ID" && first_upper <= 3)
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

fn is_scheme_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')
}

fn is_identifier_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// Unicode `\w` approximation matching the regex crate's word-boundary semantics:
/// `Alphabetic`, decimal digits, underscore, and join controls.
fn is_word_char(c: char) -> bool {
    c.is_alphabetic() || is_decimal_digit(c) || c == '_' || matches!(c, '\u{200C}' | '\u{200D}')
}

fn is_word_char_before(text: &str, index: usize) -> bool {
    if index == 0 {
        return false;
    }
    let byte = text.as_bytes()[index - 1];
    if byte.is_ascii() {
        byte.is_ascii_alphanumeric() || byte == b'_'
    } else {
        text[..index].chars().next_back().is_some_and(is_word_char)
    }
}

fn is_word_char_at(text: &str, index: usize) -> bool {
    let Some(&byte) = text.as_bytes().get(index) else {
        return false;
    };
    if byte.is_ascii() {
        byte.is_ascii_alphanumeric() || byte == b'_'
    } else {
        text[index..].chars().next().is_some_and(is_word_char)
    }
}

fn is_word_boundary_before(text: &str, index: usize) -> bool {
    is_word_char_before(text, index) != is_word_char_at(text, index)
}

/// End of the greedy `[^\s<>"']+` identifier/URL tail starting at `start`.
fn identifier_tail_end(text: &str, start: usize) -> usize {
    let mut end = start;
    for (offset, ch) in text[start..].char_indices() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'') {
            break;
        }
        end = start + offset + ch.len_utf8();
    }
    end
}

/// Match the identifier regex at byte offset `index`: either a protected URL-like
/// token (`true`) or a bare word token (`false`). Returns the exclusive end offset.
fn match_identifier_at(text: &str, index: usize) -> Option<(usize, bool)> {
    let bytes = text.as_bytes();
    let first = *bytes.get(index)?;
    // `[?&#][^\s<>"']+`
    if matches!(first, b'?' | b'&' | b'#') {
        let tail_start = index + 1;
        let end = identifier_tail_end(text, tail_start);
        if end > tail_start {
            return Some((end, true));
        }
    }
    if !first.is_ascii_alphabetic() || !is_word_boundary_before(text, index) {
        return None;
    }
    // `\b[A-Za-z][A-Za-z0-9_-]*` run, reused to detect an adjacent `://` scheme.
    let mut run_end = index + 1;
    while run_end < bytes.len() && is_identifier_char(bytes[run_end]) {
        run_end += 1;
    }
    // `\b[A-Za-z][A-Za-z0-9+.-]*://[^\s<>"']+`: `_` is an identifier char but not a
    // scheme char, while `+`/`.` can extend the scheme past the identifier run.
    let run_has_underscore = bytes[index..run_end].contains(&b'_');
    let scheme_end = if run_has_underscore {
        None
    } else if bytes.get(run_end) == Some(&b':') && bytes[run_end..].starts_with(b"://") {
        Some(run_end)
    } else if matches!(bytes.get(run_end), Some(b'+' | b'.')) {
        let mut end = run_end;
        while end < bytes.len() && is_scheme_char(bytes[end]) {
            end += 1;
        }
        (bytes[end..].starts_with(b"://")).then_some(end)
    } else {
        None
    };
    if let Some(scheme_end) = scheme_end {
        let tail_start = scheme_end + 3;
        let end = identifier_tail_end(text, tail_start);
        if end > tail_start {
            return Some((end, true));
        }
    }
    // `\b[A-Za-z][A-Za-z0-9_-]*[A-Za-z0-9]\b` with greedy backtracking on the tail.
    let mut end = run_end;
    while end >= index + 2 {
        if bytes[end - 1].is_ascii_alphanumeric() && is_word_boundary_before(text, end) {
            return Some((end, false));
        }
        end -= 1;
    }
    None
}

/// Prose only splits on `_` or unmistakable lowerCamelCase; plain lowercase words
/// can be copied without the adjacency and glossary checks in `split_identifier_token`.
fn prose_token_may_split(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.contains(&b'_') || bytes.iter().skip(2).any(|b| b.is_ascii_uppercase())
}

/// Split an ASCII identifier token into space-separated words using the same camel/digit
/// boundaries as `naming::split_words`, without its dictionary-candidate normalization.
fn split_identifier_words(token: &str) -> Option<String> {
    if !token.is_ascii() {
        let words = crate::naming::split_words(token);
        return (words.len() > 1).then(|| words.join(" "));
    }
    let bytes = token.as_bytes();
    let mut out = String::with_capacity(token.len() + 4);
    let mut word_start = 0usize;
    let mut word_count = 0usize;
    let push_word = |out: &mut String, word: &str, count: &mut usize| {
        if word.is_empty() {
            return;
        }
        if *count > 0 {
            out.push(' ');
        }
        out.push_str(word);
        *count += 1;
    };
    for (index, &byte) in bytes.iter().enumerate() {
        if !byte.is_ascii_alphanumeric() {
            push_word(&mut out, &token[word_start..index], &mut word_count);
            word_start = index + 1;
            continue;
        }
        if index == word_start {
            continue;
        }
        let previous = bytes[index - 1];
        let next = bytes.get(index + 1).copied();
        let camel_boundary = byte.is_ascii_uppercase()
            && (previous.is_ascii_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_ascii_uppercase()
                    && next.is_some_and(|next| next.is_ascii_lowercase())));
        let digit_boundary = (byte.is_ascii_digit() && previous.is_ascii_alphabetic())
            || (byte.is_ascii_alphabetic() && previous.is_ascii_digit());
        if camel_boundary || digit_boundary {
            push_word(&mut out, &token[word_start..index], &mut word_count);
            word_start = index;
        }
    }
    push_word(&mut out, &token[word_start..], &mut word_count);
    (word_count > 1).then_some(out)
}

/// Returns `Some(split)` only when the token changes; callers keep the original otherwise.
fn split_identifier_token(
    token: &str,
    prefix: &str,
    suffix: &str,
    all_code_tokens: bool,
    protected_terms: &[String],
) -> Option<String> {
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
        return None;
    }
    // Never split user-defined Glossary terms (e.g. `WebGPU`, `TypeScript`) or `UTF-8`/`SHA-256`.
    if is_standard_tech_hyphen_code(token)
        || protected_terms
            .iter()
            .any(|term| term.eq_ignore_ascii_case(token))
    {
        return None;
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
        return None;
    }
    split_identifier_words(token)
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

    let mut out = String::with_capacity(text.len());
    append_identifiers(text, protected_terms, all_code_tokens, &mut out);
    out
}

fn append_identifiers(
    text: &str,
    protected_terms: &[String],
    all_code_tokens: bool,
    out: &mut String,
) {
    let bytes = text.as_bytes();
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index];
        let candidate = first.is_ascii_alphabetic() || matches!(first, b'?' | b'&' | b'#');
        if candidate && let Some((end, is_url)) = match_identifier_at(text, index) {
            out.push_str(&text[copied..index]);
            let token = &text[index..end];
            if is_url || (!all_code_tokens && !prose_token_may_split(token)) {
                out.push_str(token);
            } else if let Some(split) = split_identifier_token(
                token,
                &text[..index],
                &text[end..],
                all_code_tokens,
                protected_terms,
            ) {
                out.push_str(&split);
            } else {
                out.push_str(token);
            }
            copied = end;
            index = end;
            continue;
        }
        index += if first.is_ascii() {
            1
        } else {
            text[index..].chars().next().map_or(1, char::len_utf8)
        };
    }
    out.push_str(&text[copied..]);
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
        if ranges.is_empty() {
            return;
        }
        debug_assert!(ranges.windows(2).all(|pair| pair[0].end <= pair[1].start));
        let literals = std::mem::take(&mut self.literals);
        let mut remapped = Vec::with_capacity(literals.len());
        let mut range_index = 0;
        let mut removed_before = 0;
        for (position, literal) in literals {
            while range_index < ranges.len() && ranges[range_index].end <= position {
                removed_before += ranges[range_index].end - ranges[range_index].start;
                range_index += 1;
            }
            if range_index < ranges.len() && ranges[range_index].start <= position {
                continue;
            }
            remapped.push((position - removed_before, literal));
        }
        for range in ranges.iter().rev() {
            self.text.drain(range.clone());
        }
        self.literals = remapped;
    }

    fn finish(self) -> String {
        if self.literals.is_empty() {
            return self.text;
        }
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
    if !bytes.contains(&b'`') {
        return InlineText {
            text: line.to_owned(),
            literals: Vec::new(),
        };
    }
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
    text.remove(markdown_link_marks(&text.text));
}

pub(crate) fn markdown_link_marks(line: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    if !bytes.contains(&b'[') || !bytes.windows(2).any(|pair| pair == b"](") {
        return Vec::new();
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
    removed
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn strip_underscore_emphasis(text: &mut InlineText, count: usize) {
    let s = &text.text;
    let bytes = s.as_bytes();
    if !bytes.contains(&b'_') {
        return;
    }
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
    if !text.text.as_bytes().contains(&b'\\') {
        return;
    }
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

fn is_url_tail_char(c: char) -> bool {
    c != '\0' && !c.is_whitespace() && !matches!(c, '<' | '>' | '"' | '\'' | ')')
}

/// Byte ranges of `\b(?:https?|ftp|mailto):[^\x00\s<>"')]+` matches.
fn find_bare_urls(text: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let first = bytes[index];
        if !matches!(first, b'h' | b'f' | b'm') || !is_word_boundary_before(text, index) {
            index += 1;
            continue;
        }
        let rest = &bytes[index..];
        let prefix_len = if rest.starts_with(b"https:") {
            6
        } else if rest.starts_with(b"http:") {
            5
        } else if rest.starts_with(b"ftp:") {
            4
        } else if rest.starts_with(b"mailto:") {
            7
        } else {
            index += 1;
            continue;
        };
        let tail_start = index + prefix_len;
        let mut end = tail_start;
        for (offset, ch) in text[tail_start..].char_indices() {
            if !is_url_tail_char(ch) {
                break;
            }
            end = tail_start + offset + ch.len_utf8();
        }
        if end == tail_start {
            index += 1;
            continue;
        }
        ranges.push(index..end);
        index = end;
    }
    ranges
}

/// Collect opening/closing delimiter ranges for `~~...~~`, `***...***`, `**...**`,
/// and `*...*` with the same single-line, non-whitespace-edge semantics as the
/// previous regular expressions. Delimiters never appear inside the inner text,
/// so the first marker after the opening character is always the closing run.
fn collect_emphasis_removals(
    text: &str,
    marker: u8,
    width: usize,
    removed: &mut Vec<std::ops::Range<usize>>,
) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut index = 0;
    while index + width <= len {
        if bytes[index] != marker || !bytes[index..index + width].iter().all(|&b| b == marker) {
            index += 1;
            continue;
        }
        let content_start = index + width;
        let Some(first) = text[content_start..].chars().next() else {
            index += 1;
            continue;
        };
        if first.is_whitespace() || first as u32 == u32::from(marker) {
            index += 1;
            continue;
        }
        let after_first = content_start + first.len_utf8();
        let Some(relative) = bytes[after_first..].iter().position(|&b| b == marker) else {
            index += 1;
            continue;
        };
        let close = after_first + relative;
        if close + width > len || !bytes[close..close + width].iter().all(|&b| b == marker) {
            index += 1;
            continue;
        }
        let inner = &text[content_start..close];
        if inner.contains('\n') || inner.chars().next_back().is_none_or(char::is_whitespace) {
            index += 1;
            continue;
        }
        removed.push(index..index + width);
        removed.push(close..close + width);
        index = close + width;
    }
}

fn strip_inline_markdown_cow(line: &str) -> Cow<'_, str> {
    let bytes = line.as_bytes();
    if !bytes
        .iter()
        .any(|b| matches!(b, b'`' | b'[' | b'*' | b'_' | b'~' | b'\\'))
    {
        return Cow::Borrowed(line);
    }
    let mut out = extract_inline_code(line);
    if bytes.contains(&b'[') {
        strip_links_and_images(&mut out);
    }
    let urls: Vec<_> = find_bare_urls(&out.text)
        .into_iter()
        .map(|range| {
            let value = out.text[range.clone()].to_owned();
            (range, Some(value))
        })
        .collect();
    out.rewrite(urls);
    for (marker, width) in [(b'~', 2), (b'*', 3), (b'*', 2), (b'*', 1)] {
        if !out.text.as_bytes().contains(&marker) {
            continue;
        }
        let mut removed = Vec::new();
        collect_emphasis_removals(&out.text, marker, width, &mut removed);
        out.remove(removed);
    }
    if out.text.as_bytes().contains(&b'_') {
        for count in [3, 2, 1] {
            strip_underscore_emphasis(&mut out, count);
        }
    }
    unescape_markdown(&mut out);
    Cow::Owned(out.finish())
}

#[cfg(test)]
fn strip_inline_markdown(line: &str) -> String {
    strip_inline_markdown_cow(line).into_owned()
}

fn heading_prefix_len(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && index < 3 && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    let hash_start = index;
    while index < bytes.len() && index - hash_start < 6 && bytes[index] == b'#' {
        index += 1;
    }
    if index == hash_start || index >= bytes.len() || !matches!(bytes[index], b' ' | b'\t') {
        return None;
    }
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    Some(index)
}

fn strip_trailing_heading_hashes(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    let mut hash_start = end;
    while hash_start > 0 && bytes[hash_start - 1] == b'#' {
        hash_start -= 1;
    }
    if hash_start == end {
        return line;
    }
    let mut start = hash_start;
    while start > 0 && matches!(bytes[start - 1], b' ' | b'\t') {
        start -= 1;
    }
    if start == hash_start {
        return line;
    }
    &line[..start]
}

fn quote_prefix_len(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && index < 3 && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    let start = index;
    while index < bytes.len() && bytes[index] == b'>' {
        index += 1;
        if index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
            index += 1;
        }
    }
    if index > start { index } else { 0 }
}

/// Unicode `Decimal_Number` (`\d` in the regex crate) without a regex dependency.
fn is_decimal_digit(c: char) -> bool {
    matches!(
        c as u32,
        0x0030..=0x0039
            | 0x0660..=0x0669
            | 0x06F0..=0x06F9
            | 0x07C0..=0x07C9
            | 0x0966..=0x096F
            | 0x09E6..=0x09EF
            | 0x0A66..=0x0A6F
            | 0x0AE6..=0x0AEF
            | 0x0B66..=0x0B6F
            | 0x0BE6..=0x0BEF
            | 0x0C66..=0x0C6F
            | 0x0CE6..=0x0CEF
            | 0x0D66..=0x0D6F
            | 0x0DE6..=0x0DEF
            | 0x0E50..=0x0E59
            | 0x0ED0..=0x0ED9
            | 0x0F20..=0x0F29
            | 0x1040..=0x1049
            | 0x1090..=0x1099
            | 0x17E0..=0x17E9
            | 0x1810..=0x1819
            | 0x1946..=0x194F
            | 0x19D0..=0x19D9
            | 0x1A80..=0x1A89
            | 0x1A90..=0x1A99
            | 0x1B50..=0x1B59
            | 0x1BB0..=0x1BB9
            | 0x1C40..=0x1C49
            | 0x1C50..=0x1C59
            | 0xA620..=0xA629
            | 0xA8D0..=0xA8D9
            | 0xA900..=0xA909
            | 0xA9D0..=0xA9D9
            | 0xA9F0..=0xA9F9
            | 0xAA50..=0xAA59
            | 0xABF0..=0xABF9
            | 0xFF10..=0xFF19
            | 0x104A0..=0x104A9
            | 0x10D30..=0x10D39
            | 0x11066..=0x1106F
            | 0x110F0..=0x110F9
            | 0x11136..=0x1113F
            | 0x111D0..=0x111D9
            | 0x112F0..=0x112F9
            | 0x11450..=0x11459
            | 0x114D0..=0x114D9
            | 0x11650..=0x11659
            | 0x116C0..=0x116C9
            | 0x11730..=0x11739
            | 0x118E0..=0x118E9
            | 0x11950..=0x11959
            | 0x11C50..=0x11C59
            | 0x11D50..=0x11D59
            | 0x11DA0..=0x11DA9
            | 0x11F50..=0x11F59
            | 0x16A60..=0x16A69
            | 0x16AC0..=0x16AC9
            | 0x16B50..=0x16B59
            | 0x1D7CE..=0x1D7FF
            | 0x1E140..=0x1E149
            | 0x1E2F0..=0x1E2F9
            | 0x1E4F0..=0x1E4F9
            | 0x1E950..=0x1E959
            | 0x1FBF0..=0x1FBF9
    )
}

fn list_prefix_len(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    let mut chars = line[index..].char_indices();
    let (_, first) = chars.next()?;
    if matches!(first, '-' | '*' | '+') {
        index += 1;
    } else if is_decimal_digit(first) {
        let mut digits_end = index + first.len_utf8();
        for (offset, ch) in chars {
            if !is_decimal_digit(ch) {
                break;
            }
            digits_end = index + offset + ch.len_utf8();
        }
        index = digits_end;
        if index < bytes.len() && matches!(bytes[index], b'.' | b')') {
            index += 1;
        } else {
            return None;
        }
    } else {
        return None;
    }
    let whitespace_start = index;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    if index == whitespace_start {
        return None;
    }
    if index + 3 <= bytes.len()
        && bytes[index] == b'['
        && matches!(bytes[index + 1], b' ' | b'x' | b'X')
        && bytes[index + 2] == b']'
    {
        let mut after_box = index + 3;
        let box_whitespace_start = after_box;
        while after_box < bytes.len() && matches!(bytes[after_box], b' ' | b'\t') {
            after_box += 1;
        }
        if after_box > box_whitespace_start {
            index = after_box;
        }
    }
    Some(index)
}

fn is_horizontal_rule(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && index < 3 && matches!(bytes[index], b' ' | b'\t') {
        index += 1;
    }
    if index >= bytes.len() || !matches!(bytes[index], b'-' | b'*' | b'_') {
        return false;
    }
    let marker = bytes[index];
    let mut count = 0;
    while index < bytes.len() {
        if bytes[index] == marker {
            count += 1;
        } else if !matches!(bytes[index], b' ' | b'\t') {
            return false;
        }
        index += 1;
    }
    count >= 3
}

/// Remove Markdown syntax markers while preserving prose, code identifiers, and URLs.
pub(crate) fn strip_markdown(text: &str) -> String {
    let normalized;
    let text = if text.contains('\r') {
        normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        text
    };
    let mut lines: Vec<Cow<'_, str>> = Vec::new();
    let mut in_fence: Option<Fence> = None;

    for raw_line in text.split('\n') {
        if let Some(fence) = in_fence {
            if fence.closes(raw_line) {
                in_fence = None;
            } else {
                lines.push(Cow::Borrowed(raw_line));
            }
            continue;
        }
        if let Some(opener) = Fence::open(raw_line) {
            in_fence = Some(opener);
            continue;
        }
        if is_horizontal_rule(raw_line) {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push(Cow::Borrowed(""));
            }
            continue;
        }
        let mut line = &raw_line[quote_prefix_len(raw_line)..];
        if let Some(prefix) = heading_prefix_len(line) {
            line = strip_trailing_heading_hashes(&line[prefix..]);
        }
        if let Some(prefix) = list_prefix_len(line) {
            line = &line[prefix..];
        }
        let cleaned = match strip_inline_markdown_cow(line) {
            Cow::Borrowed(cleaned) => Cow::Borrowed(cleaned.trim_end()),
            Cow::Owned(mut cleaned) => {
                let trimmed_len = cleaned.trim_end().len();
                cleaned.truncate(trimmed_len);
                Cow::Owned(cleaned)
            }
        };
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
    let mut out = String::with_capacity(text.len());
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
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

fn strip_line_comment_delimiters(line: &str) -> Cow<'_, str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") {
        let rest = trimmed.trim_start_matches('/');
        let rest = rest.strip_prefix('!').unwrap_or(rest);
        return Cow::Borrowed(
            rest.strip_prefix(' ')
                .or_else(|| rest.strip_prefix('\t'))
                .unwrap_or(rest),
        );
    }
    if trimmed.starts_with('#') {
        let rest = trimmed.trim_start_matches('#');
        if rest.is_empty() {
            return Cow::Borrowed("");
        }
        if let Some(stripped) = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t')) {
            return Cow::Borrowed(stripped);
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
                    Cow::Borrowed(left)
                } else if left.is_empty() {
                    Cow::Borrowed(right)
                } else {
                    Cow::Owned(format!("{left} {right}"))
                };
            }
        }
        i += 1;
    }
    Cow::Borrowed(line)
}

fn strip_block_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some(relative) = text[search..].find("/*") {
        let open = search + relative;
        let Some(close_relative) = text[open + 2..].find("*/") else {
            break;
        };
        let close = open + 2 + close_relative + 2;
        out.push_str(&text[copied..open]);
        out.push_str(&strip_block_comment_delimiters(&text[open..close]));
        copied = close;
        search = close;
    }
    out.push_str(&text[copied..]);
    out
}

fn strip_comments(text: &str) -> String {
    let without_blocks = strip_block_comments(text);
    if !without_blocks
        .as_bytes()
        .iter()
        .any(|b| matches!(b, b'/' | b'#'))
    {
        return without_blocks;
    }
    let mut out = String::with_capacity(without_blocks.len());
    for (index, line) in without_blocks.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&strip_line_comment_delimiters(line));
    }
    out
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

    #[test]
    fn nested_markdown_boundaries_are_stripped_safely() {
        for (input, expected) in [
            ("***bold italic***", "bold italic"),
            ("**bold** ~~old~~ *italic*", "bold old italic"),
            ("> > 引用\n- [x] **任务** 与 `代码`", "引用\n任务 与 代码"),
            ("> - [ ] **未完成** ~~旧~~", "未完成 旧"),
            (
                "#### 标题 ####\n###NoSpace\n---\n正文",
                "标题\n###NoSpace\n\n正文",
            ),
            (
                "[outer [inner](https://e.com/inner)](https://e.com/outer)",
                "outer inner",
            ),
            ("[label](https://example.com/a_(b)) tail", "label tail"),
            (
                "[unfinished](https://e.com and **still** open",
                "[unfinished](https://e.com and still open",
            ),
            ("![image](picture.png)", "image"),
        ] {
            assert_eq!(strip_markdown(input), expected, "{input:?}");
        }
    }

    #[test]
    fn urls_emails_and_versions_stay_protected_during_identifier_splitting() {
        let cfg = IdentifierSettings {
            auto_split: true,
            strip_markdown: true,
            ..Default::default()
        };
        assert_eq!(
            prepare(
                "Contact user_name@example.com or visit https://example.com/aPath?userId=42&sortOrder=asc#mySection.",
                &cfg,
            ),
            "Contact user_name@example.com or visit https://example.com/aPath?userId=42&sortOrder=asc#mySection."
        );
        assert_eq!(
            prepare(
                "Upgrade v0.2.0-beta+build and HTTP/2; file main.rs uses get_user_name and max_bubble_height.",
                &cfg,
            ),
            "Upgrade v0.2.0-beta+build and HTTP/2; file main.rs uses get user name and max bubble height."
        );
        assert_eq!(
            prepare("get_user_name max-bubble-height", &cfg),
            "get user name max bubble height"
        );
        assert_eq!(
            prepare(
                "See [getUserName](https://example.com/getUserName?sortOrder=asc).",
                &cfg,
            ),
            "See get User Name."
        );
        let protected = vec!["WebGPU".to_string(), "TypeScript".to_string()];
        assert_eq!(
            prepare_with_protected(
                "WebGPU and TypeScript use get_web_gpu_id.",
                &cfg,
                &protected,
            ),
            "WebGPU and TypeScript use get web gpu id."
        );
    }

    #[test]
    fn c_rust_and_python_comments_are_stripped_without_breaking_urls() {
        let cfg = IdentifierSettings {
            strip_code_comments: true,
            auto_split: false,
            ..Default::default()
        };
        assert_eq!(
            prepare(
                "/* compute height */\nint popupHeight = 10; // keep within viewport\nhttps://example.com/a//b",
                &cfg,
            ),
            "compute height\nint popupHeight = 10; keep within viewport\nhttps://example.com/a//b"
        );
        assert_eq!(
            prepare(
                "/// Translate selected text\n#[derive(Clone)]\nstruct Popup { width: u32 } // pixels\nlet url = \"https://x.com/a//b\";",
                &cfg,
            ),
            "Translate selected text\n#[derive(Clone)]\nstruct Popup { width: u32 } pixels\nlet url = \"https://x.com/a//b\";"
        );
        assert_eq!(
            prepare(
                "# Retry on failure\n#include <stdio.h>\n    # indented note\n#not a comment\nx = 1  # trailing",
                &cfg,
            ),
            "Retry on failure\n#include <stdio.h>\nindented note\n#not a comment\nx = 1  # trailing"
        );
        assert_eq!(
            prepare("/* see https://example.com/a//b */\nint x; // note", &cfg),
            "see https://example.com/a//b\nint x; note"
        );
        assert_eq!(
            prepare("/* unterminated comment", &cfg),
            "/* unterminated comment"
        );
    }

    #[test]
    fn pdf_wraps_preserve_structural_lines_code_and_links() {
        let settings = IdentifierSettings {
            flatten_newlines: true,
            auto_split: true,
            ..Default::default()
        };
        let source = "Read the docu-\nment.\n- First item\n- Second item\n1. One\n2. Two\n\n```rust\nlet user_id = 1;\n    nextStep();\n\n```\nSee https://example.org/not-\na-link\n\nNote -\ntext";
        let expected = "Read the document.\n- First item\n- Second item\n1. One\n2. Two\n\n```rust\nlet user_id = 1;\n    nextStep();\n\n```\nSee https://example.org/not- a-link\n\nNote - text";
        assert_eq!(prepare(source, &settings), expected);
    }

    #[test]
    fn flatten_merges_pdf_hyphen_wraps_and_respects_boundaries() {
        let cfg = IdentifierSettings {
            flatten_newlines: true,
            auto_split: false,
            ..Default::default()
        };
        assert_eq!(
            prepare(
                "The trans-\nlation layer keeps hyphen-\nated words.\n\nNew paragraph.",
                &cfg,
            ),
            "The translation layer keeps hyphenated words.\n\nNew paragraph."
        );
        assert_eq!(prepare("trans-\nLation", &cfg), "trans- Lation");
        assert_eq!(prepare("hello -\nWorld", &cfg), "hello - World");
        assert_eq!(
            prepare("第一行\n第二行\n\n中文\nEnglish", &cfg),
            "第一行第二行\n\n中文 English"
        );
        assert_eq!(prepare("alpha\n \t\nbeta", &cfg), "alpha\n\nbeta");
    }

    proptest::proptest! {
        #[test]
        fn nested_markdown_wrappers_and_link_urls_strip_cleanly(
            label in "[A-Za-z][A-Za-z0-9]{1,16}",
            tail in "[a-z]{1,12}",
        ) {
            let input = format!(
                "## **{label}** ~~old~~ ***{tail}***\n> - [x] [`{label}`](https://example.com/{label}?userId=42)"
            );
            let expected = format!("{label} old {tail}\n{label}");
            proptest::prop_assert_eq!(strip_markdown(&input), expected);

            let cfg = IdentifierSettings {
                strip_markdown: true,
                auto_split: true,
                flatten_newlines: true,
                ..Default::default()
            };
            let prepared = prepare(
                "See [getUserName](https://example.com/getUserName?sortOrder=asc) and user_name@example.com v0.1.2-beta.",
                &cfg,
            );
            proptest::prop_assert_eq!(
                prepared,
                "See get User Name and user_name@example.com v0.1.2-beta."
            );
        }

        #[test]
        fn urls_emails_versions_and_identifiers_stay_protected(
            word in "[a-zA-Z][a-zA-Z0-9]{1,12}",
        ) {
            let url = format!("https://example.com/aPath/{word}?userId=42&sortOrder=asc#mySection");
            let email = format!("user_{word}@example.com");
            let input = format!(
                "Visit {url} or email {email} in v0.2.0-beta+build using get_user_name and max_bubble_height."
            );
            let cfg = IdentifierSettings {
                auto_split: true,
                strip_markdown: true,
                ..Default::default()
            };
            let out = prepare(&input, &cfg);
            proptest::prop_assert!(out.contains(&url));
            proptest::prop_assert!(out.contains(&email));
            proptest::prop_assert!(out.contains("v0.2.0-beta+build"));
            proptest::prop_assert!(out.contains("get user name"));
            proptest::prop_assert!(out.contains("max bubble height"));
        }

        #[test]
        fn code_comment_markers_preserve_text_and_urls(
            note in "[A-Za-z][A-Za-z0-9]{0,10}( [A-Za-z0-9]{1,10}){0,3}",
        ) {
            let cfg = IdentifierSettings {
                strip_code_comments: true,
                auto_split: false,
                ..Default::default()
            };
            let c = format!(
                "/* {note} */\nint value = 1; // {note}\nconst char* u = \"https://example.com/a//b\";"
            );
            proptest::prop_assert_eq!(
                prepare(&c, &cfg),
                format!("{note}\nint value = 1; {note}\nconst char* u = \"https://example.com/a//b\";")
            );
            let python = format!("# {note}\n#include <stdio.h>\n    # {note}\nx = 1 # tail");
            proptest::prop_assert_eq!(
                prepare(&python, &cfg),
                format!("{note}\n#include <stdio.h>\n{note}\nx = 1 # tail")
            );
            let rust = format!("/// {note}\n#[derive(Clone)]\n//! {note}\nstruct S;");
            proptest::prop_assert_eq!(
                prepare(&rust, &cfg),
                format!("{note}\n#[derive(Clone)]\n{note}\nstruct S;")
            );
        }

        #[test]
        fn pdf_hyphenated_wraps_merge_without_touching_paragraphs(
            first in "[a-z]{2,10}",
            second in "[a-z]{2,10}",
            cjk in "[一-鿿]{2,6}",
        ) {
            let input = format!("{first}-\n{second}\n\n{cjk}\n{cjk}");
            let cfg = IdentifierSettings {
                flatten_newlines: true,
                auto_split: false,
                ..Default::default()
            };
            proptest::prop_assert_eq!(
                prepare(&input, &cfg),
                format!("{first}{second}\n\n{cjk}{cjk}")
            );
        }
    }

    #[test]
    fn fast_identifier_split_matches_naming_rules() {
        for token in [
            "user_id",
            "getUserName",
            "HTTPServer",
            "v0_2_0",
            "foo2bar",
            "max-bubble-height",
            "plain",
            "UTF8",
            "a_b_c",
        ] {
            let expected = crate::naming::split_words(token);
            let expected = (expected.len() > 1).then(|| expected.join(" "));
            assert_eq!(split_identifier_words(token), expected, "{token}");
        }
    }
}
