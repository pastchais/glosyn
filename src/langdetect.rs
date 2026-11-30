fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF |
        0x20000..=0x2A6DF | 0x2A700..=0x2B73F | 0x2B740..=0x2B81F |
        0x2B820..=0x2CEAF | 0x2CEB0..=0x2EBEF | 0x30000..=0x3134F)
}

fn is_kana(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF)
}

fn is_cyrillic(c: char) -> bool {
    matches!(c as u32, 0x0400..=0x04FF | 0x0500..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F)
}

fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

fn is_thai(c: char) -> bool {
    matches!(c as u32, 0x0E00..=0x0E7F)
}

fn is_hebrew(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x05FF | 0xFB1D..=0xFB4F)
}

fn is_greek(c: char) -> bool {
    matches!(c as u32, 0x0370..=0x03FF | 0x1F00..=0x1FFF)
}

fn is_latin(c: char) -> bool {
    matches!(c as u32,
        0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x00FF |
        0x0100..=0x017F | 0x0180..=0x024F | 0x1E00..=0x1EFF |
        0x2C60..=0x2C7F | 0xA720..=0xA7FF)
}

/// Lightweight script-based language detection, good enough to choose a
/// sensible default translation direction.
pub fn detect(text: &str) -> String {
    let mut zh = 0usize;
    let mut kana = 0usize;
    let mut ko = 0usize;
    let mut ru = 0usize;
    let mut ar = 0usize;
    let mut th = 0usize;
    let mut he = 0usize;
    let mut el = 0usize;
    let mut latin = 0usize;

    for c in text.chars() {
        if is_kana(c) {
            kana += 1;
        } else if is_han(c) {
            zh += 1;
        } else if is_hangul(c) {
            ko += 1;
        } else if is_cyrillic(c) {
            ru += 1;
        } else if is_arabic(c) {
            ar += 1;
        } else if is_thai(c) {
            th += 1;
        } else if is_hebrew(c) {
            he += 1;
        } else if is_greek(c) {
            el += 1;
        } else if is_latin(c) {
            latin += 1;
        }
    }

    if kana > 0 {
        return "ja".into();
    }
    let counts = [
        ("zh", zh),
        ("ko", ko),
        ("ru", ru),
        ("ar", ar),
        ("th", th),
        ("he", he),
        ("el", el),
    ];
    let mut best = ("unknown", 0usize);
    for (name, count) in counts {
        if count > best.1 {
            best = (name, count);
        }
    }
    if best.1 > 0 {
        return best.0.into();
    }
    if latin > 0 {
        return "latin".into();
    }
    "unknown".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_scripts() {
        assert_eq!(detect("你好世界"), "zh");
        assert_eq!(detect("こんにちは"), "ja");
        assert_eq!(detect("hello"), "latin");
        assert_eq!(detect("안녕하세요"), "ko");
    }
}
