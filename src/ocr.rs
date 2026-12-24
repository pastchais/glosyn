//! Offline OCR through the Windows Media OCR engine (WinRT).

use image::RgbaImage;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;

pub fn available_languages() -> Vec<(String, String)> {
    OcrEngine::AvailableRecognizerLanguages()
        .ok()
        .and_then(|languages| {
            (0..languages.Size().ok()?)
                .map(|index| {
                    let language = languages.GetAt(index).ok()?;
                    Some((
                        language.LanguageTag().ok()?.to_string(),
                        language.DisplayName().ok()?.to_string(),
                    ))
                })
                .collect::<Option<Vec<_>>>()
        })
        .unwrap_or_default()
}

fn engine(language_tag: Option<&str>) -> std::result::Result<OcrEngine, String> {
    let available = OcrEngine::AvailableRecognizerLanguages()
        .map_err(|error| format!("无法枚举系统 OCR 语言包：{error}"))?;
    if let Some(tag) = language_tag.filter(|tag| !tag.trim().is_empty() && *tag != "auto") {
        let language = Language::CreateLanguage(&HSTRING::from(tag))
            .map_err(|error| format!("无法选择 OCR 语言 {tag}：{error}"))?;
        return OcrEngine::TryCreateFromLanguage(&language)
            .map_err(|_| format!("未安装 OCR 语言包 {tag}。"));
    }
    if let Ok(profile) = OcrEngine::TryCreateFromUserProfileLanguages() {
        let mut zh_hans = false;
        let mut english = false;
        for index in 0..available.Size().unwrap_or_default() {
            if let Ok(language) = available.GetAt(index)
                && let Ok(tag) = language.LanguageTag()
            {
                let tag = tag.to_string().to_ascii_lowercase();
                zh_hans |= tag.starts_with("zh-hans");
                english |= tag.starts_with("en-");
            }
        }
        if zh_hans && english {
            return OcrEngine::TryCreateFromLanguage(
                &Language::CreateLanguage(&HSTRING::from("zh-Hans"))
                    .map_err(|error| error.to_string())?,
            )
            .or(Ok(profile));
        }
        return Ok(profile);
    }
    for index in 0..available.Size().unwrap_or_default() {
        let Ok(language) = available.GetAt(index) else {
            continue;
        };
        if language
            .LanguageTag()
            .is_ok_and(|tag| tag.to_string().to_ascii_lowercase().starts_with("zh-hans"))
            && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&language)
        {
            return Ok(engine);
        }
    }
    let mut errors = Vec::new();
    for index in 0..available.Size().unwrap_or_default() {
        let Ok(language) = available.GetAt(index) else {
            continue;
        };
        match OcrEngine::TryCreateFromLanguage(&language) {
            Ok(engine) => return Ok(engine),
            Err(error) => errors.push(error.to_string()),
        }
    }
    Err(if errors.is_empty() {
        "未安装可用的 Windows OCR 语言包。".into()
    } else {
        format!("无法启动 Windows OCR 语言引擎：{}", errors.join(" / "))
    })
}

