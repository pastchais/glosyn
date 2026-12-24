use super::*;
use crate::{config, languages, translate};

const EXAMPLE_QUERY: &str = "ephemeral";
const NAMING_QUERY: &str = "获取用户配置";

fn onboarding_visible(settings: &config::Settings) -> bool {
    !settings.onboarding_dismissed
}

/// Suggested reading direction for configs that never picked a native/foreign pair.
fn onboarding_suggested_pair(settings: &config::Settings) -> Option<languages::LanguagePair> {
    if settings.language_pair.is_some() {
        return None;
    }
    Some(languages::LanguagePair::suggested(
        &settings.target_language,
    ))
}

fn ocr_hint(hotkeys: &config::HotkeySettings) -> String {
    match hotkeys.active_combo(config::HK_OCR) {
        Some(combo) => format!("按 {combo} 或点击开始截图，框选时按住 Ctrl 仅提字"),
        None => "点击开始截图，框选时按住 Ctrl 仅提字".into(),
    }
}

fn naming_hint(hotkeys: &config::HotkeySettings) -> String {
    match hotkeys.active_combo(config::HK_REPLACE) {
        Some(combo) => format!("{combo} 原地替换 · 点此填入「{NAMING_QUERY}」看命名转换"),
        None => format!("点此填入「{NAMING_QUERY}」看横排命名转换按钮"),
    }
}

fn run_example_translation(m: &mut GlosynApp) {
    m.on_source_edited(EXAMPLE_QUERY.to_owned());
    m.submit();
}

fn run_naming_demo(m: &mut GlosynApp) {
    m.on_source_edited(NAMING_QUERY.to_owned());
    // Identifier suggestions only make sense on English output, so ask for English
    // explicitly instead of assuming the user's reading direction.
    m.bubble.target_lang = "en".into();
    m.bubble.target_lang_manual = true;
    m.submit();
}

fn guide_card(
    id: &'static str,
    step: &'static str,
    heading: &'static str,
    detail: String,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_1()
        .min_w(rems(9.5))
        .items_start()
        .gap_2()
        .p_2()
        .rounded(px(10.))
        .bg(cx.theme().muted)
        .border_1()
        .border_color(cx.theme().border)
        .cursor_pointer()
        .hover(|s| {
            s.bg(cx.theme().secondary_hover)
                .border_color(cx.theme().primary.opacity(0.45))
        })
        .on_click(on_click)
        .child(
            div()
                .flex_shrink_0()
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(cx.theme().accent)
                .font_family("Consolas")
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().accent_foreground)
                .child(step),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(heading),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail),
                ),
        )
}

