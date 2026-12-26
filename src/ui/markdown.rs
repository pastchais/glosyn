use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::markdown_fence::Fence;
use crate::translate::Service;
use gpui_kit::{
    AnyElement, App, HighlightStyle, IntoElement, Overflow, ParentElement, SharedString,
    StyleRefinement, Styled,
    base::SelectableText,
    component::{
        ActiveTheme,
        text::{MarkdownExtensions, SelectionFormat, TextView, TextViewStyle},
    },
    div, px, relative, rems,
};

#[derive(Clone, Default)]
pub(super) struct ResultText {
    pub(super) raw: SharedString,
    plain: Arc<OnceLock<SharedString>>,
    rendered: Option<SharedString>,
    /// Pre-prepared stable Markdown blocks frozen during streaming so long
    /// responses update in O(tail) instead of O(N^2).
    blocks: Arc<[SharedString]>,
    tail: Option<SharedString>,
    stable_raw_len: usize,
    has_markdown: bool,
}

impl ResultText {
    fn new(text: &str) -> Self {
        let raw: SharedString = text.to_owned().into();
        if looks_like_markdown(text) {
            let rendered: SharedString = prepare_for_render(text).into();
            Self {
                raw,
                plain: Arc::new(OnceLock::new()),
                rendered: Some(rendered),
                blocks: Arc::from([]),
                tail: None,
                stable_raw_len: 0,
                has_markdown: true,
            }
        } else {
            let plain = Arc::new(OnceLock::new());
            let _ = plain.set(raw.clone());
            Self {
                raw,
                plain,
                rendered: None,
                blocks: Arc::from([]),
                tail: None,
                stable_raw_len: 0,
                has_markdown: false,
            }
        }
    }

    /// Incrementally advance a streaming result in O(tail) when `text` extends
    /// `self.raw` by pure append. Falls back cleanly to full recomputation on
    /// replacement or non-monotonic updates.
    fn update_streaming(&mut self, text: &str) {
        if self.raw.as_ref() == text {
            return;
        }
        let pure_append = !self.raw.is_empty() && text.starts_with(self.raw.as_ref());
        if !pure_append {
            *self = Self::new_streaming(text);
            return;
        }
        let tail_slice = &text[self.stable_raw_len..];
        let (committed, split_offset) = split_completed_blocks(tail_slice);
        let mut has_markdown = self.has_markdown;
        if !committed.is_empty() {
            let mut blocks = self.blocks.to_vec();
            blocks.reserve(committed.len());
            for chunk in committed {
                if !has_markdown && looks_like_markdown(chunk) {
                    has_markdown = true;
                }
                blocks.push(prepare_for_render(chunk).into());
            }
            self.blocks = blocks.into();
        }
        let next_stable_len = self.stable_raw_len + split_offset;
        let active_tail = &text[next_stable_len..];
        if !has_markdown && looks_like_markdown(active_tail) {
            has_markdown = true;
        }
        let tail_rendered = (!active_tail.is_empty()).then(|| {
            if has_markdown {
                SharedString::from(prepare_for_render(active_tail))
            } else {
                SharedString::from(active_tail.to_owned())
            }
        });
        let raw: SharedString = text.to_owned().into();
        let plain = Arc::new(OnceLock::new());
        if !has_markdown {
            let _ = plain.set(raw.clone());
        }
        self.raw = raw;
        self.plain = plain;
        self.rendered = None;
        self.tail = tail_rendered;
        self.stable_raw_len = next_stable_len;
        self.has_markdown = has_markdown;
    }

    fn new_streaming(text: &str) -> Self {
        let (committed, split_offset) = split_completed_blocks(text);
        let mut has_markdown = false;
        let mut blocks = Vec::with_capacity(committed.len());
        for chunk in committed {
            if !has_markdown && looks_like_markdown(chunk) {
                has_markdown = true;
            }
            blocks.push(SharedString::from(prepare_for_render(chunk)));
        }
        let active_tail = &text[split_offset..];
        if !has_markdown && looks_like_markdown(active_tail) {
            has_markdown = true;
        }
        let tail = (!active_tail.is_empty()).then(|| {
            if has_markdown {
                SharedString::from(prepare_for_render(active_tail))
            } else {
                SharedString::from(active_tail.to_owned())
            }
        });
        let raw: SharedString = text.to_owned().into();
        let plain = Arc::new(OnceLock::new());
        if !has_markdown {
            let _ = plain.set(raw.clone());
        }
        Self {
            raw,
            plain,
            rendered: None,
            blocks: blocks.into(),
            tail,
            stable_raw_len: split_offset,
            has_markdown,
        }
    }

    /// Materialize the unified Markdown document once streaming completes.
    /// Streaming updates stay block-incremental, with one full pass at the end.
    fn finalize_if_needed(&mut self, text: &str) {
        if self.raw.as_ref() != text {
            if !self.blocks.is_empty() && text.starts_with(self.raw.as_ref()) {
                self.update_streaming(text);
            } else {
                *self = Self::new(text);
                return;
            }
        }
        let has_streaming_state =
            !self.blocks.is_empty() || self.tail.is_some() || self.stable_raw_len != 0;
        if self.rendered.is_some() || !has_streaming_state {
            return;
        }
        let final_has_markdown = looks_like_markdown(text);
        if self.has_markdown != final_has_markdown {
            *self = Self::new(text);
            return;
        }
        if self.has_markdown && self.rendered.is_none() {
            self.rendered = Some(prepare_for_render(text).into());
        } else {
            self.blocks = Arc::from([]);
            self.tail = None;
            self.stable_raw_len = 0;
        }
    }

