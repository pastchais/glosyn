use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};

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
use regex::Regex;

#[derive(Clone, Default)]
pub(super) struct ResultText {
    pub(super) raw: SharedString,
    pub(super) plain: SharedString,
    rendered: Option<SharedString>,
}

impl ResultText {
    fn new(text: &str) -> Self {
        let raw: SharedString = text.to_owned().into();
        if looks_like_markdown(text) {
            Self {
                raw,
                plain: crate::translate::source::strip_markdown(text).into(),
                rendered: Some(prepare_for_render(text).into()),
            }
        } else {
            Self {
                plain: raw.clone(),
                raw,
                rendered: None,
            }
        }
    }

    pub(super) fn is_markdown(&self) -> bool {
        self.rendered.is_some()
    }
}

#[derive(Default)]
pub(super) struct ResultTextCache {
    entries: HashMap<Service, ResultText>,
}

impl ResultTextCache {
    /// Exact content comparison covers streaming edits, retries and same-length replacements.
    pub(super) fn sync<'a>(&mut self, cards: impl IntoIterator<Item = (Service, &'a str)>) {
        let mut active = HashSet::new();
        for (service, text) in cards {
            active.insert(service);
            let cached = self.entries.entry(service).or_default();
            if cached.raw.as_ref() != text {
                *cached = ResultText::new(text);
            }
        }
        self.entries.retain(|service, _| active.contains(service));
    }

    pub(super) fn get(&self, service: Service) -> Option<&ResultText> {
        self.entries.get(&service)
    }
}