#[allow(dead_code)] // Mounted by Track 2A in `src/ui/bubble.rs` and implemented by Track 2B.
pub(super) fn empty_state_guide(model: &Entity<GlosynApp>, m: &GlosynApp, cx: &App) -> Option<Div> {
    if !onboarding_visible(&m.settings) {
        return None;
    }
    let hotkeys = &m.settings.hotkeys;
    let mut guide = v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .rounded(px(12.))
        .bg(cx.theme().popover)
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(3.))
                        .h(px(15.))
                        .rounded_full()
                        .bg(cx.theme().primary),
                )
                .child(title("快速上手").text_sm())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("30 秒体验核心能力"),
                )
                .child(div().flex_1())
                .child(
                    command("onboarding-dismiss", "不再提示")
                        .ghost()
                        .on_click(action(model, |m| {
                            m.apply_instant_setting(|s| s.onboarding_dismissed = true);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_stretch()
                .gap_2()
                .child(guide_card(
                    "onboarding-example",
                    "1",
                    "示例翻译",
                    format!("点一下翻译 {EXAMPLE_QUERY}，对照离线词典与在线译文"),
                    cx,
                    action(model, run_example_translation),
                ))
                .child(guide_card(
                    "onboarding-ocr",
                    "2",
                    "截图 OCR 提字",
                    ocr_hint(hotkeys),
                    cx,
                    action(model, |m| m.begin_snip()),
                ))
                .child(guide_card(
                    "onboarding-naming",
                    "3",
                    "命名转换与原地替换",
                    naming_hint(hotkeys),
                    cx,
                    action(model, run_naming_demo),
                )),
        );
    if let Some(pair) = onboarding_suggested_pair(&m.settings) {
        let enable = pair.clone();
        guide = guide.child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_2()
                .pt_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("当前语言方向"),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!(
                            "{} ↔ {}",
                            languages::name(&pair.native),
                            languages::name(&pair.foreign)
                        )),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("（系统推荐）"),
                )
                .child(div().flex_1())
                .child(
                    command("onboarding-pair-enable", "一键启用").on_click(action(
                        model,
                        move |m| {
                            m.apply_instant_setting(|s| s.language_pair = Some(enable.clone()));
                        },
                    )),
                )
                .child(
                    command("onboarding-pair-custom", "自定义…")
                        .ghost()
                        .on_click(action(model, |m| {
                            m.open_settings();
                            if let Some(ui) = &mut m.settings_ui {
                                ui.tab = crate::app::SettingsTab::General;
                            }
                        })),
                ),
        );
    }
    Some(guide)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShortcutEntry {
    keys: Vec<String>,
    label: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShortcutGroup {
    title: &'static str,
    entries: Vec<ShortcutEntry>,
}

fn combo_keys(combo: &str) -> Vec<String> {
    combo
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn push_entry(entries: &mut Vec<ShortcutEntry>, keys: Vec<String>, label: &'static str) {
    if !keys.is_empty() {
        entries.push(ShortcutEntry { keys, label });
    }
}

fn push_combo(
    entries: &mut Vec<ShortcutEntry>,
    hotkeys: &config::HotkeySettings,
    id: &str,
    label: &'static str,
) {
    if let Some(combo) = hotkeys.active_combo(id) {
        push_entry(entries, combo_keys(combo), label);
    }
}

/// Alt+1..9 picks a temporary translation style in the bubble unless the user's
/// numbered-copy shortcut claims those chords; `None` when no LLM style is active.
fn alt_style_range(settings: &config::Settings) -> Option<String> {
    if !settings
        .services
        .active()
        .any(|service| service.supports_polish())
    {
        return None;
    }
    let profiles = translate::all_style_codes(settings);
    let free: Vec<usize> = (1..=profiles.len().min(9))
        .filter(|&number| {
            let combo = format!("Alt+{number}");
            !(1..=9).any(|copy_number| {
                settings
                    .hotkeys
                    .numbered_copy(copy_number)
                    .is_some_and(|copy| crate::app::same_shortcut(&copy, &combo))
            })
        })
        .collect();
    match (free.first(), free.last()) {
        (Some(first), Some(last)) if first == last => Some(format!("Alt+{first}")),
        (Some(first), Some(last)) => Some(format!("Alt+{first}–{last}")),
        _ => None,
    }
}

fn cheatsheet_groups(settings: &config::Settings) -> Vec<ShortcutGroup> {
    let hotkeys = &settings.hotkeys;

    let mut global = Vec::new();
    push_combo(
        &mut global,
        hotkeys,
        config::HK_PANEL,
        "打开 / 隐藏翻译浮窗",
    );
    push_combo(
        &mut global,
        hotkeys,
        config::HK_SELECTION,
        "划词翻译选中内容",
    );
    push_combo(&mut global, hotkeys, config::HK_MINIMAL, "极简浮窗翻译");
    if hotkeys.double_ctrl {
        push_entry(&mut global, vec!["双击 Ctrl".into()], "双击 Ctrl 划词翻译");
    }

    let mut bubble = Vec::new();
    push_combo(
        &mut bubble,
        hotkeys,
        config::HK_APP_COPY_PRIMARY,
        "复制首选译文",
    );
    match hotkeys.active_combo(config::HK_APP_COPY_NUMBERED) {
        Some(combo) if hotkeys.numbered_copy(1).is_some() => {
            let mut keys = combo_keys(combo);
            keys.pop();
            keys.push("1–9".into());
            push_entry(&mut bubble, keys, "按序号复制第 N 条译文（1–9）");
        }
        Some(combo) => push_entry(&mut bubble, combo_keys(combo), "按序号复制译文"),
        None => {}
    }
    push_combo(
        &mut bubble,
        hotkeys,
        config::HK_APP_PIN,
        "固定 / 取消固定浮窗",
    );
    push_combo(
        &mut bubble,
        hotkeys,
        config::HK_APP_HISTORY,
        "打开历史与生词本",
    );
    push_entry(
        &mut bubble,
        vec!["Alt".into(), "S".into()],
        "朗读 / 停止朗读当前译文",
    );
    push_entry(
        &mut bubble,
        vec!["Ctrl".into(), "D".into()],
        "收藏 / 取消收藏当前译文",
    );
    push_entry(
        &mut bubble,
        vec!["Ctrl".into(), "L".into()],
        "聚焦原文输入框",
    );
    if let Some(range) = alt_style_range(settings) {
        push_entry(&mut bubble, combo_keys(&range), "临时切换翻译风格");
    }
    if hotkeys.app.submit_with_ctrl_enter {
        push_entry(&mut bubble, vec!["Ctrl".into(), "Enter".into()], "提交翻译");
    } else {
        push_entry(&mut bubble, vec!["Enter".into()], "提交翻译");
    }
    push_entry(
        &mut bubble,
        vec!["Tab".into()],
        "极简浮窗展开完整面板 / 切换替换目标",
    );
    push_entry(&mut bubble, vec!["Esc".into()], "关闭浮窗或取消当前操作");

    let mut capture = Vec::new();
    push_combo(&mut capture, hotkeys, config::HK_OCR, "截图翻译（OCR）");
    push_entry(
        &mut capture,
        vec!["按住 Ctrl".into()],
        "截图框选时仅提取文字",
    );
    push_combo(
        &mut capture,
        hotkeys,
        config::HK_REPLACE,
        "翻译并原地替换选区",
    );
    push_entry(
        &mut capture,
        vec!["R".into()],
        "重复上次截图区域（截图模式）",
    );
    push_entry(
        &mut capture,
        vec!["L".into()],
        "切换 OCR 识别语言（截图模式）",
    );
    push_entry(
        &mut capture,
        vec!["Tab".into()],
        "切换「仅提字 / 翻译」模式",
    );
    push_entry(&mut capture, vec!["Enter".into()], "接受替换或复制识别文字");
    push_entry(&mut capture, vec!["Esc".into()], "取消截图或替换预览");

    vec![
        ShortcutGroup {
            title: "全局触发",
            entries: global,
        },
        ShortcutGroup {
            title: "浮窗操作",
            entries: bubble,
        },
        ShortcutGroup {
            title: "截图与替换",
            entries: capture,
        },
    ]
}

fn keycap(label: &str, cx: &App) -> Div {
    div()
        .h(px(21.))
        .min_w(px(21.))
        .px(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .font_family("Consolas")
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().foreground)
        .whitespace_nowrap()
        .child(label.to_owned())
}

fn shortcut_entry_view(entry: &ShortcutEntry, cx: &App) -> Div {
    let mut keys = h_flex()
        .w(px(112.))
        .flex_shrink_0()
        .flex_wrap()
        .justify_end()
        .gap_1();
    for key in &entry.keys {
        keys = keys.child(keycap(key, cx));
    }
    h_flex().min_w_0().gap_2().child(keys).child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_sm()
            .child(entry.label),
    )
}

fn shortcut_group_view(group: &ShortcutGroup, cx: &App) -> Div {
    let column = |entries: &[ShortcutEntry]| {
        let mut column = v_flex().flex_1().min_w_0().gap_1();
        for entry in entries {
            column = column.child(shortcut_entry_view(entry, cx));
        }
        column
    };
    let split = group.entries.len().div_ceil(2);
    v_flex()
        .w_full()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(group.title),
        )
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap_3()
                .child(column(&group.entries[..split]))
                .child(column(&group.entries[split..])),
        )
}

