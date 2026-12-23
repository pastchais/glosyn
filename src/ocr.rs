//! Offline OCR through the Windows Media OCR engine (WinRT).

use image::RgbaImage;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;

fn engine() -> windows::core::Result<OcrEngine> {
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }
    for tag in ["zh-Hans", "en-US"] {
        let language = Language::CreateLanguage(&HSTRING::from(tag))?;
        if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&language) {
            return Ok(engine);
        }
    }
    OcrEngine::TryCreateFromUserProfileLanguages()
}

pub fn recognize(image: &RgbaImage) -> std::result::Result<String, String> {
    let width = image.width() as i32;
    let height = image.height() as i32;
    if width <= 0 || height <= 0 {
        return Err("截图区域为空".to_owned());
    }
    let width = width as u32;
    let height = height as u32;

    // OCR runs on a fresh worker thread for every capture. COM apartment
    // initialization is per-thread, so it must happen here rather than once
    // in whichever thread happened to run first.
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if init.0 < 0 {
        return Err(format!(
            "OCR 线程 COM 初始化失败（0x{:08X}）",
            init.0 as u32
        ));
    }

    let run = || -> windows::core::Result<String> {
        let writer = DataWriter::new()?;
        writer.WriteBytes(image.as_raw())?;
        let buffer = writer.DetachBuffer()?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Rgba8,
            width as i32,
            height as i32,
        )?;
        let engine = engine()?;
        let result = engine.RecognizeAsync(&bitmap)?.get()?;
        let lines = result.Lines()?;
        let mut boxes = Vec::with_capacity(lines.Size()? as usize);
        for line in lines {
            let text = clean_cjk_spaces(&line.Text()?.to_string());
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

    let result = match run() {
        Ok(text) => {
            let text = text.trim().to_owned();
            if text.is_empty() {
                Err("未识别到文字，请重新框选。".to_owned())
            } else {
                Ok(text)
            }
        }
        Err(err) => Err(format!(
            "系统 OCR 不可用（请安装 Windows 语言 OCR 包）：{err}"
        )),
    };
    unsafe { CoUninitialize() };
    result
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
    let mut heights: Vec<f32> = lines.iter().map(|line| line.height.max(1.0)).collect();
    heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let line_h = heights[heights.len() / 2];
    let block_left = lines.iter().map(|line| line.x).fold(f32::MAX, f32::min);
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
        let indented = line.x > block_left + line_h * 0.75;
        let code = looks_like_code(text, indented)
            || looks_like_code(prev_text, prev.x > block_left + line_h * 0.75);
        let short = prev.width < block_width * 0.62 && prev.x + prev.width < block_right - line_h;
        let early_end =
            ends_sentence(prev_text) && prev.x + prev.width < block_right - line_h * 1.25;
        let hyphen = hyphen_break(prev_text, text);
        if gap >= line_h * 0.85 {
            out.push_str("\n\n");
            out.push_str(text);
        } else if gap <= line_h * 0.65
            && !is_list_item(text)
            && !indented
            && !code
            && !early_end
            && (!short || hyphen)
        {
            join_fragment(&mut out, text);
        } else {
            out.push('\n');
            out.push_str(text);
        }
    }
    out
}

fn looks_like_code(text: &str, indented: bool) -> bool {
    let trimmed = text.trim_start();
    indented && (trimmed.contains('{') || trimmed.contains("=>") || trimmed.contains("();"))
}

fn is_list_item(text: &str) -> bool {
    let trimmed = text.trim_start();
    if trimmed.starts_with(['-', '*', '•', '·', '●', '○', '■', '▶', '–', '—']) {
        return true;
    }
    let mut digits = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        return !digits.is_empty() && matches!(ch, '.' | ')' | '、' | '．');
    }
    false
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
        && prev
            .chars()
            .rev()
            .nth(1)
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        && next.starts_with(|ch: char| ch.is_ascii_lowercase())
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
}