static HEADING_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t]{0,3}#{1,6}[ \t]+\S").unwrap());
static BULLET_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t]{0,3}[-*+][ \t]+\S").unwrap());
static ORDERED_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t]{0,3}\d+[.)][ \t]+\S").unwrap());
static QUOTE_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[ \t]{0,3}>[ \t]*\S").unwrap());
static HR_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[ \t]{0,3}(?:(?:-[ \t]*){3,}|(?:\*[ \t]*){3,}|(?:_[ \t]*){3,})$").unwrap()
});
static TABLE_SEP_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[ \t]*\|?[ \t]*:?-{3,}:?[ \t]*(?:\|[ \t]*:?-{3,}:?[ \t]*)+\|?[ \t]*$").unwrap()
});
static INLINE_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`[^`\n]+`").unwrap());
static BOLD_STAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*[^\s*](?:[^*\n]*?[^\s*])?\*\*").unwrap());
static STRIKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"~~[^\s~](?:[^~\n]*?[^\s~])?~~").unwrap());
static MD_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[^\]\n]+\]\((?:https?|mailto):[^)\s]+\)").unwrap());

fn safe_markdown_extensions() -> MarkdownExtensions {
    static EXT: OnceLock<MarkdownExtensions> = OnceLock::new();
    EXT.get_or_init(|| MarkdownExtensions::default().raw_html(false))
        .clone()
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
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut non_empty_lines = 0usize;
    let mut bullet_lines = 0usize;
    let mut ordered_lines = 0usize;
    let mut quote_lines = 0usize;
    let mut prose_quote = false;
    let mut prev_had_pipe = false;

    for line in normalized.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            prev_had_pipe = false;
            continue;
        }
        non_empty_lines += 1;
        if Fence::open(line).is_some() || HEADING_LINE.is_match(line) {
            return true;
        }
        if prev_had_pipe && TABLE_SEP_LINE.is_match(line) {
            return true;
        }
        prev_had_pipe = line.contains('|');

        if BULLET_LINE.is_match(line) {
            bullet_lines += 1;
        }
        if ORDERED_LINE.is_match(line) {
            ordered_lines += 1;
        }
        if QUOTE_LINE.is_match(line) {
            quote_lines += 1;
            let body = trimmed.trim_start_matches('>').trim_start();
            // Avoid mistaking numeric comparisons like `> 50% of users` for a blockquote.
            if body.chars().next().is_some_and(|c| !c.is_ascii_digit()) {
                prose_quote = true;
            }
        }
        if BOLD_STAR.is_match(line)
            || INLINE_CODE.is_match(line)
            || STRIKE.is_match(line)
            || MD_LINK.is_match(line)
            || has_single_star_italic(line)
            || has_bounded_double_underscore(line)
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
fn fix_cjk_emphasis_flanking(line: &str) -> String {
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
    out
}

fn is_table_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|') || TABLE_SEP_LINE.is_match(line)
}

fn should_append_hard_break(cur: &str, next: &str) -> bool {
    if cur.trim().is_empty() || next.trim().is_empty() {
        return false;
    }
    if cur.ends_with("  ") || cur.ends_with('\\') {
        return false;
    }
    if HEADING_LINE.is_match(cur)
        || HR_LINE.is_match(cur)
        || is_table_line(cur)
        || Fence::open(next).is_some()
        || HEADING_LINE.is_match(next)
        || HR_LINE.is_match(next)
        || BULLET_LINE.is_match(next)
        || ORDERED_LINE.is_match(next)
        || is_table_line(next)
    {
        return false;
    }
    if QUOTE_LINE.is_match(next) {
        return QUOTE_LINE.is_match(cur);
    }
    true
}

/// Normalize LLM/translator Markdown output for `TextView::markdown`:
/// - keeps single newlines inside paragraphs & blockquotes as visual line breaks,
/// - preserves fenced code blocks, lists, headings, and tables unchanged,
/// - fixes CJK punctuation flanking around `**...**` emphasis.
pub(super) fn prepare_for_render(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    let mut processed: Vec<(String, bool)> = Vec::with_capacity(raw_lines.len());
    let mut in_fence: Option<Fence> = None;

    for &raw in &raw_lines {
        if let Some(fence) = in_fence {
            processed.push((raw.to_string(), true));
            if fence.closes(raw) {
                in_fence = None;
            }
            continue;
        }
        if let Some(opener) = Fence::open(raw) {
            in_fence = Some(opener);
            processed.push((raw.to_string(), true));
            continue;
        }
        processed.push((fix_cjk_emphasis_flanking(raw), false));
    }

    let mut out = String::with_capacity(normalized.len() + raw_lines.len() * 2);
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
/// or plain `SelectableText` otherwise.
pub(super) fn render_result(id_prefix: &str, text: &ResultText, cx: &App) -> AnyElement {
    let Some(rendered) = &text.rendered else {
        return div()
            .w_full()
            .min_w_0()
            .line_height(relative(1.6))
            .child(SelectableText::new(
                SharedString::from(id_prefix.to_owned()),
                text.raw.clone(),
            ))
            .into_any_element();
    };
    markdown_view(
        format!("{id_prefix}-md"),
        rendered.clone(),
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
        cache.sync([(Service::Google, first.as_str())]);
        let unchanged = cache.get(Service::Google).unwrap();
        assert_eq!(shown.raw.as_ptr(), unchanged.raw.as_ptr());
        assert_eq!(shown.plain.as_ptr(), unchanged.plain.as_ptr());
        assert_eq!(
            shown.rendered.as_ref().unwrap().as_ptr(),
            unchanged.rendered.as_ref().unwrap().as_ptr()
        );

        cache.sync([(Service::Google, replacement.as_str())]);
        let next = cache.get(Service::Google).unwrap();
        assert_eq!(next.raw.as_ref(), replacement);
        assert_eq!(next.plain.as_ref(), format!("{prefix}乙"));
        assert_eq!(next.rendered.as_deref(), Some(replacement.as_str()));
        // Menus retain the text they displayed even if a stream updates the card.
        assert_eq!(shown.raw.as_ref(), first);
        assert_eq!(shown.plain.as_ref(), format!("{prefix}甲"));
        cache.sync([(Service::Google, "")]);
        assert!(cache.get(Service::Google).unwrap().plain.is_empty());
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
                        proptest::prop_assert_eq!(result.plain.as_ref(), plain.as_str());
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