#[allow(dead_code)] // Mounted by Track 2A in `src/ui/mod.rs` and implemented by Track 2B.
pub(super) fn shortcut_cheatsheet(
    m: &GlosynApp,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let mut card = v_flex()
        .w(px(560.))
        .max_w_full()
        .gap_3()
        .p_4()
        .rounded(px(14.))
        .bg(cx.theme().popover)
        .border_1()
        .border_color(cx.theme().border)
        .shadow_sm()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(3.))
                        .h(px(17.))
                        .rounded_full()
                        .bg(cx.theme().primary),
                )
                .child(title("快捷键速查").text_size(rems(1.12)))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("按 ? 或 Esc 关闭"),
                )
                .child(div().flex_1())
                .child(tool("shortcut-cheatsheet-close", "x", "关闭").on_click(on_close)),
        );
    for group in cheatsheet_groups(&m.settings) {
        if group.entries.is_empty() {
            continue;
        }
        card = card.child(shortcut_group_view(&group, cx));
    }
    card
}

#[cfg(test)]
mod tests {
    // Explicit imports: `use super::*` would also pull in gpui's `#[test]` attribute
    // macro and shadow the built-in test attribute.
    use super::{
        NAMING_QUERY, ShortcutEntry, ShortcutGroup, alt_style_range, cheatsheet_groups,
        naming_hint, ocr_hint, onboarding_suggested_pair, onboarding_visible,
    };
    use crate::{config, languages};

