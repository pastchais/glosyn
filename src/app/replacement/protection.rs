use markdown::mdast::Node;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Variable,
    Format,
    Link,
    MarkdownLink,
    Image,
    Code,
    Number,
}

pub(super) fn difference(source: &str, translation: &str) -> Option<String> {
    if source == translation {
        return None;
    }
    const UNCERTAIN: &str = "格式保护：无法确认 Markdown 链接或代码范围，请检查格式或直接复制。";
    let [Ok(original), Ok(result)] = [source, translation].map(parse_markup) else {
        return Some(UNCERTAIN.into());
    };
    let mut changes = BTreeMap::new();
    if collect(source, original.as_ref(), 1, &mut changes).is_err()
        || collect(translation, result.as_ref(), -1, &mut changes).is_err()
    {
        return Some(UNCERTAIN.into());
    }
    let ((kind, value), count) = changes
        .iter()
        .find(|(_, count)| **count > 0)
        .or_else(|| changes.iter().find(|(_, count)| **count < 0))?;
    let label = match kind {
        Kind::Variable => "变量",
        Kind::Format => "格式标记",
        Kind::Link | Kind::MarkdownLink | Kind::Image => "链接",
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

fn parse_markup(text: &str) -> Result<Option<Node>, ()> {
    if !text.contains("](") && !text.contains('`') && !text.contains("~~~") {
        return Ok(None);
    }
    const MAX_MARKERS: usize = 1024;
    if text.len() > crate::translate::MAX_RESULT_BYTES
        || text
            .bytes()
            .filter(|byte| b"[*_>`~-".contains(byte))
            .nth(MAX_MARKERS)
            .is_some()
    {
        return Err(());
    }
    markdown::to_mdast(text, &markdown::ParseOptions::default())
        .map(Some)
        .map_err(|_| ())
}

fn link_markers(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.match_indices("](").filter_map(|(index, _)| {
        let escapes = text[..index]
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'\\')
            .count();
        (escapes % 2 == 0).then_some(index)
    })
}

fn collect<'text>(
    text: &'text str,
    root: Option<&'text Node>,
    delta: i32,
    changes: &mut BTreeMap<(Kind, &'text str), i32>,
) -> Result<(), ()> {
    let mut spans = Vec::new();
    let mut stack = Vec::from_iter(root);
    while let Some(node) = stack.pop() {
        if let Some(children) = node.children() {
            stack.extend(children);
        }
        let position = node.position().ok_or(())?;
        let start = position.start.offset;
        let end = position.end.offset;
        let raw = text.get(start..end).ok_or(())?;
        match node {
            Node::Code(_) | Node::InlineCode(_) => spans.push((start..end, Kind::Code, raw)),
            Node::Link(link) if raw.starts_with('[') => {
                let marker = match link.children.last() {
                    Some(child) => child.position().ok_or(())?.end.offset,
                    None => start + 1,
                };
                if !text
                    .get(marker..end)
                    .is_some_and(|tail| tail.starts_with("]("))
                {
                    return Err(());
                }
                if let Some(title) = &link.title {
                    collect_text(title, delta, changes)?;
                }
                spans.push((marker..end, Kind::MarkdownLink, link.url.as_str()));
            }
            Node::Image(image) => {
                let mut markers = link_markers(raw);
                let marker = markers.next().ok_or(())?;
                if markers.next().is_some() {
                    return Err(());
                }
                if let Some(title) = &image.title {
                    collect_text(title, delta, changes)?;
                }
                spans.push((start + marker..end, Kind::Image, image.url.as_str()));
            }
            _ => {}
        }
    }
    spans.sort_unstable_by_key(|(range, ..)| range.start);
    let mut offset = 0;
    for (range, kind, value) in spans {
        collect_text(text.get(offset..range.start).ok_or(())?, delta, changes)?;
        *changes.entry((kind, value)).or_default() += delta;
        offset = range.end;
    }
    collect_text(&text[offset..], delta, changes)
}

fn collect_text<'text>(
    text: &'text str,
    delta: i32,
    changes: &mut BTreeMap<(Kind, &'text str), i32>,
) -> Result<(), ()> {
    if link_markers(text).next().is_some() {
        return Err(());
    }
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        if let Some((kind, len)) = token(rest, first) {
            *changes.entry((kind, &rest[..len])).or_default() += delta;
            rest = &rest[len..];
        } else {
            rest = &rest[first.len_utf8()..];
        }
    }
    Ok(())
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
                .position(|byte| matches!(byte, b'}' | b'{' | b'\n' | b'\r'))?;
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
            let end = text
                .bytes()
                .take(512)
                .take_while(|byte| !matches!(byte, b'\n' | b'\r'))
                .position(|byte| byte == b'>')?;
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
    fn multiline_links_compare_destinations_without_titles_or_layout() {
        let source = "See [an\nexample](\r\n  <a)b.md>\n  \"Use ) this\") and ![a\r\nphoto](photo\\).png 'Photo').";
        let valid = "看![照片](<photo).png>)和[示例](a\\)b.md (使用说明))。";
        assert_eq!(difference(source, valid), None);
        for invalid in [
            valid.replace("b.md", "c.md"),
            valid.replace(").png", ").jpg"),
            valid.replace('!', ""),
            format!("{valid} ![另一个](photo\\).png)"),
        ] {
            let issue = difference(source, &invalid).unwrap();
            assert!(issue.contains("链接") && !issue.contains(".md") && !issue.contains(".png"));
        }
        let repeated = "[first](a_(b).md) [second\npart](\n  a_(b).md\n  'note')";
        assert!(
            difference(repeated, "[第一](a_(b).md)")
                .unwrap()
                .contains("缺少 1 个链接")
        );
        assert_eq!(
            difference(repeated, "[第二](a_(b).md) [第一](a_(b).md)"),
            None
        );
    }

    #[test]
    fn multiline_links_keep_other_format_checks_inside_labels_and_titles() {
        let source = "[run {name}](\n  task.md 'Step 2: %s') ![use `cmd`](app.png)";
        let valid = "![执行 `cmd`](app.png) [运行 {name}](task.md\n  \"第 2 步：%s\")";
        assert_eq!(difference(source, valid), None);
        for (before, after) in [("cmd", "exit"), ("{name}", ""), ("2", "3"), ("%s", "%d")] {
            let changed = valid.replace(before, after);
            assert!(difference(source, &changed).is_some(), "{changed}");
        }
        assert!(difference("![`a\nb`](x)", "![`c\nb`](x)").is_some());
    }

    #[test]
    fn multiline_links_cover_escaped_labels_and_nested_images() {
        let original = "[go ![a\npicture](img.png) and \\] read](\n  <path with spaces)>)";
        let translated = "[阅读 \\] ![图片](img.png)](<path with spaces)>)";
        assert_eq!(difference(original, translated), None);
        assert!(difference(original, &translated.replace("img", "logo")).is_some());
        assert!(difference(original, &translated.replace("spaces", "space")).is_some());
        assert!(difference("[foo](https://example.org)", "https://example.org").is_some());
        let noisy = format!("{}[open](doc.md)", "[".repeat(4096));
        assert!(difference(&noisy, "打开").unwrap().contains("无法确认"));
    }

    #[test]
    fn multiline_links_respect_code_and_reject_ambiguous_destinations() {
        for code in [
            "``x` [text](fake) )``",
            "`example\n[code](fake)`",
            "```md\n[code](fake)\n```",
            "~~~\n[code](unfinished\n~~~",
        ] {
            let original = format!("{code}\n\nRead [the `]`\nmanual](real.md).");
            let translated = format!("[`]` 手册](real.md)\n\n{code}");
            assert_eq!(difference(&original, &translated), None, "{code}");
            assert!(difference(&original, &translated.replace("real.md", "fake")).is_some());
            assert!(
                difference(
                    &original,
                    &translated
                        .replace("code", "changed")
                        .replace("text", "changed")
                )
                .is_some()
            );
        }
        for malformed in [
            "[manual](\n  <secret.md)",
            "![alt](broken_(path.png)",
            "[manual](secret.md \"unterminated)",
            "[manual](secret.md\n\n  \"new paragraph\")",
        ] {
            let issue = difference(malformed, "无链接").unwrap();
            assert!(issue.contains("无法确认") && !issue.contains("secret"));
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
