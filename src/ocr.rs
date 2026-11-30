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
        let mut out_lines = Vec::with_capacity(lines.Size()? as usize);
        for line in lines {
            let text = clean_cjk_spaces(&line.Text()?.to_string());
            if !text.is_empty() {
                out_lines.push(text);
            }
        }
        Ok(out_lines.join("\n"))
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
/// Strip spaces adjacent to CJK/fullwidth characters while preserving spaces
/// between Latin/ASCII words.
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
                (Some(p), Some(n)) => is_cjk_or_fullwidth(p) || is_cjk_or_fullwidth(n),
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
            "使用Rust开发Windows应用"
        );
        assert_eq!(clean_cjk_spaces("Open AI 翻 译 测 试"), "Open AI翻译测试");
    }
}