pub fn recognize_with_language(
    image: &RgbaImage,
    language_tag: Option<&str>,
) -> std::result::Result<String, String> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return Err("截图区域为空".to_owned());
    }

    // OCR runs on a fresh worker thread for every capture. COM apartment
    // initialization is per-thread, so it must happen here rather than once
    // in whichever thread happened to run first.
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if init.0 < 0 && init != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        return Err(format!(
            "OCR 线程 COM 初始化失败（0x{:08X}）",
            init.0 as u32
        ));
    }
    struct ComUninit(bool);
    impl Drop for ComUninit {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = ComUninit(init.is_ok());

    let run = || -> std::result::Result<String, String> {
        let engine = engine(language_tag)?;
        let max_dimension = OcrEngine::MaxImageDimension()
            .map_err(|error| format!("无法读取 OCR 图片尺寸限制：{error}"))?;
        if max_dimension == 0 {
            return Err("系统 OCR 返回了无效的图片尺寸上限。".into());
        }
        let resized;
        let image = if image.width() > max_dimension || image.height() > max_dimension {
            let scale = (max_dimension as f64 / image.width() as f64)
                .min(max_dimension as f64 / image.height() as f64);
            let width = (image.width() as f64 * scale).round().max(1.0) as u32;
            let height = (image.height() as f64 * scale).round().max(1.0) as u32;
            resized = image::imageops::resize(
                image,
                width,
                height,
                image::imageops::FilterType::Triangle,
            );
            &resized
        } else {
            image
        };
        let writer = DataWriter::new().map_err(|error| error.to_string())?;
        writer
            .WriteBytes(image.as_raw())
            .map_err(|error| error.to_string())?;
        let buffer = writer.DetachBuffer().map_err(|error| error.to_string())?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Rgba8,
            image.width() as i32,
            image.height() as i32,
        )
        .map_err(|error| error.to_string())?;
        let result = engine
            .RecognizeAsync(&bitmap)
            .map_err(|error| error.to_string())?
            .get()
            .map_err(|error| error.to_string())?;
        let lines = result.Lines().map_err(|error| error.to_string())?;
        let mut boxes =
            Vec::with_capacity(lines.Size().map_err(|error| error.to_string())? as usize);
        for line in lines {
            let text =
                clean_cjk_spaces(&line.Text().map_err(|error| error.to_string())?.to_string());
            if text.is_empty() {
                continue;
            }
            let mut bounds: Option<(f32, f32, f32, f32)> = None;
            let mut word_boxes = Vec::new();
            let mut word_count = None;
            if let Ok(words) = line.Words() {
                word_count = words.Size().ok();
                for word in words {
                    let Ok(rect) = word.BoundingRect() else {
                        continue;
                    };
                    let right = rect.X + rect.Width;
                    let bottom = rect.Y + rect.Height;
                    if !right.is_finite()
                        || !bottom.is_finite()
                        || rect.Width <= 0.0
                        || rect.Height <= 0.0
                    {
                        continue;
                    }
                    if let Ok(value) = word.Text() {
                        word_boxes.push(OcrLineBox {
                            text: clean_cjk_spaces(&value.to_string()),
                            x: rect.X,
                            y: rect.Y,
                            width: rect.Width,
                            height: rect.Height,
                        });
                    }
                    bounds = Some(match bounds {
                        Some((x, y, far_x, far_y)) => (
                            x.min(rect.X),
                            y.min(rect.Y),
                            far_x.max(right),
                            far_y.max(bottom),
                        ),
                        None => (rect.X, rect.Y, right, bottom),
                    });
                }
            }
            let index = boxes.len() as f32;
            let (x, y, width, height) = bounds
                .map(|(x, y, far_x, far_y)| (x, y, (far_x - x).max(1.0), (far_y - y).max(1.0)))
                .unwrap_or((0.0, index * 35.0, 10.0, 20.0));
            let row = OcrLineBox {
                text,
                x,
                y,
                width,
                height,
            };
            if word_count == Some(word_boxes.len() as u32)
                && let Some(cells) = split_ocr_row(&row, &word_boxes)
            {
                boxes.extend(cells);
            } else {
                boxes.push(row);
            }
        }
        Ok(join_ocr_lines(&boxes))
    };

    match run() {
        Ok(text) => {
            let text = text.trim().to_owned();
            if text.is_empty() {
                Err("未识别到文字，请重新框选。".to_owned())
            } else {
                Ok(text)
            }
        }
        Err(err) => Err(format!("系统 OCR 识别失败：{err}")),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OcrLineBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

fn split_ocr_row(row: &OcrLineBox, words: &[OcrLineBox]) -> Option<Vec<OcrLineBox>> {
    let same_cell =
        |left: &OcrLineBox, right: &OcrLineBox| right.x - left.x - left.width < row.height * 2.0;
    if words.windows(2).all(|pair| same_cell(&pair[0], &pair[1]))
        || words.windows(2).any(|pair| pair[1].x < pair[0].x)
    {
        return None;
    }
    let mut cells = Vec::new();
    let mut remaining = row.text.as_str();
    for group in words.chunk_by(same_cell) {
        let start = remaining;
        let mut right = group[0].x;
        for word in group {
            if word.text.is_empty() {
                return None;
            }
            remaining = remaining.strip_prefix(&word.text)?.trim_start();
            right = right.max(word.x + word.width);
        }
        cells.push(OcrLineBox {
            text: start[..start.len() - remaining.len()].trim_end().to_owned(),
            x: group[0].x,
            y: row.y,
            width: right - group[0].x,
            height: row.height,
        });
    }
    remaining.is_empty().then_some(cells)
}

pub(crate) fn join_ocr_lines(lines: &[OcrLineBox]) -> String {
    let mut lines: Vec<&OcrLineBox> = lines
        .iter()
        .filter(|line| !line.text.trim().is_empty())
        .collect();
    lines.sort_by(|left, right| {
        left.y
            .total_cmp(&right.y)
            .then_with(|| left.x.total_cmp(&right.x))
    });
    if lines.is_empty() {
        return String::new();
    }
    let line_h = line_height_hint(&lines);
    let mut visual_lines: Vec<Vec<&OcrLineBox>> = Vec::new();
    for line in lines {
        let center = line.y + line.height / 2.0;
        if let Some(group) = visual_lines.iter_mut().find(|group| {
            if group.iter().any(|item| {
                (item.x + item.width).min(line.x + line.width) - item.x.max(line.x) > line_h * 0.25
            }) {
                return false;
            }
            let top = group.iter().map(|item| item.y).fold(f32::MAX, f32::min);
            let bottom = group
                .iter()
                .map(|item| item.y + item.height)
                .fold(f32::MIN, f32::max);
            let overlap = (bottom.min(line.y + line.height) - top.max(line.y)).max(0.0);
            overlap >= line.height.min(bottom - top).max(1.0) * 0.45
                || (center - (top + bottom) / 2.0).abs()
                    <= line.height.min(bottom - top).max(1.0) * 0.35
        }) {
            group.push(line);
        } else {
            visual_lines.push(vec![line]);
        }
    }
    for row in &mut visual_lines {
        row.sort_by(|left, right| left.x.total_cmp(&right.x));
    }

    let mut sections = Vec::new();
    let mut pending = Vec::new();
    for rows in visual_lines.chunk_by(|first, second| aligned_cells(first, second, line_h)) {
        if rows.len() < 2 || (rows[0].len() == 2 && !has_compact_column(rows)) {
            pending.extend(rows.iter().flatten().copied());
            continue;
        }
        if !pending.is_empty() {
            sections.push(join_text_columns(&pending));
            pending.clear();
        }
        sections.push(markdown_table(rows));
    }
    if !pending.is_empty() {
        sections.push(join_text_columns(&pending));
    }
    sections.join("\n\n")
}

fn aligned_cells(first: &[&OcrLineBox], second: &[&OcrLineBox], height: f32) -> bool {
    let separated = |row: &[&OcrLineBox]| {
        row.windows(2)
            .all(|pair| pair[1].x - pair[0].x - pair[0].width >= height * 1.25)
    };
    first.len() >= 2
        && first.len() == second.len()
        && second[0].y - first[0].y <= height * 2.5
        && separated(first)
        && separated(second)
        && first.iter().zip(second).all(|(upper, lower)| {
            let tolerance = height * 0.65;
            (upper.x - lower.x).abs() <= tolerance
                || (upper.x + upper.width - lower.x - lower.width).abs() <= tolerance
        })
}

fn has_compact_column(rows: &[Vec<&OcrLineBox>]) -> bool {
    (0..rows[0].len()).any(|column| {
        rows.iter().all(|row| {
            let text = row[column].text.trim();
            let units = text
                .chars()
                .map(|ch| if is_cjk_or_fullwidth(ch) { 2 } else { 1 })
                .sum::<usize>();
            units <= 16
                && row[column].width <= row[column].height * 7.0
                && text.split_whitespace().count() <= 2
                && !ends_sentence(text)
        })
    })
}

fn markdown_table(rows: &[Vec<&OcrLineBox>]) -> String {
    let mut table = String::new();
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            table.push('\n');
        }
        table.push('|');
        for cell in row {
            table.push(' ');
            table.push_str(&cell.text.trim().replace('|', "\\|"));
            table.push_str(" |");
        }
        if index == 0 {
            table.push_str("\n|");
            table.push_str(&" --- |".repeat(row.len()));
        }
    }
    table
}

