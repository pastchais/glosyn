use super::*;
use crate::updater::{self, RELEASES_PAGE_URL};
use gpui_kit::component::scroll::ScrollableElement;

const EMBEDDED_CHANGELOG: &str = include_str!("../../CHANGELOG.md");
const FALLBACK_NOTE: &str = "本版说明未写入本地更新日志，可在 GitHub 发布记录查看完整内容。";

pub(crate) fn changelog_for_version(version: &str) -> Option<String> {
    changelog_section(EMBEDDED_CHANGELOG, version)
}

pub(crate) fn changelog_since(from: Option<&str>, current: &str) -> String {
    changelog_between(EMBEDDED_CHANGELOG, from, current)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn changelog_section(markdown: &str, version: &str) -> Option<String> {
    let want = version_key(version);
    sections(markdown).into_iter().find_map(|(ver, body)| {
        (version_key(&ver) == want && !body.trim().is_empty()).then_some(body.trim().to_owned())
    })
}

/// Notes for versions strictly newer than `from` and not newer than `current`.
/// `from == None` returns the current version only. Missing notes fall back to a short line.
pub(crate) fn changelog_between(markdown: &str, from: Option<&str>, current: &str) -> String {
    let current_key = version_key(current);
    let mut picked: Vec<(String, String)> = sections(markdown)
        .into_iter()
        .filter(|(ver, body)| {
            let key = version_key(ver);
            if body.trim().is_empty() || updater::is_newer_version(current, &key) {
                return false;
            }
            match from {
                Some(from) => updater::is_newer_version(from, &key),
                None => key == current_key,
            }
        })
        .collect();
    picked.sort_by(|(a, _), (b, _)| {
        if updater::is_newer_version(a, b) {
            std::cmp::Ordering::Greater
        } else if updater::is_newer_version(b, a) {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    });
    if picked.is_empty() {
        return format!("已更新至 v{current_key}。{FALLBACK_NOTE}");
    }
    let mut out = String::new();
    for (ver, body) in &picked {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("## v{ver}\n\n{}", body.trim()));
    }
    if !picked
        .iter()
        .any(|(ver, _)| version_key(ver) == current_key)
    {
        out.push_str(&format!("\n\n已更新至 v{current_key}。{FALLBACK_NOTE}"));
    }
    out
}

fn sections(markdown: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut current: Option<(String, String)> = None;
    for line in markdown.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            if let Some(section) = current.take() {
                out.push(section);
            }
            let title = rest.split_whitespace().next().unwrap_or(rest);
            current = Some((version_key(title), String::new()));
        } else if let Some((_, body)) = &mut current {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some(section) = current {
        out.push(section);
    }
    out
}

fn version_key(version: &str) -> String {
    version
        .trim()
        .trim_start_matches(['v', 'V'])
        .trim()
        .to_owned()
}

fn brand_tile(dark: bool, size: f32, cx: &App) -> Div {
    div()
        .flex_shrink_0()
        .size(px(size + 12.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .bg(cx.theme().accent)
        .child(style::logo(dark, size))
}

fn version_badge(text: impl Into<SharedString>, accent: bool, cx: &App) -> Div {
    let badge = div()
        .flex_shrink_0()
        .px_2()
        .py(px(1.))
        .rounded(px(4.))
        .font_family("Consolas")
        .text_xs()
        .font_weight(FontWeight::MEDIUM);
    if accent {
        badge
            .bg(cx.theme().accent)
            .text_color(cx.theme().accent_foreground)
            .child(text.into())
    } else {
        badge
            .bg(cx.theme().secondary)
            .text_color(cx.theme().muted_foreground)
            .child(text.into())
    }
}

fn close_hint(cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child("按 Esc 关闭")
}

impl Panel {
    pub(super) fn open_whats_new_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let model = self.model.clone();
        let scroll = self.whats_new_scroll.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let m = model.read(cx);
            let Some(state) = m.whats_new.clone() else {
                return dialog;
            };
            let version = state.version.clone();
            let from = state.from_version.clone();
            let notes = state.notes.clone();
            let local_only = m.local_only();
            let scroll = scroll.clone();
            let title_row = row()
                .min_w_0()
                .gap_2()
                .child(brand_tile(m.dark, 22., cx))
                .child(
                    title("Glosyn 已更新至")
                        .flex_shrink_0()
                        .text_size(rems(1.06)),
                )
                .child(version_badge(format!("v{version}"), true, cx))
                .when_some(from, |r, from| {
                    r.child(version_badge(format!("从 v{from} 升级"), false, cx))
                });
            let footer = row()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(close_hint(cx)))
                .child(
                    command("whats-new-dialog-github", "GitHub 发布记录")
                        .disabled(m.local_only())
                        .ghost()
                        .flex_shrink_0()
                        .on_click(|_, _, cx| cx.open_url(RELEASES_PAGE_URL)),
                )
                .child(
                    command("whats-new-dialog-start", "开始使用")
                        .flex_shrink_0()
                        .on_click({
                            let model = model.clone();
                            move |_, w, cx| {
                                w.close_dialog(cx);
                                model.update(cx, |m, _| {
                                    m.start_whats_new();
                                    m.wake.send();
                                });
                            }
                        }),
                )
                .child(
                    command("whats-new-dialog-ok", "知道了")
                        .primary()
                        .flex_shrink_0()
                        .on_click({
                            let model = model.clone();
                            move |_, w, cx| {
                                w.close_dialog(cx);
                                model.update(cx, |m, _| {
                                    m.dismiss_whats_new();
                                    m.wake.send();
                                });
                            }
                        }),
                );
            dialog
                .centered()
                .w(px(520.))
                .close_button(true)
                .overlay_closable(false)
                .title(title_row)
                .content(move |content, _, cx| {
                    content.child(
                        div()
                            .id("whats-new-dialog-scroll")
                            .w_full()
                            .max_h(px(340.))
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(markdown::render_markdown_document(
                                "whats-new-dialog-notes",
                                &notes,
                                local_only,
                                cx,
                            )),
                    )
                })
                .footer(footer)
                .on_close(action(&model, GlosynApp::dismiss_whats_new))
        });
    }

    pub(super) fn whats_new_view(&mut self, cx: &mut Context<Self>) -> Div {
        let model = self.model.clone();
        let m = model.read(cx);
        let Some(state) = m.whats_new.clone() else {
            return div().p_4().child("没有可显示的更新说明");
        };
        let version = state.version.clone();
        let from = state.from_version.clone();
        let notes = state.notes.clone();
        let scroll = self.whats_new_scroll.clone();
        v_flex()
            .size_full()
            .child(
                row()
                    .flex_shrink_0()
                    .px(px(20.))
                    .h(px(66.))
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(brand_tile(m.dark, 26., cx))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .gap_2()
                            .window_control_area(WindowControlArea::Drag)
                            .child(
                                title("Glosyn 已更新至")
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(rems(1.15)),
                            )
                            .child(version_badge(format!("v{version}"), true, cx))
                            .when_some(from, |r, from| {
                                r.child(version_badge(format!("从 v{from} 升级"), false, cx))
                            }),
                    )
                    .child(
                        tool("whats-new-close", "x", "关闭")
                            .flex_shrink_0()
                            .on_click(action(&model, GlosynApp::dismiss_whats_new)),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("whats-new-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .px(px(20.))
                            .py_3()
                            .child(markdown::render_markdown_document(
                                "whats-new-notes",
                                &notes,
                                m.local_only(),
                                cx,
                            )),
                    )
                    .vertical_scrollbar(&scroll),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .px(px(20.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().sidebar)
                    .child(div().flex_1().min_w_0().child(close_hint(cx)))
                    .child(
                        command("whats-new-github", "GitHub 发布记录")
                            .disabled(m.local_only())
                            .ghost()
                            .flex_shrink_0()
                            .on_click(|_, _, cx| cx.open_url(RELEASES_PAGE_URL)),
                    )
                    .child(
                        command("whats-new-start", "开始使用")
                            .primary()
                            .flex_shrink_0()
                            .on_click(action(&model, GlosynApp::dismiss_whats_new)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{changelog_between, changelog_for_version, changelog_section};

    const SAMPLE: &str = "\
# Log

## v0.3.0

- third

## v0.2.0

- second

## v0.1.0

- first
";

    #[test]
    fn changelog_for_version_reads_embedded_v0_3_0() {
        let notes = changelog_for_version("v0.3.0").expect("v0.3.0 notes");
        assert!(notes.contains("极简浮窗"));
        assert_eq!(
            changelog_for_version("0.3.0").as_deref(),
            Some(notes.as_str())
        );
        assert!(changelog_for_version("9.9.9").is_none());
    }

    #[test]
    fn changelog_range_includes_newer_versions_only() {
        let notes = changelog_between(SAMPLE, Some("0.1.0"), "0.3.0");
        assert!(notes.contains("## v0.3.0"));
        assert!(notes.contains("## v0.2.0"));
        assert!(!notes.contains("first"));
        assert!(notes.find("third").unwrap() < notes.find("second").unwrap());
        let current_only = changelog_between(SAMPLE, None, "0.2.0");
        assert!(current_only.contains("second"));
        assert!(!current_only.contains("third"));
        assert!(!current_only.contains("first"));
    }

    #[test]
    fn missing_version_falls_back_without_inventing_notes() {
        let notes = changelog_between(SAMPLE, Some("0.0.1"), "0.9.0");
        assert!(notes.contains("v0.9.0"));
        assert!(notes.contains("未写入本地更新日志"));
        assert!(changelog_section(SAMPLE, "0.9.0").is_none());
        let partial = changelog_between(SAMPLE, Some("0.2.0"), "0.9.0");
        assert!(partial.contains("third"));
        assert!(partial.contains("未写入本地更新日志"));
    }
}