    pub(super) fn is_markdown(&self) -> bool {
        self.has_markdown
    }

    /// Lazily strip Markdown only when plain text is actually needed (copy, speak, naming).
    pub(super) fn plain(&self) -> SharedString {
        self.plain
            .get_or_init(|| {
                if self.has_markdown {
                    crate::translate::source::strip_markdown(self.raw.as_ref()).into()
                } else {
                    self.raw.clone()
                }
            })
            .clone()
    }
}

#[derive(Default)]
pub(super) struct ResultTextCache {
    entries: HashMap<Service, ResultText>,
}

impl ResultTextCache {
    /// Exact content comparison covers streaming edits, retries and same-length replacements.
    #[cfg(test)]
    pub(super) fn sync<'a>(&mut self, cards: impl IntoIterator<Item = (Service, &'a str)>) {
        self.sync_with_streaming(
            cards
                .into_iter()
                .map(|(service, text)| (service, text, false)),
        );
    }

    pub(super) fn sync_with_streaming<'a>(
        &mut self,
        cards: impl IntoIterator<Item = (Service, &'a str, bool)>,
    ) {
        let mut active = HashSet::new();
        for (service, text, streaming) in cards {
            active.insert(service);
            let cached = self.entries.entry(service).or_default();
            if streaming {
                cached.update_streaming(text);
            } else {
                cached.finalize_if_needed(text);
            }
        }
        self.entries.retain(|service, _| active.contains(service));
    }

    pub(super) fn get(&self, service: Service) -> Option<&ResultText> {
        self.entries.get(&service)
    }
}

fn safe_markdown_extensions() -> MarkdownExtensions {
    static EXT: OnceLock<MarkdownExtensions> = OnceLock::new();
    EXT.get_or_init(|| MarkdownExtensions::default().raw_html(false))
        .clone()
}

/// Zero-allocation line splitter that handles `\n`, `\r\n`, and bare `\r`.
fn iter_lines(text: &str) -> impl Iterator<Item = &str> {
    struct LineIter<'a> {
        bytes: &'a [u8],
        text: &'a str,
        pos: usize,
        done: bool,
    }
    impl<'a> Iterator for LineIter<'a> {
        type Item = &'a str;
        fn next(&mut self) -> Option<Self::Item> {
            if self.done {
                return None;
            }
            let start = self.pos;
            while self.pos < self.bytes.len() {
                match self.bytes[self.pos] {
                    b'\n' => {
                        let line = &self.text[start..self.pos];
                        self.pos += 1;
                        return Some(line);
                    }
                    b'\r' => {
                        let line = &self.text[start..self.pos];
                        self.pos += 1;
                        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'\n' {
                            self.pos += 1;
                        }
                        return Some(line);
                    }
                    _ => self.pos += 1,
                }
            }
            self.done = true;
            Some(&self.text[start..])
        }
    }
    LineIter {
        bytes: text.as_bytes(),
        text,
        pos: 0,
        done: false,
    }
}

/// Split `text` at blank-line (`\n\n` / `\r\n\r\n`) boundaries outside open code
/// fences, returning the completed prefix blocks and the byte offset where the
/// active tail begins.
fn split_completed_blocks(text: &str) -> (Vec<&str>, usize) {
    let bytes = text.as_bytes();
    let mut blocks = Vec::new();
    let mut block_start = 0usize;
    let mut pos = 0usize;
    let mut in_fence: Option<Fence> = None;
    let mut last_non_empty_end = 0usize;
    let mut saw_non_empty = false;

    while pos < bytes.len() {
        let line_start = pos;
        while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
            pos += 1;
        }
        let line_end = pos;
        if pos < bytes.len() {
            if bytes[pos] == b'\r' && pos + 1 < bytes.len() && bytes[pos + 1] == b'\n' {
                pos += 2;
            } else {
                pos += 1;
            }
        }
        let line = &text[line_start..line_end];
        if let Some(fence) = in_fence {
            saw_non_empty = true;
            last_non_empty_end = line_end;
            if fence.closes(line) {
                in_fence = None;
            }
            continue;
        }
        if let Some(opener) = Fence::open(line) {
            in_fence = Some(opener);
            saw_non_empty = true;
            last_non_empty_end = line_end;
            continue;
        }
        if line.trim().is_empty() {
            if saw_non_empty && pos < bytes.len() {
                // Only commit once something follows the blank line so trailing
                // single-newline/blank-line edits remain part of the active tail.
                let next_non_ws = bytes[pos..]
                    .iter()
                    .position(|&b| b != b' ' && b != b'\t' && b != b'\r' && b != b'\n');
                if let Some(rel) = next_non_ws {
                    // Advance to the start of the line containing the next content.
                    let mut next_line_start = pos + rel;
                    while next_line_start > pos
                        && bytes[next_line_start - 1] != b'\n'
                        && bytes[next_line_start - 1] != b'\r'
                    {
                        next_line_start -= 1;
                    }
                    let chunk = &text[block_start..last_non_empty_end];
                    if !chunk.trim().is_empty() {
                        blocks.push(chunk);
                    }
                    block_start = next_line_start;
                    pos = next_line_start;
                    saw_non_empty = false;
                }
            }
        } else {
            if !saw_non_empty {
                block_start = line_start;
            }
            saw_non_empty = true;
            last_non_empty_end = line_end;
        }
    }

    (blocks, block_start)
}