fn join_text_columns(lines: &[&OcrLineBox]) -> String {
    let line_h = line_height_hint(lines);
    let mut horizontal = lines.to_vec();
    horizontal.sort_by(|left, right| left.x.total_cmp(&right.x));
    let mut right_edge = f32::MIN;
    for (index, line) in horizontal.iter().enumerate() {
        if index >= 2 && lines.len() - index >= 2 && line.x - right_edge >= line_h * 2.5 {
            let (left, right): (Vec<_>, Vec<_>) =
                lines.iter().copied().partition(|item| item.x < line.x);
            return format!(
                "{}\n\n{}",
                join_text_columns(&left),
                join_text_columns(&right)
            );
        }
        right_edge = right_edge.max(line.x + line.width);
    }
    lines
        .chunk_by(|prev, next| next.y - (prev.y + prev.height) < line_h * 0.85)
        .map(|block| join_text_block(block, line_h))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn join_text_block(lines: &[&OcrLineBox], line_h: f32) -> String {
    let mut lefts: Vec<f32> = lines.iter().map(|line| line.x).collect();
    lefts.sort_by(f32::total_cmp);
    let indentation = code_indentation(lines, lefts[0], line_h);
    let block_left = lefts[lefts.len() / 2];
    let block_right = lines
        .iter()
        .map(|line| line.x + line.width)
        .fold(0.0, f32::max);
    let block_width = (block_right - block_left).max(line_h);
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        if index > 0 {
            let prev = lines[index - 1];
            if (prev.y - line.y).abs() < prev.height.min(line.height).max(1.0) * 0.45
                && line.x >= prev.x + prev.width - line_h * 0.25
            {
                join_fragment(&mut out, text);
                continue;
            }
        }
        if let Some((step, spaces)) = indentation {
            if index > 0 {
                out.push('\n');
            }
            let depth = ((line.x - lefts[0]) / step).round().min(32.0) as usize;
            out.extend(std::iter::repeat_n(' ', depth * spaces));
            out.push_str(text);
            continue;
        }
        if index == 0 {
            out.push_str(text);
            continue;
        }
        let prev = lines[index - 1];
        let gap = line.y - (prev.y + prev.height);
        let prev_text = prev.text.trim_end();
        let hanging_continuation =
            is_bullet_continuation(prev.text.trim(), text, block_left, line.x, line_h);
        let indented = line.x > block_left + line_h * 0.75 && !hanging_continuation;
        let short = prev.width < block_width * 0.62 && prev.x + prev.width < block_right - line_h;
        let early_end =
            ends_sentence(prev_text) && prev.x + prev.width < block_right - line_h * 1.25;
        let hyphen = hyphen_break(prev_text, text);
        if gap <= line_h * 0.65
            && !is_list_item(text)
            && !indented
            && !early_end
            && (!short || hyphen || hanging_continuation)
        {
            join_fragment(&mut out, text);
        } else {
            out.push('\n');
            out.push_str(text);
        }
    }
    out
}

