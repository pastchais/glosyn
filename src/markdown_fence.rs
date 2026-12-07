//! Fence rules shared by source cleanup and result rendering.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fence {
    marker: u8,
    width: usize,
}

impl Fence {
    pub(crate) fn open(line: &str) -> Option<Self> {
        let rest = after_indent(line)?;
        let marker = *rest.as_bytes().first()?;
        if !matches!(marker, b'`' | b'~') {
            return None;
        }
        let width = rest.bytes().take_while(|&byte| byte == marker).count();
        if width < 3 || (marker == b'`' && rest[width..].contains('`')) {
            return None;
        }
        Some(Self { marker, width })
    }

    pub(crate) fn closes(self, line: &str) -> bool {
        let Some(rest) = after_indent(line) else {
            return false;
        };
        let width = rest.bytes().take_while(|&byte| byte == self.marker).count();
        width >= self.width && rest[width..].trim_matches([' ', '\t']).is_empty()
    }
}

fn after_indent(line: &str) -> Option<&str> {
    let indent = line.bytes().take_while(|&byte| byte == b' ').count();
    (indent <= 3).then(|| &line[indent..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_rules_keep_info_strings_indentation_and_closing_width() {
        for (line, valid) in [
            ("```rust", true),
            ("   ~~~~语言 `info`", true),
            ("``", false),
            ("```lang`info", false),
            ("    ```", false),
            ("\t~~~", false),
            ("\u{2003}~~~", false),
        ] {
            assert_eq!(Fence::open(line).is_some(), valid, "{line:?}");
        }
        let fence = Fence::open("````rust").unwrap();
        for (line, closes) in [
            ("````", true),
            ("   ````` \t", true),
            ("```", false),
            ("~~~~", false),
            ("````text", false),
            ("    ````", false),
            ("````\u{a0}", false),
        ] {
            assert_eq!(fence.closes(line), closes, "{line:?}");
        }
    }
}
