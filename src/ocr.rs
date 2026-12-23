//! Offline OCR through the Windows Media OCR engine (WinRT).

use image::RgbaImage;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;

#[allow(dead_code)]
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

pub fn recognize(image: &RgbaImage) -> std::result::Result<String, String> {
    recognize_with_language(image, None)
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
            if let Ok(words) = line.Words() {
                for word in words {
                    let Ok(rect) = word.BoundingRect() else {
                        continue;
                    };
                    let right = rect.X + rect.Width;
                    let bottom = rect.Y + rect.Height;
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
                .filter(|(_, _, far_x, far_y)| far_x.is_finite() && far_y.is_finite())
                .map(|(x, y, far_x, far_y)| (x, y, (far_x - x).max(1.0), (far_y - y).max(1.0)))
                .unwrap_or((0.0, index * 35.0, 10.0, 20.0));
            boxes.push(OcrLineBox {
                text,
                x,
                y,
                width,
                height,
            });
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

pub(crate) fn join_ocr_lines(lines: &[OcrLineBox]) -> String {
    let mut lines: Vec<&OcrLineBox> = lines
        .iter()
        .filter(|line| !line.text.trim().is_empty())
        .collect();
    lines.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    if lines.is_empty() {
        return String::new();
    }
    let mut horizontal: Vec<&OcrLineBox> = lines.clone();
    horizontal.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    let mut column_split = None;
    for pair in horizontal.windows(2) {
        let gap = pair[1].x - (pair[0].x + pair[0].width);
        if gap < line_height_hint(&horizontal) * 2.5 {
            continue;
        }
        let split = (pair[0].x + pair[0].width + pair[1].x) / 2.0;
        let left: Vec<_> = lines
            .iter()
            .copied()
            .filter(|line| line.x + line.width <= split)
            .collect();
        let right: Vec<_> = lines
            .iter()
            .copied()
            .filter(|line| line.x >= split)
            .collect();
        if left.len() >= 2 && right.len() >= 2 {
            column_split = Some((left, right));
            break;
        }
    }
    if let Some((left, right)) = column_split {
        let left: Vec<_> = left.iter().map(|line| (**line).clone()).collect();
        let right: Vec<_> = right.iter().map(|line| (**line).clone()).collect();
        return format!("{}\n\n{}", join_ocr_lines(&left), join_ocr_lines(&right));
    }
    let mut visual_lines: Vec<Vec<&OcrLineBox>> = Vec::new();
    for line in lines {
        let center = line.y + line.height / 2.0;
        if let Some(group) = visual_lines.iter_mut().find(|group| {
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
            group.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
        } else {
            visual_lines.push(vec![line]);
        }
    }
    visual_lines.sort_by(|a, b| {
        let ay = a.iter().map(|line| line.y).fold(f32::MAX, f32::min);
        let by = b.iter().map(|line| line.y).fold(f32::MAX, f32::min);
        ay.partial_cmp(&by).unwrap_or(std::cmp::Ordering::Equal)
    });
    let lines: Vec<&OcrLineBox> = visual_lines.into_iter().flatten().collect();
    let mut heights: Vec<f32> = lines.iter().map(|line| line.height.max(1.0)).collect();
    heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let line_h = heights[heights.len() / 2];
    let mut lefts: Vec<f32> = lines.iter().map(|line| line.x).collect();
    lefts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let block_left = lefts[lefts.len() / 2];
    let block_right = lines
        .iter()
        .map(|line| line.x + line.width)
        .fold(0.0, f32::max);
    let block_width = (block_right - block_left).max(line_h);
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.text.trim();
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
        let code = looks_like_code(text, indented)
            || looks_like_code(prev_text, prev.x > block_left + line_h * 0.75);
        let short = prev.width < block_width * 0.62 && prev.x + prev.width < block_right - line_h;
        let early_end =
            ends_sentence(prev_text) && prev.x + prev.width < block_right - line_h * 1.25;
        let hyphen = hyphen_break(prev_text, text);
        let same_visual_line =
            (prev.y - line.y).abs() < prev.height.min(line.height).max(1.0) * 0.45;
        if same_visual_line {
            join_fragment(&mut out, text);
        } else if gap >= line_h * 0.85 {
            out.push_str("\n\n");
            out.push_str(text);
        } else if gap <= line_h * 0.65
            && !is_list_item(text)
            && !indented
            && !code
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

fn looks_like_code(text: &str, indented: bool) -> bool {
    let trimmed = text.trim_start();
    indented && (trimmed.contains('{') || trimmed.contains("=>") || trimmed.contains("();"))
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