fn line_height_hint(lines: &[&OcrLineBox]) -> f32 {
    let mut heights: Vec<f32> = lines.iter().map(|line| line.height.max(1.0)).collect();
    heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    heights[heights.len() / 2]
}

fn code_indentation(lines: &[&OcrLineBox], left: f32, height: f32) -> Option<(f32, usize)> {
    let syntax_lines = lines
        .iter()
        .filter(|line| {
            let text = line.text.trim();
            text.contains(['{', '}'])
                || text.ends_with(';')
                || text.contains("=>")
                || text.contains("::")
                || ["fn ", "def ", "let ", "const ", "if ", "return ", "import "]
                    .iter()
                    .any(|keyword| text.starts_with(keyword))
        })
        .count();
    if lines.len() < 2 || syntax_lines == 0 {
        return None;
    }
    let mut widths: Vec<_> = lines
        .iter()
        .map(|line| line.width / line.text.trim().chars().count() as f32)
        .collect();
    widths.sort_by(f32::total_cmp);
    let char_width = widths[widths.len() / 2].clamp(height * 0.35, height * 0.65);
    let step = lines
        .iter()
        .map(|line| line.x - left)
        .filter(|offset| *offset >= char_width * 1.25)
        .min_by(f32::total_cmp);
    if syntax_lines < 2 && (step.is_none() || lines.len() > 3) {
        return None;
    }
    let spaces = if step.is_some_and(|offset| offset < 3.0 * char_width) {
        2
    } else {
        4
    };
    Some((char_width * spaces as f32, spaces))
}

