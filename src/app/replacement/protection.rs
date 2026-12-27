use crate::markdown_fence::Fence;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Variable,
    Format,
    Link,
    Code,
    Number,
}

pub(super) fn difference(source: &str, translation: &str) -> Option<String> {
    let mut changes = BTreeMap::new();
    collect(source, 1, &mut changes);
    collect(translation, -1, &mut changes);
    let ((kind, value), count) = changes
        .iter()
        .find(|(_, count)| **count > 0)
        .or_else(|| changes.iter().find(|(_, count)| **count < 0))?;
    let label = match kind {
        Kind::Variable => "变量",
        Kind::Format => "格式标记",
        Kind::Link => "链接",
        Kind::Code => "代码片段",
        Kind::Number => "数字",
    };
    let detail = if matches!(kind, Kind::Variable | Kind::Number) && value.chars().count() <= 24 {
        format!(" {value}")
    } else {
        String::new()
    };
    let change = if *count > 0 { "缺少" } else { "多出" };
    Some(format!(
        "格式保护：{change} {} 个{label}{detail}，请编辑后再替换或直接复制。",
        count.abs()
    ))
}

fn collect<'text>(text: &'text str, delta: i32, changes: &mut BTreeMap<(Kind, &'text str), i32>) {
    let mut lines = text.split_inclusive('\n');
    let mut offset = 0;
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        if let Some(fence) = Fence::open(line.trim_end_matches(['\r', '\n'])) {
            for body in lines.by_ref() {
                offset += body.len();
                if fence.closes(body.trim_end_matches(['\r', '\n'])) {
                    break;
                }
            }
            let code = text[start..offset].trim_end_matches(['\r', '\n']);
            *changes.entry((Kind::Code, code)).or_default() += delta;
            continue;
        }
        let mut destinations = crate::translate::source::markdown_link_marks(line)
            .into_iter()
            .filter(|range| line.as_bytes()[range.start] == b']')
            .peekable();
        let mut rest = line;
        while let Some(first) = rest.chars().next() {
            if first == ']' {
                let position = line.len() - rest.len();
                while destinations
                    .next_if(|range| range.start < position)
                    .is_some()
                {}
                if let Some(range) = destinations.next_if(|range| range.start == position) {
                    let link = &line[range];
                    *changes.entry((Kind::Link, link)).or_default() += delta;
                    rest = &rest[link.len()..];
                    continue;
                }
            }
            if let Some((kind, len)) = token(rest, first) {
                *changes.entry((kind, &rest[..len])).or_default() += delta;
                rest = &rest[len..];
            } else {
                rest = &rest[first.len_utf8()..];
            }
        }
    }
}