#[inline]
fn skip_up_to_3_indent(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < bytes.len() && i < 3 && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    Some(i)
}

#[inline]
fn has_non_ws(s: &str) -> bool {
    s.chars().any(|c| !c.is_whitespace())
}

fn is_heading_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(mut i) = skip_up_to_3_indent(bytes) else {
        return false;
    };
    let start = i;
    while i < bytes.len() && bytes[i] == b'#' {
        i += 1;
    }
    let hashes = i - start;
    if !(1..=6).contains(&hashes) {
        return false;
    }
    let ws_start = i;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    i > ws_start && i < bytes.len() && !line[i..].chars().next().is_some_and(char::is_whitespace)
}

fn is_bullet_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(mut i) = skip_up_to_3_indent(bytes) else {
        return false;
    };
    if i >= bytes.len() || !matches!(bytes[i], b'-' | b'*' | b'+') {
        return false;
    }
    i += 1;
    let ws_start = i;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    i > ws_start && i < bytes.len() && !line[i..].chars().next().is_some_and(char::is_whitespace)
}

fn is_ordered_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(mut i) = skip_up_to_3_indent(bytes) else {
        return false;
    };
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start || i >= bytes.len() || !matches!(bytes[i], b'.' | b')') {
        return false;
    }
    i += 1;
    let ws_start = i;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    i > ws_start && i < bytes.len() && !line[i..].chars().next().is_some_and(char::is_whitespace)
}

fn is_quote_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(mut i) = skip_up_to_3_indent(bytes) else {
        return false;
    };
    if i >= bytes.len() || bytes[i] != b'>' {
        return false;
    }
    i += 1;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    i < bytes.len() && has_non_ws(&line[i..])
}

fn is_hr_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(i) = skip_up_to_3_indent(bytes) else {
        return false;
    };
    if i >= bytes.len() || !matches!(bytes[i], b'-' | b'*' | b'_') {
        return false;
    }
    let marker = bytes[i];
    let mut count = 0usize;
    for &b in &bytes[i..] {
        if b == marker {
            count += 1;
        } else if b != b' ' && b != b'\t' {
            return false;
        }
    }
    count >= 3
}

fn is_table_sep_line(line: &str) -> bool {
    let trimmed = line.trim_matches([' ', '\t']);
    if !trimmed.contains('|') || !trimmed.contains("---") {
        return false;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cols = 0usize;
    for cell in inner.split('|') {
        let cell = cell.trim_matches([' ', '\t']);
        let core = cell.strip_prefix(':').unwrap_or(cell);
        let core = core.strip_suffix(':').unwrap_or(core);
        if core.len() < 3 || !core.bytes().all(|b| b == b'-') {
            return false;
        }
        cols += 1;
    }
    cols >= 2
}

fn has_inline_code(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i + 1;
            if let Some(rel) = bytes[start..].iter().position(|&b| b == b'`')
                && rel > 0
            {
                return true;
            }
            return false;
        }
        i += 1;
    }
    false
}

fn has_paired_delim(line: &str, ch: u8) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == ch && bytes[i + 1] == ch {
            let content_start = i + 2;
            let first = line[content_start..].chars().next();
            if first.is_some_and(|c| !c.is_whitespace() && c != ch as char) {
                let mut j = content_start + 1;
                while j + 1 < bytes.len() {
                    if bytes[j] == ch && bytes[j + 1] == ch {
                        let last = line[content_start..j].chars().next_back();
                        if last.is_some_and(|c| !c.is_whitespace() && c != ch as char) {
                            return true;
                        }
                        break;
                    }
                    j += 1;
                }
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

fn has_md_link(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(close_rel) = bytes[i + 1..].iter().position(|&b| b == b']')
        {
            if close_rel > 0 {
                let after = i + 1 + close_rel + 1;
                if after < bytes.len() && bytes[after] == b'(' {
                    let rest = &line[after + 1..];
                    if (rest.starts_with("https://")
                        || rest.starts_with("http://")
                        || rest.starts_with("mailto:"))
                        && let Some(end) = rest.find(')')
                        && !rest[..end].chars().any(char::is_whitespace)
                    {
                        return true;
                    }
                }
            }
            i += close_rel + 2;
            continue;
        }
        i += 1;
    }
    false
}

fn has_single_star_italic(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'*'
            && (i == 0 || bytes[i - 1] != b'*')
            && i + 1 < bytes.len()
            && bytes[i + 1] != b'*'
        {
            let content_start = i + 1;
            let mut j = content_start;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'*'
                    && (j == 0 || bytes[j - 1] != b'*')
                    && (j + 1 >= bytes.len() || bytes[j + 1] != b'*')
                {
                    let inner = &line[content_start..j];
                    if !inner.is_empty()
                        && inner.chars().next().is_some_and(|c| !c.is_whitespace())
                        && inner
                            .chars()
                            .next_back()
                            .is_some_and(|c| !c.is_whitespace())
                    {
                        return true;
                    }
                    break;
                }
                j += 1;
            }
        }
        i += 1;
    }
    false
}