fn is_list_item(text: &str) -> bool {
    let trimmed = text.trim_start();
    if let Some(marker) = trimmed.chars().next()
        && matches!(
            marker,
            '-' | '*' | '•' | '·' | '●' | '○' | '■' | '▶' | '–' | '—'
        )
    {
        return trimmed[marker.len_utf8()..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
    }
    let Some(digit_end) = trimmed
        .char_indices()
        .find(|(_, ch)| !ch.is_ascii_digit())
        .map(|(index, _)| index)
    else {
        return false;
    };
    if digit_end == 0 {
        return false;
    }
    let Some(marker) = trimmed[digit_end..].chars().next() else {
        return false;
    };
    matches!(marker, '.' | ')' | '、' | '．')
        && trimmed[digit_end + marker.len_utf8()..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
}

fn is_bullet_continuation(
    previous: &str,
    current: &str,
    block_left: f32,
    x: f32,
    line_height: f32,
) -> bool {
    is_list_item(previous)
        && !is_list_item(current)
        && x > block_left + line_height * 0.5
        && x < block_left + line_height * 2.5
}

fn ends_sentence(text: &str) -> bool {
    let trimmed = text
        .trim_end()
        .trim_end_matches(['"', '\'', '”', '’', ')', '）', ']', '】']);
    matches!(
        trimmed.chars().last(),
        Some('.' | '。' | '!' | '！' | '?' | '？' | '…')
    )
}

fn hyphen_break(prev: &str, next: &str) -> bool {
    prev.ends_with('-')
        && prev.chars().rev().nth(1).is_some_and(char::is_alphabetic)
        && next.starts_with(char::is_alphabetic)
}

fn join_fragment(out: &mut String, next: &str) {
    let next = next.trim_start();
    if next.is_empty() {
        return;
    }
    if hyphen_break(out, next) {
        out.pop();
        out.push_str(next);
        return;
    }
    let left = out.chars().last();
    let right = next.chars().next();
    let cjk = left.is_some_and(is_cjk_or_fullwidth) && right.is_some_and(is_cjk_or_fullwidth);
    if !cjk
        && left.is_some_and(|ch| !ch.is_whitespace())
        && right.is_some_and(|ch| !ch.is_whitespace())
    {
        out.push(' ');
    }
    out.push_str(next);
}

fn is_cjk_or_fullwidth(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F // CJK symbols and punctuation
        | 0x3040..=0x30FF // Hiragana & Katakana
        | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xAC00..=0xD7AF // Hangul Syllables
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x20000..=0x323AF // CJK Extensions B-F and compatibility supplement
        | 0x201C..=0x201D // Curly double quotes
        | 0x2018..=0x2019 // Curly single quotes
        | 0x2014 // Em dash
        | 0x2026 // Ellipsis
        | 0x00B7 // Middle dot
        | 0xFF00..=0xFFEF // Fullwidth forms
    )
}

/// Windows Media OCR inserts spaces between individual CJK characters.
/// Strip OCR spacing within CJK runs while retaining boundaries with Latin text.
pub(crate) fn clean_cjk_spaces(line: &str) -> String {
    let chars: Vec<char> = line.trim().chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' {
            let prev = out.chars().last();
            let mut next_idx = i + 1;
            while next_idx < chars.len() && (chars[next_idx] == ' ' || chars[next_idx] == '\t') {
                next_idx += 1;
            }
            let next = chars.get(next_idx).copied();
            let drop_space = match (prev, next) {
                (Some(p), Some(n)) => is_cjk_or_fullwidth(p) && is_cjk_or_fullwidth(n),
                _ => true,
            };
            if !drop_space {
                out.push(' ');
            }
            i = next_idx;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_spaces_between_cjk_and_keeps_latin_spaces() {
        assert_eq!(clean_cjk_spaces("你 好 世 界 ！"), "你好世界！");
        assert_eq!(clean_cjk_spaces("hello   world"), "hello world");
        assert_eq!(
            clean_cjk_spaces("使 用 Rust 开 发 Windows 应 用"),
            "使用 Rust 开发 Windows 应用"
        );
        assert_eq!(clean_cjk_spaces("Open AI 翻 译 测 试"), "Open AI 翻译测试");
    }

    fn line(text: &str, x: f32, y: f32, width: f32) -> OcrLineBox {
        OcrLineBox {
            text: text.into(),
            x,
            y,
            width,
            height: 18.0,
        }
    }

    #[test]
    fn rejoins_wrapped_paragraphs_lists_and_hyphens() {
        let wrapped = join_ocr_lines(&[
            line("The quick brown fox jumps", 0.0, 0.0, 220.0),
            line("over the lazy dog.", 0.0, 20.0, 180.0),
        ]);
        assert_eq!(wrapped, "The quick brown fox jumps over the lazy dog.");

        let hyphen = join_ocr_lines(&[
            line("A wrapped trans-", 0.0, 0.0, 220.0),
            line("lation keeps flowing", 0.0, 20.0, 200.0),
        ]);
        assert_eq!(hyphen, "A wrapped translation keeps flowing");

        let cjk = join_ocr_lines(&[
            line("这是一段被", 0.0, 0.0, 160.0),
            line("折行的中文", 0.0, 20.0, 160.0),
        ]);
        assert_eq!(cjk, "这是一段被折行的中文");

        let paragraphs = join_ocr_lines(&[
            line("第一段到此结束。", 0.0, 0.0, 180.0),
            line("第二段另起一行。", 0.0, 48.0, 180.0),
        ]);
        assert_eq!(paragraphs, "第一段到此结束。\n\n第二段另起一行。");

        let list = join_ocr_lines(&[
            line("- alpha item", 0.0, 0.0, 180.0),
            line("- beta item", 0.0, 20.0, 180.0),
            line("1. numbered", 0.0, 40.0, 180.0),
        ]);
        assert_eq!(list, "- alpha item\n- beta item\n1. numbered");

        let heading = join_ocr_lines(&[
            line("Title", 0.0, 0.0, 40.0),
            line(
                "The following sentence is long enough to wrap.",
                0.0,
                20.0,
                240.0,
            ),
        ]);
        assert_eq!(
            heading,
            "Title\nThe following sentence is long enough to wrap."
        );
    }

    #[test]
    fn winrt_word_gaps_split_only_complete_rows_into_cells() {
        let header = line("Full Name Score", 0.0, 0.0, 195.0);
        let words = [
            line("Full", 0.0, 0.0, 36.0),
            line("Name", 45.0, 0.0, 36.0),
            line("Score", 150.0, 0.0, 45.0),
        ];
        let mut cells = split_ocr_row(&header, &words).unwrap();
        assert_eq!(cells[0], line("Full Name", 0.0, 0.0, 81.0));
        cells.extend(
            split_ocr_row(
                &line("李白 100", 0.0, 22.0, 177.0),
                &[
                    line("李", 0.0, 22.0, 18.0),
                    line("白", 19.0, 22.0, 18.0),
                    line("100", 150.0, 22.0, 27.0),
                ],
            )
            .unwrap(),
        );
        assert_eq!(
            join_ocr_lines(&cells),
            "| Full Name | Score |\n| --- | --- |\n| 李白 | 100 |"
        );
        assert!(split_ocr_row(&header, &[words[0].clone(), words[2].clone()]).is_none());
        assert!(split_ocr_row(&cells[0], &words[..2]).is_none());
    }

    #[test]
    fn aligned_rows_become_markdown_tables_and_escape_pipes() {
        let text = join_ocr_lines(&[
            line("Results", 10.0, 0.0, 70.0),
            line("Name", 10.0, 24.0, 36.0),
            line("Score", 130.0, 26.0, 45.0),
            line("Group", 230.0, 24.0, 45.0),
            line("3", 166.0, 48.0, 9.0),
            line("A|B", 231.0, 47.0, 27.0),
            line("Sam", 9.0, 46.0, 27.0),
            line("Lee", 12.0, 70.0, 27.0),
            line("90", 157.0, 70.0, 18.0),
            line("C", 230.0, 70.0, 9.0),
            line("End", 10.0, 94.0, 27.0),
        ]);
        assert_eq!(
            text,
            "Results\n\n| Name | Score | Group |\n| --- | --- | --- |\n| Sam | 3 | A\\|B |\n| Lee | 90 | C |\n\nEnd"
        );
        let pair = join_ocr_lines(&[
            line("Metric", 0.0, 0.0, 60.0),
            line("Value", 110.0, 0.0, 50.0),
            line("Speed", 0.0, 22.0, 50.0),
            line("15", 110.0, 22.0, 20.0),
        ]);
        assert_eq!(pair, "| Metric | Value |\n| --- | --- |\n| Speed | 15 |");
    }

    #[test]
    fn code_preserves_nested_indentation_and_independent_lines() {
        let rust = join_ocr_lines(&[
            line("fn main() {", 12.0, 0.0, 99.0),
            line("let value = 1;", 48.0, 20.0, 126.0),
            line("if value > 0 {", 47.0, 40.0, 126.0),
            line("return;", 84.0, 60.0, 63.0),
            line("}", 48.0, 80.0, 9.0),
            line("}", 12.0, 100.0, 9.0),
        ]);
        assert_eq!(
            rust,
            "fn main() {\n    let value = 1;\n    if value > 0 {\n        return;\n    }\n}"
        );
        let python = join_ocr_lines(&[
            line("def greet():", 20.0, 0.0, 108.0),
            line("say_hello()", 38.0, 20.0, 99.0),
            line("return 1", 38.0, 40.0, 72.0),
        ]);
        assert_eq!(python, "def greet():\n  say_hello()\n  return 1");
        let flat = join_ocr_lines(&[
            line("import os", 20.0, 0.0, 81.0),
            line("import sys", 20.0, 20.0, 90.0),
        ]);
        assert_eq!(flat, "import os\nimport sys");
        let deep = join_ocr_lines(&[
            line("fn main() {", 12.0, 0.0, 99.0),
            line("return;", 84.0, 20.0, 63.0),
            line("}", 12.0, 40.0, 9.0),
        ]);
        assert_eq!(deep, "fn main() {\n        return;\n}");
    }

    #[test]
    fn aligned_prose_columns_keep_column_reading_order() {
        let columns = join_ocr_lines(&[
            line("This paragraph wraps", 0.0, 0.0, 180.0),
            line("另一栏中的内容也需要", 260.0, 0.0, 180.0),
            line("across multiple lines.", 0.0, 20.0, 198.0),
            line("按正常阅读顺序连接。", 260.0, 20.0, 180.0),
        ]);
        assert_eq!(
            columns,
            "This paragraph wraps across multiple lines.\n\n另一栏中的内容也需要按正常阅读顺序连接。"
        );
    }

    #[test]
    fn same_visual_line_sorts_left_to_right_and_columns_stay_separate() {
        let skewed =
            join_ocr_lines(&[line("right", 80.0, 3.0, 45.0), line("left", 0.0, 0.0, 35.0)]);
        assert_eq!(skewed, "left right");

        let columns = join_ocr_lines(&[
            line("left column first", 0.0, 0.0, 145.0),
            line("left column second", 0.0, 20.0, 150.0),
            line("right column first", 260.0, 0.0, 155.0),
            line("right column second", 260.0, 20.0, 160.0),
        ]);
        assert_eq!(
            columns,
            "left column first left column second\n\nright column first right column second"
        );
    }

    #[test]
    fn list_markers_require_whitespace_and_unicode_hyphenation_is_supported() {
        for text in ["3.14", "-5°C", "--hidden"] {
            assert!(!is_list_item(text));
        }
        for text in ["- item", "* item", "1. item", "2) item"] {
            assert!(is_list_item(text));
        }
        assert_eq!(
            join_ocr_lines(&[
                line("Über-", 0.0, 0.0, 50.0),
                line("morgen", 0.0, 20.0, 60.0)
            ]),
            "Übermorgen"
        );
        for ch in ['“', '”', '‘', '’', '—', '…', '·', '𠀀'] {
            assert!(is_cjk_or_fullwidth(ch));
        }
        assert_eq!(
            join_ocr_lines(&[
                line("- A bullet item", 0.0, 0.0, 90.0),
                line("wrapped continuation", 24.0, 20.0, 100.0),
            ]),
            "- A bullet item wrapped continuation"
        );
    }
}