    fn find_entry<'a>(groups: &'a [ShortcutGroup], label: &str) -> Option<&'a ShortcutEntry> {
        groups
            .iter()
            .flat_map(|group| group.entries.iter())
            .find(|entry| entry.label == label)
    }

    #[test]
    fn onboarding_hides_after_dismissal_and_only_suggests_a_missing_pair() {
        let mut settings = config::Settings::default();
        assert!(onboarding_visible(&settings));
        settings.onboarding_dismissed = true;
        assert!(!onboarding_visible(&settings));

        let configured = config::Settings {
            language_pair: Some(languages::LanguagePair {
                native: "en".into(),
                foreign: "zh-HANS".into(),
            }),
            ..Default::default()
        };
        assert_eq!(onboarding_suggested_pair(&configured), None);

        let legacy = config::Settings {
            language_pair: None,
            target_language: "zh-HANS".into(),
            ..Default::default()
        };
        let pair = onboarding_suggested_pair(&legacy).expect("legacy configs need a prompt");
        assert_ne!(pair.native, pair.foreign);
        assert!(languages::list().contains(&pair.native));
        assert!(languages::list().contains(&pair.foreign));
    }

    #[test]
    fn onboarding_hints_follow_configured_hotkeys() {
        let mut hotkeys = config::HotkeySettings::default();
        assert!(ocr_hint(&hotkeys).contains("Ctrl+Alt+S"));
        assert!(naming_hint(&hotkeys).contains("Ctrl+Alt+R"));
        assert!(naming_hint(&hotkeys).contains(NAMING_QUERY));

        hotkeys.set_enabled(config::HK_OCR, false);
        hotkeys.replace.clear();
        assert!(!ocr_hint(&hotkeys).contains("Ctrl+Alt+S"));
        assert!(ocr_hint(&hotkeys).contains("Ctrl"));
        assert!(naming_hint(&hotkeys).contains("横排命名转换"));
    }

    #[test]
    fn cheatsheet_lists_three_groups_with_configured_hotkeys() {
        let mut settings = config::Settings::default();
        let groups = cheatsheet_groups(&settings);
        let titles: Vec<_> = groups.iter().map(|group| group.title).collect();
        assert_eq!(titles, vec!["全局触发", "浮窗操作", "截图与替换"]);

        let panel = find_entry(&groups, "打开 / 隐藏翻译浮窗").expect("panel shortcut");
        assert_eq!(panel.keys, vec!["Ctrl", "Alt", "A"]);
        let ocr = find_entry(&groups, "截图翻译（OCR）").expect("ocr shortcut");
        assert_eq!(ocr.keys, vec!["Ctrl", "Alt", "S"]);
        let replace = find_entry(&groups, "翻译并原地替换选区").expect("replace shortcut");
        assert_eq!(replace.keys, vec!["Ctrl", "Alt", "R"]);
        let numbered = find_entry(&groups, "按序号复制第 N 条译文（1–9）").expect("numbered copy");
        assert_eq!(numbered.keys, vec!["Ctrl", "1–9"]);
        let style = find_entry(&groups, "临时切换翻译风格").expect("style switcher");
        assert_eq!(style.keys, vec!["Alt", "1–5"]);
        assert!(find_entry(&groups, "提交翻译").is_some_and(|e| e.keys == vec!["Enter"]));
        assert!(find_entry(&groups, "双击 Ctrl 划词翻译").is_some());

        // Custom chords, disabled hotkeys and Ctrl+Enter replace the defaults.
        settings.hotkeys.panel = "Alt+Space".into();
        settings.hotkeys.ocr = "Ctrl+Shift+S".into();
        settings.hotkeys.app.submit_with_ctrl_enter = true;
        settings.hotkeys.double_ctrl = false;
        settings.hotkeys.set_enabled(config::HK_SELECTION, false);
        settings.hotkeys.app.copy_numbered = "Alt+1".into();
        let custom = cheatsheet_groups(&settings);
        let panel = find_entry(&custom, "打开 / 隐藏翻译浮窗").expect("custom panel");
        assert_eq!(panel.keys, vec!["Alt", "Space"]);
        let ocr = find_entry(&custom, "截图翻译（OCR）").expect("custom ocr");
        assert_eq!(ocr.keys, vec!["Ctrl", "Shift", "S"]);
        assert!(find_entry(&custom, "划词翻译选中内容").is_none());
        assert!(find_entry(&custom, "双击 Ctrl 划词翻译").is_none());
        assert!(find_entry(&custom, "提交翻译").is_some_and(|e| e.keys == vec!["Ctrl", "Enter"]));
        let numbered = find_entry(&custom, "按序号复制第 N 条译文（1–9）").expect("alt numbered");
        assert_eq!(numbered.keys, vec!["Alt", "1–9"]);
        // Alt+1 claims the whole Alt+N family, so the style switcher disappears.
        assert!(find_entry(&custom, "临时切换翻译风格").is_none());
    }

    #[test]
    fn cheatsheet_style_range_depends_on_active_llm_service_and_claims() {
        let mut settings = config::Settings::default();
        // Default services (Bilibili + dictionary) include a polishing provider.
        assert_eq!(alt_style_range(&settings).as_deref(), Some("Alt+1–5"));

        settings.custom_styles.push(config::CustomLlmStyle {
            name: "Commit".into(),
            short_label: "Commit".into(),
            prompt: "Write a conventional commit".into(),
            ..Default::default()
        });
        // Custom styles only count once they have a prompt and a name.
        assert_eq!(alt_style_range(&settings).as_deref(), Some("Alt+1–6"));

        // Claiming Alt+1 claims the whole Alt+N family, so the style switcher yields.
        settings.hotkeys.app.copy_numbered = "Alt+1".into();
        assert_eq!(alt_style_range(&settings), None);

        settings.hotkeys.app.copy_numbered = "Ctrl+1".into();
        settings.services.enabled = vec!["dictionary".into()];
        assert_eq!(alt_style_range(&settings), None);
    }
}