fn has_bounded_double_underscore(line: &str) -> bool {
    let bytes = line.as_bytes();
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'_' && bytes[i + 1] == b'_' {
            let prev = line[..i].chars().next_back();
            let before_ok = prev.is_none_or(|c| !is_word(c));
            let after_open_ok = i + 2 < bytes.len() && bytes[i + 2] != b'_';
            if before_ok && after_open_ok {
                let start = i + 2;
                let mut j = start;
                while j + 1 < bytes.len() {
                    if bytes[j] == b'_' && bytes[j + 1] == b'_' {
                        let after = line[j + 2..].chars().next();
                        if after.is_none_or(|c| !is_word(c)) {
                            let inner = &line[start..j];
                            if !inner.is_empty()
                                && inner.chars().next().is_some_and(|c| !c.is_whitespace())
                                && inner
                                    .chars()
                                    .next_back()
                                    .is_some_and(|c| !c.is_whitespace())
                            {
                                return true;
                            }
                            break;
                        }
                    }
                    j += 1;
                }
            }
        }
        i += 1;
    }
    false
}

/// Returns `true` when `text` contains recognizable Markdown formatting that benefits
/// from rich rendering while leaving plain translations, file paths, and math comparisons intact.
pub(super) fn looks_like_markdown(text: &str) -> bool {
    if !text.bytes().any(|b| {
        matches!(
            b,
            b'*' | b'_' | b'`' | b'#' | b'~' | b'[' | b'>' | b'-' | b'+' | b'|' | b'.' | b')'
        )
    }) {
        return false;
    }
    let mut non_empty_lines = 0usize;
    let mut bullet_lines = 0usize;
    let mut ordered_lines = 0usize;
    let mut quote_lines = 0usize;
    let mut prose_quote = false;
    let mut prev_had_pipe = false;

    for line in iter_lines(text) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            prev_had_pipe = false;
            continue;
        }
        non_empty_lines += 1;
        if Fence::open(line).is_some() || is_heading_line(line) {
            return true;
        }
        if prev_had_pipe && is_table_sep_line(line) {
            return true;
        }
        prev_had_pipe = line.contains('|');

        if is_bullet_line(line) {
            bullet_lines += 1;
        }
        if is_ordered_line(line) {
            ordered_lines += 1;
        }
        if is_quote_line(line) {
            quote_lines += 1;
            let body = trimmed.trim_start_matches('>').trim_start();
            // Avoid mistaking numeric comparisons like `> 50% of users` for a blockquote.
            if body.chars().next().is_some_and(|c| !c.is_ascii_digit()) {
                prose_quote = true;
            }
        }
        if (line.contains("**") && has_paired_delim(line, b'*'))
            || (line.contains('`') && has_inline_code(line))
            || (line.contains("~~") && has_paired_delim(line, b'~'))
            || (line.contains("](") && has_md_link(line))
            || (line.contains('*') && has_single_star_italic(line))
            || (line.contains("__") && has_bounded_double_underscore(line))
        {
            return true;
        }
    }

    bullet_lines >= 2
        || (bullet_lines >= 1 && non_empty_lines >= 2)
        || ordered_lines >= 2
        || quote_lines >= 2
        || prose_quote
}

fn is_unicode_punct(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c as u32,
            0x2000..=0x206F
                | 0x3000..=0x303F
                | 0xFE10..=0xFE6F
                | 0xFF01..=0xFF0F
                | 0xFF1A..=0xFF20
                | 0xFF3B..=0xFF40
                | 0xFF5B..=0xFF65
        )
}