fn token(text: &str, first: char) -> Option<(Kind, usize)> {
    if text.starts_with("https://") || text.starts_with("http://") {
        let mut depth = 0usize;
        let end = text
            .find(|ch: char| match ch {
                '(' => {
                    depth += 1;
                    false
                }
                ')' if depth > 0 => {
                    depth -= 1;
                    false
                }
                _ => ch.is_whitespace() || "，。！？；<>\"'`)]）".contains(ch),
            })
            .unwrap_or(text.len());
        let url = text[..end].trim_end_matches(['.', ',', '!', '?', ';', ':']);
        return Some((Kind::Link, url.len()));
    }
    match first {
        '`' => {
            let width = text.bytes().take_while(|byte| *byte == b'`').count();
            let len = text[width..]
                .find(&text[..width])
                .map_or(width, |end| width * 2 + end);
            Some((Kind::Code, len))
        }
        '$' | '{' => {
            let braces = text.strip_prefix('$').unwrap_or(text);
            let (open, close) = if braces.starts_with("{{") {
                ("{{", "}}")
            } else {
                ("{", "}")
            };
            let name = braces.strip_prefix(open)?;
            let end = name
                .bytes()
                .take(256)
                .position(|byte| byte == b'}' || byte == b'{')?;
            if !name[end..].starts_with(close) {
                return None;
            }
            Some((Kind::Variable, text.len() - name.len() + end + close.len()))
        }
        '%' => {
            let spec = text[1..]
                .bytes()
                .take(32)
                .take_while(|byte| b"0123456789$+-.#hlzL*".contains(byte))
                .count();
            let end = 1 + spec;
            if text
                .as_bytes()
                .get(end)
                .is_some_and(|byte| b"diuoxXfFeEgGaAcsp%@".contains(byte))
            {
                return Some((Kind::Format, end + 1));
            }
            (spec > 0 && text[1..end].bytes().all(|byte| byte.is_ascii_digit()))
                .then_some((Kind::Format, end))
        }
        '<' => {
            let tag = text[1..].strip_prefix('/').unwrap_or(&text[1..]);
            if !tag.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
                return None;
            }
            let end = text.bytes().take(512).position(|byte| byte == b'>')?;
            Some((Kind::Format, end + 1))
        }
        '0'..='9' | '-' | '+' | '−' => {
            let bytes = text.as_bytes();
            let mut end = first.len_utf8();
            if !first.is_ascii_digit() && !bytes.get(end).is_some_and(u8::is_ascii_digit) {
                return None;
            }
            while end < bytes.len()
                && (bytes[end].is_ascii_digit()
                    || (b".,:/-".contains(&bytes[end])
                        && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)))
            {
                end += 1;
            }
            if bytes.get(end) == Some(&b'%') {
                end += 1;
            }
            Some((Kind::Number, end))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_links_protect_nested_addresses_without_leaking_destinations() {
        assert_eq!(
            difference(
                "Read [manual [v]](../a_(b).md) ![art](img.png) [mail](mailto:help@example.org)",
                "[邮件](mailto:help@example.org) [手册](../a_(b).md) ![图片](img.png)"
            ),
            None
        );
        for target in [
            "mailto:secret@example.org",
            "../guide.md",
            "#local",
            "a_(b).png",
        ] {
            let once = format!("[link]({target})");
            let issue = difference(&format!("{once} {once}"), &once).unwrap();
            assert!(issue.contains("链接") && !issue.contains(target));
        }
    }

    #[test]
    fn format_check_compares_counts_but_allows_translated_word_order() {
        let original = "Give {{user}} %1$s and %02d points at 10:30 for ${order.id}.";
        let valid = "10:30 为 ${order.id} 给 {{user}} %02d 分以及 %1$s。";
        assert_eq!(difference(original, valid), None);
        for (source, translation, label) in [
            ("{name} + {name}", "姓名 {name}", "变量"),
            ("Pick %02d", "选择 %d", "格式标记"),
            ("Hello <b>world</b>", "你好 <b>世界", "格式标记"),
            ("Run `git status`", "运行 `git push`", "代码片段"),
            (
                "Go\n~~~js\nrun();\n~~~",
                "运行\n~~~js\nexit();\n~~~",
                "代码片段",
            ),
            ("Pay 10.00%", "支付 100.00%", "数字"),
            ("Move by -10", "移动 10", "数字"),
            ("Have 2", "有 2 和 2", "数字"),
            (
                "Visit https://example.org/?q=secret",
                "打开 https://example.org/",
                "链接",
            ),
        ] {
            let issue = difference(source, translation).unwrap_or_else(|| panic!("{source}"));
            assert!(
                issue.contains(label) && !issue.contains("secret"),
                "{issue}"
            );
        }
        assert_eq!(
            difference(
                "[docs](https://example.org/a_(b)) now",
                "[文档](https://example.org/a_(b))查看"
            ),
            None,
        );
    }

    proptest::proptest! {
        #[test]
        fn identical_format_is_safe_for_any_unicode(text in "(?s).{0,512}") {
            proptest::prop_assert_eq!(difference(&text, &text), None);
        }
    }
}