/// Work around CommonMark's strict flanking rule when `**...**` borders punctuation on the
/// inside and CJK/letter characters on the outside (e.g. `**类型（Type）**是指` or `这是**“类型”**`).
fn fix_cjk_emphasis_flanking(line: &str) -> Cow<'_, str> {
    if !line.contains("**") {
        return Cow::Borrowed(line);
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len() + 8);
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = line[i + 1..].chars().next().unwrap();
            out.push('\\');
            out.push(next);
            i += 1 + next.len_utf8();
            continue;
        }
        // Leave inline code spans untouched.
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let ticks = i - start;
            let mut scan = i;
            let mut close_end = None;
            while scan < bytes.len() {
                if bytes[scan] == b'`' {
                    let close_start = scan;
                    while scan < bytes.len() && bytes[scan] == b'`' {
                        scan += 1;
                    }
                    if scan - close_start == ticks {
                        close_end = Some(scan);
                        break;
                    }
                } else {
                    scan += 1;
                }
            }
            let end = close_end.unwrap_or(i);
            out.push_str(&line[start..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'*' {
            let run_start = i;
            while i < bytes.len() && bytes[i] == b'*' {
                i += 1;
            }
            let stars = i - run_start;
            if matches!(stars, 2 | 3) {
                let mut scan = i;
                let mut matched = None;
                while scan < bytes.len() {
                    if bytes[scan] == b'\\' && scan + 1 < bytes.len() {
                        scan += 2;
                        continue;
                    }
                    if bytes[scan] == b'`' {
                        let tick_start = scan;
                        while scan < bytes.len() && bytes[scan] == b'`' {
                            scan += 1;
                        }
                        let ticks = scan - tick_start;
                        while scan < bytes.len() {
                            if bytes[scan] == b'`' {
                                let close_start = scan;
                                while scan < bytes.len() && bytes[scan] == b'`' {
                                    scan += 1;
                                }
                                if scan - close_start == ticks {
                                    break;
                                }
                            } else {
                                scan += 1;
                            }
                        }
                        continue;
                    }
                    if bytes[scan] == b'*' {
                        let close_start = scan;
                        while scan < bytes.len() && bytes[scan] == b'*' {
                            scan += 1;
                        }
                        if scan - close_start == stars {
                            let inner = &line[i..close_start];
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
                if let Some((inner, close_end)) = matched {
                    let prev = out.chars().next_back();
                    let inner_first = inner.chars().next().unwrap();
                    let inner_last = inner.chars().next_back().unwrap();
                    let next = line[close_end..].chars().next();
                    if prev.is_some_and(|c| !c.is_whitespace() && !is_unicode_punct(c))
                        && is_unicode_punct(inner_first)
                    {
                        out.push(' ');
                    }
                    out.push_str(&line[run_start..close_end]);
                    if is_unicode_punct(inner_last)
                        && next.is_some_and(|c| !c.is_whitespace() && !is_unicode_punct(c))
                    {
                        out.push(' ');
                    }
                    i = close_end;
                    continue;
                }
            }
            out.push_str(&line[run_start..i]);
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Cow::Owned(out)
}

fn is_table_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|') || is_table_sep_line(line)
}

fn should_append_hard_break(cur: &str, next: &str) -> bool {
    if cur.trim().is_empty() || next.trim().is_empty() {
        return false;
    }
    if cur.ends_with("  ") || cur.ends_with('\\') {
        return false;
    }
    if is_heading_line(cur)
        || is_hr_line(cur)
        || is_table_line(cur)
        || Fence::open(next).is_some()
        || is_heading_line(next)
        || is_hr_line(next)
        || is_bullet_line(next)
        || is_ordered_line(next)
        || is_table_line(next)
    {
        return false;
    }
    if is_quote_line(next) {
        return is_quote_line(cur);
    }
    true
}

/// Normalize LLM/translator Markdown output for `TextView::markdown`:
/// - keeps single newlines inside paragraphs & blockquotes as visual line breaks,
/// - preserves fenced code blocks, lists, headings, and tables unchanged,
/// - fixes CJK punctuation flanking around `**...**` emphasis.
pub(super) fn prepare_for_render(text: &str) -> String {
    let mut processed: Vec<(Cow<'_, str>, bool)> = Vec::new();
    let mut in_fence: Option<Fence> = None;

    for raw in iter_lines(text) {
        if let Some(fence) = in_fence {
            processed.push((Cow::Borrowed(raw), true));
            if fence.closes(raw) {
                in_fence = None;
            }
            continue;
        }
        if let Some(opener) = Fence::open(raw) {
            in_fence = Some(opener);
            processed.push((Cow::Borrowed(raw), true));
            continue;
        }
        processed.push((fix_cjk_emphasis_flanking(raw), false));
    }

    let mut out = String::with_capacity(text.len() + processed.len() * 2);
    for (idx, (line, fenced)) in processed.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line);
        if !fenced
            && let Some((next_line, next_fenced)) = processed.get(idx + 1)
            && !next_fenced
            && should_append_hard_break(line, next_line)
        {
            out.push_str("  ");
        }
    }
    out
}

pub(crate) fn plain_text(raw: &str) -> String {
    if looks_like_markdown(raw) {
        crate::translate::source::strip_markdown(raw)
    } else {
        raw.to_owned()
    }
}

pub(super) fn preview_text(raw: &str) -> String {
    let cleaned;
    let source = if looks_like_markdown(raw) {
        cleaned = crate::translate::source::strip_markdown(raw);
        cleaned.as_str()
    } else {
        raw
    };
    source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(160)
        .collect()
}

fn result_text_view_style(cx: &App) -> TextViewStyle {
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);
    table = table
        .border_1()
        .border_color(cx.theme().border)
        .rounded(px(6.));

    let mut style = TextViewStyle::default()
        .paragraph_gap(rems(0.5))
        .heading_font_size(|level, base| match level {
            1 => base * 1.22,
            2 => base * 1.14,
            3 => base * 1.07,
            _ => base,
        })
        .inline_code(HighlightStyle {
            background_color: Some(cx.theme().secondary),
            ..Default::default()
        })
        .code_block(
            StyleRefinement::default()
                .font_family("Consolas")
                .text_size(rems(13. / 14.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary),
        )
        .table(table);
    style.heading_base_font_size = cx.theme().font_size * (15. / 14.);
    style.is_dark = cx.theme().is_dark();
    style
}

fn inline_code_style(cx: &App) -> StyleRefinement {
    StyleRefinement::default()
        .font_family("Consolas")
        .text_size(rems(13. / 14.))
        .text_color(cx.theme().foreground)
        .px(px(4.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(cx.theme().secondary)
}

/// Render a translation result: formatted Markdown when Markdown syntax is present,
/// block-incremental while streaming to keep 60 Hz updates O(tail), and unified
/// once completed for seamless cross-paragraph selection.
pub(super) fn render_result(
    id_prefix: &str,
    text: &ResultText,
    streaming: bool,
    cx: &App,
) -> AnyElement {
    if !text.is_markdown() {
        return div()
            .w_full()
            .min_w_0()
            .line_height(relative(1.6))
            .child(SelectableText::new(
                SharedString::from(id_prefix.to_owned()),
                text.raw.clone(),
            ))
            .into_any_element();
    }
    if streaming && !text.blocks.is_empty() {
        let style = result_text_view_style(cx);
        let mut container = div().flex().flex_col().w_full().min_w_0().gap(rems(0.5));
        for (idx, block) in text.blocks.iter().enumerate() {
            container = container.child(markdown_view(
                format!("{id_prefix}-blk-{idx}"),
                block.clone(),
                style.clone(),
                cx,
            ));
        }
        if let Some(tail) = &text.tail {
            container = container.child(markdown_view(
                format!("{id_prefix}-tail"),
                tail.clone(),
                style,
                cx,
            ));
        }
        return container.into_any_element();
    }
    let rendered = text
        .rendered
        .clone()
        .or_else(|| text.tail.clone())
        .unwrap_or_else(|| prepare_for_render(text.raw.as_ref()).into());
    markdown_view(
        format!("{id_prefix}-md"),
        rendered,
        result_text_view_style(cx),
        cx,
    )
}

fn markdown_view(id: String, text: SharedString, style: TextViewStyle, cx: &App) -> AnyElement {
    TextView::markdown(SharedString::from(id), text)
        .w_full()
        .min_w_0()
        .selectable(true)
        .selection_format(SelectionFormat::Plain)
        .markdown_extensions(safe_markdown_extensions())
        .style(style)
        .line_height(relative(1.6))
        .list_style(
            StyleRefinement::default()
                .text_color(cx.theme().muted_foreground)
                .pr(rems(0.55)),
        )
        .blockquote_style(
            StyleRefinement::default()
                .border_l_2()
                .border_color(cx.theme().accent_foreground)
                .pl(rems(0.75))
                .py(rems(0.2))
                .text_color(cx.theme().muted_foreground),
        )
        .inline_code_style(inline_code_style(cx))
        .on_link_click(|url, _, _, cx| {
            if url.starts_with("https://") || url.starts_with("http://") {
                cx.open_url(url);
            }
        })
        .into_any_element()
}

/// Render a standalone Markdown document (such as GitHub Release notes) using
/// the same safe extensions and clickable-link behavior as translation cards.
pub(super) fn render_markdown_document(id: &str, raw: &str, cx: &App) -> AnyElement {
    let prepared: SharedString = prepare_for_render(raw).into();
    let mut style = result_text_view_style(cx);
    style.heading_base_font_size = cx.theme().font_size;
    markdown_view(id.to_owned(), prepared, style, cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual release benchmark; run alone with --nocapture"]
    fn measure_release_text_and_dictionary() {
        use std::{hint::black_box, time::Instant};

        fn measure(label: &str, repeats: usize, mut run: impl FnMut()) {
            let mut samples = Vec::new();
            for _ in 0..21 {
                let start = Instant::now();
                for _ in 0..repeats {
                    run();
                }
                samples.push(start.elapsed().as_secs_f64() * 1000. / repeats as f64);
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "B5_MEASURE {}",
                serde_json::json!({
                    "label": label, "p50_ms": samples[10], "p95_ms": samples[19],
                })
            );
        }

        // This exact test runs in a fresh process and never reads the user's dictionaries.
        crate::config::isolate_data_dir();
        let start = Instant::now();
        assert!(
            !crate::translate::dictionary::lookup("hello")
                .unwrap()
                .meanings
                .is_empty()
        );
        println!(
            "B5_MEASURE {}",
            serde_json::json!({"label": "dictionary_first", "ms": start.elapsed().as_secs_f64() * 1000.})
        );
        let start = Instant::now();
        assert!(
            crate::translate::dictionary::lookup_cjk_pos("记录")
                .unwrap()
                .is_some()
        );
        println!(
            "B5_MEASURE {}",
            serde_json::json!({"label": "reverse_first", "ms": start.elapsed().as_secs_f64() * 1000.})
        );
        measure("dictionary_warm", 100, || {
            black_box(crate::translate::dictionary::lookup(black_box("configured")).unwrap());
        });
        for size in [4_000, 18_000] {
            let text: String = "## 标题\n**文本**与 `code`。\n\n~~~rust\nlet value = 1;\n~~~\n"
                .chars()
                .cycle()
                .take(size)
                .collect();
            measure(&format!("derive_{size}"), 1, || {
                black_box(ResultText::new(black_box(&text)));
            });
            let mut cache = ResultTextCache::default();
            cache.sync([(Service::Google, text.as_str())]);
            measure(&format!("cached_{size}"), 100, || {
                cache.sync([(Service::Google, black_box(text.as_str()))]);
                black_box(cache.get(Service::Google).unwrap().clone());
            });
            // Measure 120-chunk incremental streaming of the full document.
            let mut boundaries: Vec<usize> = text
                .char_indices()
                .map(|(i, _)| i)
                .step_by((size / 120).max(1))
                .skip(1)
                .collect();
            boundaries.push(text.len());
            measure(&format!("stream_120_chunks_{size}"), 1, || {
                let mut stream_cache = ResultTextCache::default();
                for &end in &boundaries {
                    stream_cache.sync_with_streaming([(Service::Google, &text[..end], true)]);
                }
                stream_cache.sync_with_streaming([(Service::Google, text.as_str(), false)]);
                black_box(stream_cache.get(Service::Google).unwrap().clone());
            });
        }
    }

    #[test]
    fn streaming_incremental_blocks_match_full_render_on_completion() {
        let doc = "## 标题\n**类型（Type）**是指变量类型。\n第一行\n第二行\n\n```rust\nlet x = **a**;\n```\n\n- 要点一\n- 要点二";
        let mut cache = ResultTextCache::default();
        for (i, ch) in doc.char_indices() {
            let end = i + ch.len_utf8();
            cache.sync_with_streaming([(Service::IndexTranslate, &doc[..end], true)]);
        }
        let streaming_entry = cache.get(Service::IndexTranslate).unwrap();
        assert!(streaming_entry.is_markdown());
        assert!(
            streaming_entry.blocks.len() >= 2,
            "completed paragraphs and fences must freeze into stable blocks"
        );
        cache.sync_with_streaming([(Service::IndexTranslate, doc, false)]);
        let final_entry = cache.get(Service::IndexTranslate).unwrap();
        assert_eq!(
            final_entry.rendered.as_deref(),
            Some(prepare_for_render(doc).as_str())
        );
        assert_eq!(final_entry.plain().as_ref(), plain_text(doc));
    }

    #[test]
    fn streaming_lists_across_blank_lines_match_full_render_on_completion() {
        for doc in [
            "- 第一项\n\n- 第二项\n\n- 第三项",
            "- 第一项\n\n\n- 第二项",
            "- 第一项\n  续行\n\n- 第二项",
            "前言\n\n- 第一项\n\n- 第二项\n\n结尾",
            "1. 第一项\n\n2. 第二项\n\n3. 第三项",
        ] {
            let mut cache = ResultTextCache::default();
            for (i, ch) in doc.char_indices() {
                let end = i + ch.len_utf8();
                cache.sync_with_streaming([(Service::IndexTranslate, &doc[..end], true)]);
            }
            cache.sync_with_streaming([(Service::IndexTranslate, doc, false)]);
            let entry = cache.get(Service::IndexTranslate).unwrap();
            assert!(
                entry.is_markdown(),
                "streaming Markdown was not detected for {doc:?}"
            );
            assert_eq!(
                entry.rendered.as_deref(),
                Some(prepare_for_render(doc).as_str()),
                "streaming render diverged for {doc:?}"
            );
            assert_eq!(entry.plain().as_ref(), plain_text(doc));
        }
    }

    #[test]
    fn tab_indented_fences_are_not_detected_as_fenced_code() {
        for line in ["\t~~~rust", " \t~~~rust", "  \t~~~rust", "    ~~~rust"] {
            assert!(!looks_like_markdown(line), "invalid fence: {line:?}");
            assert_eq!(plain_text(line), line);
        }
    }

    #[test]
    fn unchanged_results_reuse_text_and_same_length_replacements_refresh_every_view() {
        let mut cache = ResultTextCache::default();
        // Use heap-backed strings; short SharedStrings may store their bytes inline.
        let prefix = "word".repeat(20);
        let first = format!("**{prefix}甲**");
        let replacement = format!("**{prefix}乙**");
        cache.sync([(Service::Google, first.as_str())]);
        let shown = cache.get(Service::Google).unwrap().clone();
        let shown_plain = shown.plain();
        cache.sync([(Service::Google, first.as_str())]);
        let unchanged = cache.get(Service::Google).unwrap();
        assert_eq!(shown.raw.as_ptr(), unchanged.raw.as_ptr());
        assert_eq!(shown_plain.as_ptr(), unchanged.plain().as_ptr());
        assert_eq!(
            shown.rendered.as_ref().unwrap().as_ptr(),
            unchanged.rendered.as_ref().unwrap().as_ptr()
        );

        cache.sync([(Service::Google, replacement.as_str())]);
        let next = cache.get(Service::Google).unwrap();
        assert_eq!(next.raw.as_ref(), replacement);
        assert_eq!(next.plain().as_ref(), format!("{prefix}乙"));
        assert_eq!(next.rendered.as_deref(), Some(replacement.as_str()));
        // Menus retain the text they displayed even if a stream updates the card.
        assert_eq!(shown.raw.as_ref(), first);
        assert_eq!(shown.plain().as_ref(), format!("{prefix}甲"));
        cache.sync([(Service::Google, "")]);
        assert!(cache.get(Service::Google).unwrap().plain().is_empty());
        assert!(!cache.get(Service::Google).unwrap().is_markdown());
        cache.sync([]);
        assert!(cache.get(Service::Google).is_none());
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(96))]

        #[test]
        fn fenced_unicode_stays_literal_in_rendering_and_cleanup(
            tilde in proptest::prelude::any::<bool>(),
            indent in 0usize..4,
            width in 3usize..24,
            extra in 0usize..8,
            payload in "[^\r\n]{0,100}",
            crlf in proptest::prelude::any::<bool>(),
        ) {
            let marker = if tilde { "~" } else { "`" };
            let padding = " ".repeat(indent);
            let opener = format!("{padding}{}语言", marker.repeat(width));
            // Short, wrong-marker, over-indented and nonblank-suffix lines cannot close it.
            let body = format!("literal **{payload}**\n{}\n{}\n    {}\n{}suffix\n__value__",
                marker.repeat(width - 1), if tilde { "```" } else { "~~~" },
                marker.repeat(width), marker.repeat(width));
            let normalized = format!("{opener}\n{body}\n{padding}{} \t", marker.repeat(width + extra));
            let input = if crlf { normalized.replace('\n', "\r\n") } else { normalized.clone() };
            proptest::prop_assert!(looks_like_markdown(&input));
            proptest::prop_assert_eq!(prepare_for_render(&input), normalized);
            proptest::prop_assert_eq!(crate::translate::source::strip_markdown(&input), body.as_str());
            proptest::prop_assert_eq!(plain_text(&input), body);
        }

        #[test]
        fn tab_indentation_cannot_turn_plain_tildes_into_a_fence(
            spaces in 0usize..4,
            tabs in 1usize..5,
            width in 3usize..30,
            info in "[a-zA-Z0-9]{0,40}",
        ) {
            let text = format!("{}{}{}{info}", " ".repeat(spaces), "\t".repeat(tabs), "~".repeat(width));
            proptest::prop_assert!(!looks_like_markdown(&text));
            proptest::prop_assert_eq!(plain_text(&text), text);
        }

        #[test]
        fn result_cache_tracks_current_cards_through_replacements_and_removal(
            changes in proptest::collection::vec((0usize..3, 0u8..4, "[\\p{L}\\p{N}]{1,40}", proptest::prelude::any::<bool>()), 1..60),
        ) {
            let services = [Service::Google, Service::OpenAI, Service::Dictionary];
            let mut cache = ResultTextCache::default();
            let mut expected = HashMap::new();
            for (index, format, payload, remove) in changes {
                let service = services[index];
                if remove {
                    expected.remove(&service);
                } else {
                    let raw = match format {
                        0 => payload.clone(),
                        1 => format!("## {payload}"),
                        2 => format!("~~~\n{payload}\n~~~"),
                        _ => format!("**{payload}**"),
                    };
                    expected.insert(service, (raw, payload, format != 0));
                }
                cache.sync(expected.iter().map(|(&service, (raw, _, _))| (service, raw.as_str())));
                proptest::prop_assert_eq!(cache.entries.len(), expected.len());
                for service in services {
                    if let Some((raw, plain, markdown)) = expected.get(&service) {
                        let result = cache.get(service).unwrap();
                        proptest::prop_assert_eq!(result.raw.as_ref(), raw.as_str());
                        let actual_plain = result.plain();
                        proptest::prop_assert_eq!(actual_plain.as_ref(), plain.as_str());
                        proptest::prop_assert_eq!(result.is_markdown(), *markdown);
                        if *markdown {
                            proptest::prop_assert_eq!(result.rendered.as_deref(), Some(raw.as_str()));
                        }
                    } else {
                        proptest::prop_assert!(cache.get(service).is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn detects_markdown_without_false_positives_on_plain_translations() {
        assert!(!looks_like_markdown("你好"));
        assert!(!looks_like_markdown("你好；喂。"));
        assert!(!looks_like_markdown("2 * 3 * 4 = 24"));
        assert!(!looks_like_markdown("get_user_name and max_bubble_height"));
        assert!(!looks_like_markdown("C:\\Users\\demo\\file_name.txt"));
        assert!(!looks_like_markdown("> 50% 的用户偏好深色模式"));
        assert!(!looks_like_markdown("1984. That was a great year."));
        assert!(!looks_like_markdown("-10 degrees Celsius"));

        let bilibili_explain = "类型脚本\n\n\
            - **类型 (Type)**: 指变量或数据可以存储的值种类（如数字、文本、布尔值）。\n\
            - **脚本 (Script)**: 指一系列按顺序执行的指令，通常用于自动化任务或控制程序流程。\n\
            - **组合含义**: 指在脚本中显式声明变量类型或进行类型检查的编程实践。";
        assert!(looks_like_markdown(bilibili_explain));
        assert!(looks_like_markdown("类型脚本\n\n- 要点一"));
        assert!(looks_like_markdown("1. 第一步\n2. 第二步"));
        assert!(looks_like_markdown("使用 `Option<T>` 处理空值"));
        assert!(looks_like_markdown("## 总结\n内容"));
        assert!(looks_like_markdown("```rust\nfn main() {}\n```"));
        assert!(looks_like_markdown(
            "| 词 | 义 |\n| --- | --- |\n| a | 一 |"
        ));
        assert!(looks_like_markdown(
            "| 词 | 义 | 注 |\n| :--- | :---: | ---: |\n| a | 一 | ok |"
        ));
        assert!(looks_like_markdown("| 词 | 义\n| :--- | ---:\n| a | 一"));
        assert!(looks_like_markdown("词 | 义\n--- | ---:\na | 一"));
        assert!(looks_like_markdown("点击[官网](https://example.com)查看"));
    }

    #[test]
    fn prepares_line_breaks_and_cjk_emphasis_flanking() {
        let bilibili_explain = "类型脚本\n\n\
            - **类型 (Type)**: 指变量或数据可以存储的值种类。\n\
            - **脚本 (Script)**: 指一系列按顺序执行的指令。";
        assert_eq!(prepare_for_render(bilibili_explain), bilibili_explain);

        assert_eq!(
            prepare_for_render("**译文**：你好\n**说明**：问候语"),
            "**译文**：你好  \n**说明**：问候语"
        );
        assert_eq!(
            prepare_for_render("- **类型（Type）**是指变量类型。\n- 这是**“核心”**概念。"),
            "- **类型（Type）** 是指变量类型。\n- 这是 **“核心”** 概念。"
        );
        assert_eq!(
            prepare_for_render("```rust\nlet x = **a**;\nlet y = 1;\n```"),
            "```rust\nlet x = **a**;\nlet y = 1;\n```"
        );
        assert_eq!(
            prepare_for_render("保留 `**类型（Type）**是指` 原样"),
            "保留 `**类型（Type）**是指` 原样"
        );
    }

    #[test]
    fn plain_text_and_preview_strip_markdown_cleanly() {
        let md = "类型脚本\n\n- **类型 (Type)**: 值种类";
        assert_eq!(plain_text(md), "类型脚本\n\n类型 (Type): 值种类");
        assert_eq!(preview_text("## **标题**与说明\n第二行"), "标题与说明");
        assert_eq!(plain_text("get_user_name"), "get_user_name");
    }
}
