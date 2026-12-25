use super::*;
use crate::{
    app::{ModelList, SettingsTab, SettingsUi, TestState},
    config::{self, AppSceneRule, BackdropStyle, CustomLlmStyle, ReplacementPolicy, Settings},
    languages, naming, platform,
    translate::{self, Service},
    updater::{self, UpdateState},
};
use gpui_kit::component::{scroll::ScrollableElement, switch::Switch, tooltip::Tooltip};

fn edit(
    model: &Entity<GlosynApp>,
    f: impl Fn(&mut SettingsUi) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    action(model, move |m| {
        if let Some(s) = &mut m.settings_ui {
            f(s);
        }
    })
}

pub(super) fn proxy_status_label() -> String {
    if let Some(url) = platform::system_proxy_url() {
        format!("网络：系统代理 ({})", redact_proxy(&url))
    } else if platform::has_env_proxy() {
        "网络：环境变量代理".into()
    } else {
        "网络：直连模式".into()
    }
}

fn redact_proxy(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    match rest.split_once('@') {
        Some((creds, host)) if creds.contains(':') => format!("{scheme}://{host}"),
        _ => url.to_owned(),
    }
}

fn service_reorder_stays_on_draft(m: &GlosynApp, service: Option<&str>) -> bool {
    let draft_diverged = m.settings_ui.as_ref().is_some_and(|ui| {
        ui.draft.services.custom != m.settings.services.custom
            || ui.draft.services.order != m.settings.services.order
    });
    draft_diverged || service.is_some_and(|name| m.settings.services.resolve(name).is_none())
}

fn connection_status(test: &TestState, cx: &App) -> (&'static str, Hsla) {
    if test.running {
        ("正在测试", cx.theme().accent_foreground)
    } else if test.ok {
        ("连接成功", cx.theme().success)
    } else {
        ("测试失败", cx.theme().danger)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeneralGroup {
    Appearance,
    Popup,
    Storage,
    Selection,
    Preprocess,
    Style,
    Scene,
    Naming,
}

impl GeneralGroup {
    fn search_haystack(self) -> &'static str {
        match self {
            Self::Appearance => {
                "界面外观 外观 主题 深色 浅色 跟随系统 字号 缩放 窗口材质 纯净 云母 mica 亚克力 acrylic 材质 背景 theme appearance scale backdrop material 新手引导 onboarding 重新显示"
            }
            Self::Popup => {
                "翻译与浮窗 翻译 浮窗 母语 常用外语 目标语言 语言方向 义项 词典默认显示义项数 自动翻译 停止输入 延迟 合并离线与在线词典为精编卡 合并词典 精编卡 merge dictionary 有道在线发音 发音 划词翻译默认使用极简浮窗 极简 截图翻译使用极简浮窗 截图 ocr 仅取字 截图识别语言 固定窗口 自动跟随划词 固定 跟随 失焦 自动收起 全屏勿扰 开机自动启动 启动 autostart"
            }
            Self::Storage => {
                "本地存储与词库 本地存储 词库 历史 保存本地查询历史 清空未收藏 生词本 语境生词本 语境 anki ankiconnect 同步 牌组 deck 闪卡 导出 配置目录 词库目录 存储 目录 路径 storage history vocabulary context folder path"
            }
            Self::Selection => {
                "划词与替换 划词 替换 直接替换 原地替换 写回 selection replace replacement direct"
            }
            Self::Preprocess => {
                "原文预处理 预处理 标识符 拆分 自动拆分代码标识符 markdown 标记 代码注释 注释 断行 合并多余断行 preprocess identifier markdown comments newline"
            }
            Self::Style => {
                "翻译风格与术语表 翻译风格 风格 大模型 llm 模型 润色 提示词 prompt 自定义快捷风格 自定义风格 术语表 术语 glossary style llm polish"
            }
            Self::Scene => {
                "应用场景与偏好 场景 应用场景 规则 前景应用 自动切换 翻译场景 应用进程 ide 终端 pdf 浏览器 聊天 软件 scene rule app preset"
            }
            Self::Naming => {
                "开发者标识符转换 开发者 标识符 命名 命名转换 驼峰 小驼峰 大驼峰 下划线 常量 短横线 camel snake kebab constant naming format 复制格式"
            }
        }
    }
}

/// Interchangeable keywords: Chinese labels, English abbreviations and common synonyms.
const SEARCH_SYNONYMS: &[&[&str]] = &[
    &[
        "ocr",
        "截图",
        "识图",
        "文字识别",
        "提字",
        "提取文字",
        "识别",
        "screenshot",
        "snip",
    ],
    &[
        "llm",
        "大模型",
        "模型",
        "风格",
        "润色",
        "提示词",
        "prompt",
        "polish",
        "style",
    ],
    &[
        "api",
        "接口",
        "密钥",
        "key",
        "凭据",
        "token",
        "自定义服务",
        "openai",
    ],
    &[
        "mica",
        "云母",
        "材质",
        "窗口材质",
        "背景",
        "毛玻璃",
        "透明",
        "亚克力",
        "acrylic",
        "backdrop",
    ],
    &[
        "anki",
        "ankiconnect",
        "制卡",
        "语境",
        "fsrs",
        "生词本",
        "闪卡",
        "单词",
        "词汇",
        "词表",
        "vocabulary",
    ],
    &["proxy", "代理", "网络", "直连"],
    &["hotkey", "快捷键", "按键", "键位", "组合键", "shortcut"],
    &[
        "theme", "主题", "外观", "深色", "浅色", "暗色", "亮色", "dark", "light",
    ],
    &[
        "dictionary",
        "dict",
        "词典",
        "字典",
        "义项",
        "释义",
        "离线",
        "ecdict",
    ],
    &[
        "pronunciation",
        "朗读",
        "发音",
        "语音",
        "tts",
        "voice",
        "audio",
    ],
    &["history", "历史", "记录"],
    &[
        "storage",
        "存储",
        "目录",
        "路径",
        "数据目录",
        "词库目录",
        "文件夹",
        "folder",
        "path",
    ],
    &["glossary", "术语", "术语表", "专有名词"],
    &["preprocess", "预处理", "断行", "注释", "markdown"],
    &["identifier", "标识符", "拆分", "split"],
    &[
        "replace",
        "replacement",
        "替换",
        "原地替换",
        "写回",
        "direct",
    ],
    &[
        "naming",
        "命名",
        "命名转换",
        "驼峰",
        "蛇形",
        "短横线",
        "camel",
        "snake",
        "kebab",
        "constant",
    ],
    &["autostart", "startup", "开机", "启动", "自启"],
    &["scale", "缩放", "字号", "大小", "字体大小", "zoom", "dpi"],
    &["scene", "场景", "应用规则", "前景", "应用偏好"],
    &["update", "更新", "升级", "版本", "release"],
    &[
        "diagnostics",
        "诊断",
        "日志",
        "排查",
        "log",
        "probe",
        "探针",
    ],
    &[
        "language",
        "语言",
        "母语",
        "外语",
        "目标语言",
        "direction",
        "pair",
    ],
];

fn query_terms(token: &str) -> Vec<String> {
    let mut terms = vec![token.to_owned()];
    for group in SEARCH_SYNONYMS {
        if group.contains(&token) {
            for alias in *group {
                if !terms.iter().any(|term| term == alias) {
                    terms.push((*alias).to_owned());
                }
            }
        }
    }
    terms
}

/// Case-insensitive keyword filter: every whitespace-separated query token must
/// match one of its synonyms inside `haystack`. An empty query matches everything.
fn matches_setting_query(query: &str, haystack: &str) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let haystack = haystack.to_lowercase();
    tokens.iter().all(|token| {
        query_terms(token)
            .iter()
            .any(|term| haystack.contains(term.as_str()))
    })
}

fn general_group_visible(group: GeneralGroup, query: &str) -> bool {
    matches_setting_query(query, group.search_haystack())
}

const ABOUT_BRAND_SEARCH: &str = "关于 关于本应用 应用信息 应用 glosyn github 项目 发布页 releases 许可证 license mit gpui rustc 版本信息 whats new changelog";
const ABOUT_UPDATE_SEARCH: &str = "版本更新 版本 更新 升级 检查更新 自动更新 预览版 pre-release prerelease 下载加速 镜像 下载 发布 重启 跳过 校验 启动";
const ABOUT_DIAG_SEARCH: &str = "故障排查与诊断 故障 排查 诊断 日志 diagnostics logging 探针 兼容性 应用 采样 导出诊断报告 复制摘要 探测窗口";

fn tab_label(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General => "通用",
        SettingsTab::Services => "翻译服务",
        SettingsTab::Hotkeys => "快捷键",
        SettingsTab::About => "关于",
    }
}

fn tab_haystack(tab: SettingsTab) -> String {
    match tab {
        SettingsTab::General => [
            GeneralGroup::Appearance,
            GeneralGroup::Popup,
            GeneralGroup::Storage,
            GeneralGroup::Selection,
            GeneralGroup::Preprocess,
            GeneralGroup::Style,
            GeneralGroup::Scene,
            GeneralGroup::Naming,
        ]
        .into_iter()
        .map(GeneralGroup::search_haystack)
        .collect::<Vec<_>>()
        .join(" "),
        SettingsTab::Services => "翻译服务 服务 引擎 接口 api 密钥 key 凭据 令牌 token 模型 llm 大模型 openai 兼容 自定义服务 代理 网络 系统代理 直连 测试连接 状态 离线 本地 词典 词库 有道 百度 谷歌 腾讯 火山引擎 智谱 硅基流动 deepseek ollama lm studio openrouter azure deepl google bilibili".into(),
        SettingsTab::Hotkeys => "快捷键 按键 键位 组合键 绑定 触发 hotkey shortcut ctrl alt shift 全局快捷键 打开翻译面板 划词翻译 翻译并替换选区 截图翻译 切换极简模式 浮窗快捷键 复制首选译文 按序号复制译文 固定浮窗 打开历史与生词本 输入与划词 划词 微图标 徽章 双击 ctrl 免打扰 排除应用 应用名单 提交 录音 恢复默认".into(),
        SettingsTab::About => format!("{ABOUT_BRAND_SEARCH} {ABOUT_UPDATE_SEARCH} {ABOUT_DIAG_SEARCH}"),
    }
}

fn other_tab_matches(current: SettingsTab, query: &str) -> Vec<SettingsTab> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    [
        SettingsTab::General,
        SettingsTab::Services,
        SettingsTab::Hotkeys,
        SettingsTab::About,
    ]
    .into_iter()
    .filter(|&tab| tab != current && matches_setting_query(query, &tab_haystack(tab)))
    .collect()
}

fn search_jump_strip(
    current: SettingsTab,
    query: &str,
    model: &Entity<GlosynApp>,
    cx: &App,
) -> Option<Div> {
    let tabs = other_tab_matches(current, query);
    if tabs.is_empty() {
        return None;
    }
    let mut strip = row().flex_wrap().gap_1().child(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child("其他页面匹配："),
    );
    for tab in tabs {
        strip = strip.child(
            command(
                ("search-jump", tab as usize),
                format!("前往「{}」", tab_label(tab)),
            )
            .ghost()
            .on_click(action(model, move |m| {
                if let Some(s) = &mut m.settings_ui {
                    s.tab = tab;
                    s.recording = None;
                }
            })),
        );
    }
    Some(strip)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServiceTone {
    Ready,
    NeedsConfig,
    Local,
    Disabled,
}

fn service_tone(enabled: bool, local_offline: bool, needs_config: bool) -> ServiceTone {
    if !enabled {
        ServiceTone::Disabled
    } else if local_offline {
        ServiceTone::Local
    } else if needs_config {
        ServiceTone::NeedsConfig
    } else {
        ServiceTone::Ready
    }
}

fn service_tone_color(tone: ServiceTone, cx: &App) -> Hsla {
    match tone {
        ServiceTone::Ready => cx.theme().success,
        ServiceTone::NeedsConfig => rgb(0xc98719).into(),
        ServiceTone::Local => rgb(0x0ea5e9).into(),
        ServiceTone::Disabled => cx.theme().muted_foreground,
    }
}

fn service_keywords(service: Service) -> &'static str {
    match service {
        Service::IndexTranslate => {
            "bilibili index-translate 2b 9b 35b 模型 model 免密钥 网页 在线 视频 字幕 translate"
        }
        Service::Google => "google 谷歌 免费 翻译 google-cloud translation",
        Service::SiliconFlow => "siliconflow 硅基流动 大模型 llm 模型 api 密钥",
        Service::Zhipu => "zhipu 智谱 glm 大模型 llm 模型 api 密钥",
        Service::Baidu => "baidu 百度翻译 百度 通用 领域 翻译 api 密钥",
        Service::Volcengine => "volcengine 火山引擎 火山 翻译 api 密钥",
        Service::DeepL => "deepl 翻译 高精度 专业 api 密钥",
        Service::OpenAI => {
            "openai 兼容 大模型 llm gpt 模型 接口地址 api 密钥 自定义 deepseek ollama 润色"
        }
        Service::Tencent => "tencent 腾讯云 腾讯 翻译 api 密钥",
        Service::Youdao => "youdao 有道智云 有道 翻译 api 密钥",
        Service::YoudaoWeb => "youdao 有道网页 有道 网页 词典 免密钥",
        Service::Azure => "azure 微软 认知 翻译 api 密钥",
        Service::Dictionary => "dictionary 离线词典 离线 词典 字典 本地 词库 ecdict 查词 生词本",
        Service::Custom(_) => {
            "custom 自定义服务 自定义 openai 兼容 大模型 llm 模型 接口地址 api 密钥 deepseek ollama openrouter"
        }
        Service::SavedResult => "history 历史译文 历史 记录",
    }
}

fn service_matches_query(query: &str, service: Service, label: &str, status: &str) -> bool {
    let haystack = format!(
        "{label} {} {status} {}",
        service.name(),
        service_keywords(service)
    );
    matches_setting_query(query, &haystack)
}

const GLOBAL_HOTKEY_SEARCH: &str = "全局快捷键 全局 触发 快捷键 恢复默认 重置 hotkey shortcut";
const PANEL_HOTKEY_SEARCH: &str = "浮窗快捷键 浮窗 快捷键 hotkey shortcut";
const INPUT_HOTKEY_SEARCH: &str = "输入与划词 输入 划词 提交 ctrl+enter ctrl enter 双击 ctrl 微图标 徽章 光标 i-beam ibeam 免打扰 排除应用 应用名单 快捷键 按键 组合键";

fn hotkey_binding_matches(
    query: &str,
    group_search: &str,
    id: &str,
    label: &str,
    combo: &str,
) -> bool {
    let haystack = format!("{group_search} {label} {id} {combo}");
    matches_setting_query(query, &haystack)
}

fn setting(label: &str, control: impl IntoElement) -> Div {
    row()
        .flex_wrap()
        .justify_between()
        .min_h(px(48.))
        .py(px(10.))
        .child(div().flex_1().min_w(rems(7.)).child(label.to_owned()))
        .child(control)
}

fn page() -> Div {
    v_flex().px(px(24.)).py(px(14.)).gap(px(21.))
}

fn group(heading: impl IntoElement, rows: impl IntoIterator<Item = Div>, cx: &App) -> Div {
    let mut card = style::surface(cx).flex().flex_col().px(px(15.)).py(px(3.));
    for (i, row) in rows.into_iter().enumerate() {
        card = card.child(row.when(i > 0, |r| r.border_t_1().border_color(cx.theme().border)));
    }
    v_flex()
        .gap(px(6.))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(heading),
        )
        .child(card)
}

fn segments<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(&'static str, T)],
    current: T,
    model: &Entity<GlosynApp>,
    set: fn(&mut GlosynApp, T),
    cx: &App,
) -> Div {
    let mut strip = row()
        .gap_0()
        .p(px(3.))
        .rounded(px(8.))
        .bg(cx.theme().sidebar);
    for (i, &(label, value)) in options.iter().enumerate() {
        let active = current == value;
        let variant = ButtonCustomVariant::new(cx)
            .color(if active {
                cx.theme().popover
            } else {
                transparent_black()
            })
            .foreground(if active {
                cx.theme().foreground
            } else {
                cx.theme().muted_foreground
            })
            .hover(cx.theme().secondary_hover);
        strip = strip.child(
            command((id, i), label)
                .custom(variant)
                .px_2()
                .h(px(28.))
                .when(active, |b| {
                    b.bg(cx.theme().popover)
                        .border_1()
                        .border_color(cx.theme().input)
                })
                .on_click(action(model, move |m| set(m, value))),
        );
    }
    strip
}

fn switch(
    model: &Entity<GlosynApp>,
    id: impl Into<ElementId>,
    label: &'static str,
    on: bool,
    set: impl Fn(&mut Settings, bool) + 'static,
) -> Switch {
    let model = model.clone();
    Switch::new(id)
        .accessibility_label(label)
        .checked(on)
        .on_click(move |v, _, cx| {
            model.update(cx, |m, _| {
                if let Some(s) = &mut m.settings_ui {
                    set(&mut s.draft, *v);
                }
                m.wake.send();
            })
        })
}
fn toggle(
    model: &Entity<GlosynApp>,
    label: &'static str,
    on: bool,
    set: impl Fn(&mut Settings, bool) + 'static,
) -> Div {
    setting(label, switch(model, label, label, on, set))
}
/// A switch saved and applied immediately, without going through the draft.
fn instant_switch(
    model: &Entity<GlosynApp>,
    id: impl Into<ElementId>,
    label: &'static str,
    on: bool,
    set: impl Fn(&mut Settings, bool) + 'static,
) -> Switch {
    let model = model.clone();
    Switch::new(id)
        .accessibility_label(label)
        .checked(on)
        .on_click(move |v, _, cx| {
            let value = *v;
            model.update(cx, |m, _| {
                m.apply_instant_setting(|s| set(s, value));
            });
        })
}
fn instant_toggle(
    model: &Entity<GlosynApp>,
    label: &'static str,
    on: bool,
    set: impl Fn(&mut Settings, bool) + 'static,
) -> Div {
    setting(label, instant_switch(model, label, label, on, set))
}
/// Preset templates offered by the "add custom service" menu:
/// (menu label, service name, base URL, default model, fetch models after adding).
const CUSTOM_SERVICE_PRESETS: &[(&str, &str, &str, &str, bool)] = &[
    (
        "DeepSeek",
        "DeepSeek",
        "https://api.deepseek.com/v1",
        "deepseek-chat",
        false,
    ),
    (
        "Ollama（本机）",
        "Ollama",
        "http://localhost:11434/v1",
        "qwen2.5:7b",
        true,
    ),
    (
        "LM Studio（本机）",
        "LM Studio",
        "http://localhost:1234/v1",
        "",
        true,
    ),
    (
        "OpenRouter",
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        "openai/gpt-4o-mini",
        false,
    ),
    ("自定义 OpenAI 兼容", "自定义服务", "", "", false),
];

#[derive(Clone)]
struct ServiceDrag {
    service: String,
    label: String,
}
impl Render for ServiceDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        style::surface(cx)
            .px_3()
            .py_1()
            .shadow_sm()
            .text_sm()
            .child(self.label.clone())
    }
}

fn service_drop_targets(model: &Entity<GlosynApp>, index: usize) -> Div {
    let half = |after: bool| {
        let model = model.clone();
        div()
            .flex_1()
            .drag_over::<ServiceDrag>(move |s, _, _, cx| {
                (if after {
                    s.border_b_2()
                } else {
                    s.border_t_2()
                })
                .border_color(cx.theme().primary)
            })
            .on_drop(move |drag: &ServiceDrag, _, cx| {
                model.update(cx, |m, _| {
                    if service_reorder_stays_on_draft(m, Some(&drag.service)) {
                        if let Some(s) = &mut m.settings_ui {
                            s.draft
                                .services
                                .move_service(&drag.service, index + usize::from(after));
                            m.wake.send();
                        }
                    } else {
                        m.apply_instant_setting(|s| {
                            s.services
                                .move_service(&drag.service, index + usize::from(after));
                        });
                    }
                });
            })
    };
    v_flex()
        .absolute()
        .inset_0()
        .child(half(false))
        .child(half(true))
}

impl Panel {
    pub(super) fn confirm_settings_close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.clone();
        if window.has_active_dialog(cx) {
            return;
        }
        window.open_dialog(cx, move |dialog, _, _| {
            let buttons = row()
                .w_full()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(
                    command("discard", "放弃更改")
                        .danger()
                        .outline()
                        .flex_shrink_0()
                        .on_click(action(&model, GlosynApp::close_settings)),
                )
                .child(
                    command("continue-edit", "继续编辑")
                        .flex_shrink_0()
                        .on_click({
                            let model = model.clone();
                            move |_, w, cx| {
                                model.update(cx, |m, _| m.cancel_settings_close());
                                w.close_dialog(cx);
                            }
                        }),
                )
                .child(
                    command("save-close", "保存并关闭")
                        .primary()
                        .flex_shrink_0()
                        .on_click({
                            let model = model.clone();
                            move |_, w, cx| {
                                model.update(cx, |m, _| m.save_and_close_settings());
                                w.close_dialog(cx);
                            }
                        }),
                );
            dialog
                .centered()
                .w(px(394.))
                .close_button(false)
                .overlay_closable(false)
                .title("要保存对设置的修改吗？")
                .footer(buttons)
                .on_ok({
                    let model = model.clone();
                    move |_, _, cx| {
                        model.update(cx, |m, _| m.save_and_close_settings());
                        true
                    }
                })
                .on_close(action(&model, GlosynApp::cancel_settings_close))
        });
    }

    #[cfg(test)]
    pub(crate) fn glossary_controls(&self) -> (Entity<TextareaState>, ScrollHandle) {
        (
            self.textareas["glossary"].0.clone(),
            self.settings_scroll_handle(SettingsTab::General),
        )
    }

    #[cfg(test)]
    pub(crate) fn settings_scroll_handle(&self, tab: SettingsTab) -> ScrollHandle {
        self.settings_scroll[&tab].clone()
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // `set_value` does not emit `InputEvent::Change`, so notify the panel directly.
        let editor = self
            .fields
            .get("settings-search")
            .map(|(editor, _, _)| editor.clone());
        if let Some(editor) = editor {
            editor.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.model.update(cx, |m, _| m.wake.send());
        cx.notify();
    }

    fn search_empty_state(&self, tab: SettingsTab, query: &str, cx: &mut Context<Self>) -> Div {
        let other_tabs = other_tab_matches(tab, query);
        let mut empty = v_flex()
            .w_full()
            .items_center()
            .gap_2()
            .py(px(42.))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("没有找到与「{}」匹配的设置项", query.trim())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("试试「外观」「OCR」「代理」「术语」「快捷键」等关键词"),
            )
            .child(
                row().gap_2().pt_1().child(
                    command("search-empty-clear", "清除搜索")
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx))),
                ),
            );
        if !other_tabs.is_empty() {
            let mut jumps = row().flex_wrap().justify_center().gap_1().pt_2().child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("在其他页面找到相关设置："),
            );
            for target in other_tabs {
                jumps = jumps.child(
                    command(
                        ("search-empty-jump", target as usize),
                        format!("前往「{}」", tab_label(target)),
                    )
                    .ghost()
                    .on_click(action(&self.model, move |m| {
                        if let Some(s) = &mut m.settings_ui {
                            s.tab = target;
                            s.recording = None;
                        }
                    })),
                );
            }
            empty = empty.child(jumps);
        }
        page().child(empty)
    }

    pub(super) fn settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let model = self.model.clone();
        let Some(s) = model.read(cx).settings_ui.clone() else {
            return div();
        };
        let scale = model.read(cx).active_ui_scale();
        let narrow = window.viewport_size().width < px(610. * scale);
        let scroll = self.settings_scroll.entry(s.tab).or_default().clone();
        let mut tabs = v_flex()
            .w(px(if narrow { 52. } else { 192. } * scale))
            .h_full()
            .flex_shrink_0()
            .bg(cx.theme().sidebar)
            .px(px(if narrow { 6. } else { 14. }))
            .py(px(16.))
            .gap_1()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .mb(px(12.))
                    .gap_2()
                    .child(style::logo(model.read(cx).dark, 26.))
                    .when(narrow, |r| r.justify_center())
                    .when(!narrow, |r| {
                        r.child(div().text_size(px(14.5 * scale)).child("Glosyn"))
                    })
                    .window_control_area(WindowControlArea::Drag),
            );
        let mut heading = "";
        // General groups appearance, popups, offline storage, and text preprocessing.
        for (label, icon, tab) in [
            ("通用", "sliders-horizontal", SettingsTab::General),
            ("翻译服务", "layout-grid", SettingsTab::Services),
            ("快捷键", "keyboard", SettingsTab::Hotkeys),
            ("关于", "info", SettingsTab::About),
        ] {
            let active = s.tab == tab;
            if active {
                heading = label;
            }
            tabs = tabs.child(
                row()
                    .id(label)
                    .h(px(34.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .gap_2()
                    .px_1()
                    .when(active, |r| {
                        r.bg(cx.theme().accent)
                            .text_color(cx.theme().accent_foreground)
                    })
                    .when(!active, |r| {
                        r.text_color(cx.theme().muted_foreground)
                            .hover(|st| st.bg(cx.theme().secondary_hover))
                    })
                    .child(
                        div()
                            .w(px(3.))
                            .h(px(18.))
                            .rounded_full()
                            .when(active, |d| d.bg(cx.theme().primary)),
                    )
                    .child(Icon::empty().path(format!("icons/{icon}.svg")).small())
                    .when(!narrow, |r| r.child(label).child(div().flex_1()))
                    .when(narrow, |r| {
                        r.justify_center()
                            .gap_1()
                            .tooltip(move |w, cx| Tooltip::new(label).build(w, cx))
                    })
                    .when(!narrow && tab == SettingsTab::Services, |r| {
                        r.child(
                            div()
                                .mr_1()
                                .px_1()
                                .rounded(px(4.))
                                .bg(cx.theme().secondary)
                                .text_xs()
                                .font_family("Consolas")
                                .child(format!(
                                    "{}/{}",
                                    s.draft.services.enabled.len(),
                                    s.draft.services.order.len()
                                )),
                        )
                    })
                    .on_click(edit(&model, move |s| {
                        s.tab = tab;
                        s.recording = None;
                    })),
            );
        }
        tabs = tabs
            .child(div().flex_1().window_control_area(WindowControlArea::Drag))
            .when(!narrow, |tabs| {
                tabs.child(
                    row()
                        .pt_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .font_family("Consolas")
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "v{} ({})",
                            env!("CARGO_PKG_VERSION"),
                            env!("GLOSYN_GIT_HASH")
                        ))
                        .child(div().flex_1())
                        .child("MIT"),
                )
            });
        let search_value = self
            .fields
            .get("settings-search")
            .map(|(editor, _, _)| editor.read(cx).value().to_string())
            .unwrap_or_default();
        let search_input = self.field(
            "settings-search".into(),
            search_value.clone(),
            FieldKind::Text("搜索设置（外观、代理、OCR、快捷键）"),
            window,
            cx,
            |_, _| {},
        );
        let query = search_value.trim().to_owned();
        let body = match s.tab {
            SettingsTab::General => self.general(&s, window, cx, &query),
            SettingsTab::Services => self.services(&s, window, cx, &query),
            SettingsTab::Hotkeys => self.hotkeys(&s, window, cx, &query),
            SettingsTab::About => self.about(&s, window, cx, &query),
        };
        let changed = s.has_unsaved_changes();
        let latest_test = s.tests.iter().max_by_key(|(_, test)| test.request_id);
        let status = if let Some(error) = &s.error {
            div().text_color(cx.theme().danger).child(error.clone())
        } else if let Some(n) = &model.read(cx).notice {
            div().child(notice(n, cx))
        } else if changed {
            row()
                .min_w_0()
                .flex_wrap()
                .gap_2()
                .child(style::dot(rgb(0xf59e0b).into()))
                .child("有未保存的草稿变更")
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("编辑完密钥、自定义服务、存储路径或术语后点击「保存设置」"),
                )
        } else if s.tab == SettingsTab::Services
            && let Some((service, test)) = latest_test
        {
            let (label, color) = connection_status(test, cx);
            row().min_w_0().gap_2().child(style::dot(color)).child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(format!("{label} · {}", service.label(&s.draft.services))),
            )
        } else {
            row().gap_2().child(style::dot(cx.theme().success)).child(
                if s.saved_at.is_some() && s.manual_save {
                    "已保存"
                } else if s.saved_at.is_some() {
                    "已自动保存"
                } else {
                    "更改即自动保存"
                },
            )
        };
        let footer_button = |id, label| command(id, label).flex_shrink_0().h(rems(2.15)).px_3();
        let actions = row()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .max_w_full()
            .child(footer_button("cancel", "关闭").on_click(action(&model, GlosynApp::close_panel)))
            .when(changed, |r| {
                r.child(
                    footer_button("save", "保存设置")
                        .primary()
                        .on_click(action(&model, GlosynApp::save_settings)),
                )
            });
        let footer = row()
            .flex_shrink_0()
            .flex_wrap()
            .justify_between()
            .gap_2()
            .px_4()
            .py_2()
            .bg(cx.theme().sidebar)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(status.max_w_full().when(s.error.is_some(), |d| d.w_full()))
            .child(actions.ml_auto());
        h_flex().size_full().items_start().child(tabs).child(
            v_flex()
                .flex_1()
                .h_full()
                .min_w_0()
                .child(
                    row()
                        .pl(px(24.))
                        .pr_3()
                        .flex_shrink_0()
                        .gap_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            row()
                                .flex_1()
                                .min_w_0()
                                .h(rems(3.4))
                                .window_control_area(WindowControlArea::Drag)
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(16.5 * scale))
                                        .child(heading),
                                ),
                        )
                        .child(
                            row()
                                .gap_1()
                                .w(px(if narrow { 150. } else { 268. }))
                                .mr_1()
                                .child(div().flex_1().min_w_0().child(search_input))
                                .when(!search_value.is_empty(), |r| {
                                    r.child(
                                        tool("settings-search-clear", "x", "清除搜索").on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.clear_search(window, cx)
                                            }),
                                        ),
                                    )
                                }),
                        )
                        .child(self.cheatsheet_button(cx))
                        .child(
                            tool("minimize", "minus", "最小化")
                                .on_click(|_, window, _| window.minimize_window()),
                        )
                        .child(
                            tool("close", "x", "关闭设置")
                                .on_click(action(&model, GlosynApp::close_panel)),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .min_h_0()
                        .flex_1()
                        .child(
                            div()
                                .id(format!("settings-scroll-{:?}", s.tab))
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .child(body),
                        )
                        .vertical_scrollbar(&scroll),
                )
                .children(
                    self.clipboard_recovery_controls(cx)
                        .map(|controls| controls.px_4().py_2()),
                )
                .child(footer),
        )
    }

    fn general(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> Div {
        let m = self.model.clone();
        let d = &s.draft;
        let theme = segments(
            "theme",
            &[
                ("深色", Some(true)),
                ("浅色", Some(false)),
                ("跟随系统", None),
            ],
            d.dark_mode,
            &m,
            |m, v| m.apply_instant_setting(|s| s.dark_mode = v),
            cx,
        );
        let scale = segments(
            "scale",
            &[("125%", 1.22), ("110%", 1.10), ("100%", 1.), ("90%", 0.92)],
            d.ui_scale,
            &m,
            |m, v| m.apply_instant_setting(|s| s.ui_scale = v),
            cx,
        );
        let material = segments(
            "backdrop",
            &[
                ("纯净", BackdropStyle::Solid),
                ("云母 Mica", BackdropStyle::Mica),
                ("亚克力 Acrylic", BackdropStyle::Acrylic),
            ],
            d.backdrop_style,
            &m,
            |m, v| m.apply_instant_setting(|s| s.backdrop_style = v),
            cx,
        );
        let mut material_row = v_flex().child(setting("窗口材质", material));
        if d.backdrop_style != BackdropStyle::Solid {
            if !platform::supports_system_backdrop() {
                material_row = material_row.child(
                    div()
                        .pb_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("当前 Windows 版本不支持云母 / 亚克力，将保持纯净背景。"),
                );
            } else if !platform::system_transparency_enabled() {
                material_row = material_row.child(
                    row()
                        .pb_2()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Windows 系统「透明效果」已关闭，当前将回退为纯净背景。"),
                        )
                        .child(
                            command("open-win-transparency", "打开系统设置")
                                .ghost()
                                .text_xs()
                                .on_click(|_, _, cx| cx.open_url("ms-settings:colors")),
                        ),
                );
            }
        }
        let mut appearance_rows = vec![
            setting("外观主题", theme),
            setting("界面字号缩放", scale),
            material_row,
        ];
        if d.onboarding_dismissed {
            appearance_rows.push(setting(
                "新手引导",
                row()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("已隐藏"),
                    )
                    .child(
                        command("show-onboarding", "重新显示新手引导")
                            .ghost()
                            .on_click(action(&m, |m| {
                                m.apply_instant_setting(|s| s.onboarding_dismissed = false)
                            })),
                    ),
            ));
        }
        let appearance = group("界面外观", appearance_rows, cx);
        let language_control = |id: &'static str, value: &str, set: fn(&mut Settings, &str)| {
            div()
                .w(px(156.))
                .bg(cx.theme().secondary)
                .rounded(px(6.))
                .child(choice(
                    command(id, languages::name(value)),
                    languages::list()
                        .into_iter()
                        .map(|l| (l.clone(), languages::name(&l).into()))
                        .collect(),
                    value.into(),
                    &m,
                    move |m, value| m.apply_instant_setting(|s| set(s, value)),
                ))
        };
        let direction = if let Some(pair) = &d.language_pair {
            v_flex()
                .child(setting(
                    "母语",
                    language_control("native", &pair.native, |d, v| {
                        if let Some(pair) = &mut d.language_pair {
                            pair.native = v.into();
                        }
                    }),
                ))
                .child(setting(
                    "常用外语",
                    language_control("foreign", &pair.foreign, |d, v| {
                        if let Some(pair) = &mut d.language_pair {
                            pair.foreign = v.into();
                        }
                    }),
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("母语译为常用外语，其他语言译为母语。"),
                )
        } else {
            v_flex()
                .child(setting(
                    "默认目标语言",
                    language_control("target", &d.target_language, |d, v| {
                        d.target_language = v.into()
                    }),
                ))
                .child(setting(
                    "智能双向翻译",
                    command("set-languages", "设置母语与常用外语").on_click(action(&m, |m| {
                        m.apply_instant_setting(|s| {
                            s.language_pair =
                                Some(languages::LanguagePair::suggested(&s.target_language));
                        });
                    })),
                ))
        };
        let senses = segments(
            "senses",
            &[
                ("全部", 0),
                ("5", 5),
                ("4", 4),
                ("3", 3),
                ("2", 2),
                ("1", 1),
            ],
            d.dict_sense_limit,
            &m,
            |m, v| m.apply_instant_setting(|s| s.dict_sense_limit = v),
            cx,
        );
        let delay = segments(
            "auto-translate",
            &[
                ("关闭", 0),
                ("350 ms", 350),
                ("650 ms", 650),
                ("1 s", 1000),
                ("1.5 s", 1500),
            ],
            d.auto_translate_ms,
            &m,
            |m, v| m.apply_instant_setting(|s| s.auto_translate_ms = v),
            cx,
        );
        let translation = group(
            "翻译与浮窗",
            [
                direction,
                setting("词典默认显示义项数", senses),
                setting("停止输入后自动翻译", delay),
                instant_toggle(
                    &m,
                    "合并离线与在线词典为精编卡",
                    d.merge_dictionary_cards,
                    |s, v| s.merge_dictionary_cards = v,
                ),
                instant_toggle(&m, "有道在线发音", d.online_pronunciation, |s, v| {
                    s.online_pronunciation = v
                }),
                instant_toggle(
                    &m,
                    "划词翻译默认使用极简浮窗",
                    d.minimal_translation,
                    |s, v| s.minimal_translation = v,
                ),
                instant_toggle(
                    &m,
                    "截图翻译使用极简浮窗（Ctrl 框选仅取字）",
                    d.screenshot_minimal(),
                    |s, v| s.ocr_minimal = Some(v),
                ),
                setting(
                    "截图识别语言",
                    div()
                        .w(px(176.))
                        .bg(cx.theme().secondary)
                        .rounded(px(6.))
                        .child(choice(
                            command("ocr-lang", m.read(cx).ocr_language_display()),
                            s.ocr_languages.clone(),
                            d.ocr_language.clone(),
                            &m,
                            |m, value| m.apply_instant_setting(|s| s.ocr_language = value.into()),
                        )),
                ),
                instant_toggle(
                    &m,
                    "固定窗口时自动跟随划词",
                    d.pin_follow_selection,
                    |s, v| s.pin_follow_selection = v,
                ),
                instant_toggle(
                    &m,
                    "失焦后自动收起浮窗",
                    d.bubble.auto_hide,
                    |s, v| s.bubble.auto_hide = v,
                ),
                instant_toggle(&m, "全屏勿扰模式", d.fullscreen_dnd, |s, v| {
                    s.fullscreen_dnd = v
                }),
                toggle(&m, "开机自动启动", d.open_at_login, |d, v| {
                    d.open_at_login = v
                }),
            ],
            cx,
        );
        let replacement = group(
            "划词与替换",
            [v_flex()
                .child(instant_toggle(
                    &m,
                    "方向明确且可验证选区时直接替换",
                    d.direct_replacement,
                    |s, v| s.direct_replacement = v,
                ))
                .child(
                    div()
                        .pb_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("仅在语言方向明确且目标选区可验证写回时直接替换原文；不确定时仍会先展示预览。"),
                )],
            cx,
        );
        let style_choices: Vec<(String, String)> = translate::all_style_codes(d)
            .into_iter()
            .map(|code| {
                let label = translate::style_label(&code, d);
                (code, label)
            })
            .collect();
        let profile = choice(
            command("profile", translate::style_label(&d.llm_profile, d)),
            style_choices.clone(),
            d.llm_profile.clone(),
            &m,
            |m, v| {
                if m.settings_ui.as_ref().is_some_and(|ui| {
                    ui.draft.custom_styles != m.settings.custom_styles
                        || v.starts_with("custom:")
                            && !m
                                .settings
                                .custom_styles
                                .iter()
                                .any(|style| style.code() == v)
                }) {
                    if let Some(ui) = &mut m.settings_ui {
                        ui.draft.llm_profile = v.into();
                    }
                } else {
                    m.apply_instant_setting(|s| s.llm_profile = v.into());
                }
            },
        );
        // Source-text preprocessors applied before sending requests to translators
        // (translation results automatically render Markdown in the UI):
        // - auto_split: splits camelCase / snake_case / kebab-case identifiers into natural words.
        // - strip_markdown: removes source Markdown syntax markers while preserving prose and code.
        // - strip_code_comments: strips `//`, `/* */`, and leading `#` comment delimiters while keeping text & URLs.
        // - flatten_newlines: merges intra-paragraph hard line wraps while keeping blank-line paragraphs.
        let preprocess = group(
            "原文预处理",
            [
                instant_toggle(
                    &m,
                    "自动拆分代码标识符",
                    d.identifier.auto_split,
                    |s, v| s.identifier.auto_split = v,
                ),
                instant_toggle(
                    &m,
                    "清理原文 Markdown 标记",
                    d.identifier.strip_markdown,
                    |s, v| s.identifier.strip_markdown = v,
                ),
                instant_toggle(
                    &m,
                    "剥离代码注释符号",
                    d.identifier.strip_code_comments,
                    |s, v| s.identifier.strip_code_comments = v,
                ),
                instant_toggle(
                    &m,
                    "合并多余断行",
                    d.identifier.flatten_newlines,
                    |s, v| s.identifier.flatten_newlines = v,
                ),
            ],
            cx,
        );
        let mut styles = row().flex_wrap();
        for style in naming::styles() {
            styles = styles.child(
                command(style, naming::label(style))
                    .selected(d.copy_formats.iter().any(|s| s == style))
                    .on_click(action(&m, move |m| {
                        m.apply_instant_setting(|s| toggle_name(&mut s.copy_formats, style));
                    })),
            );
        }
        let glossary = self.field(
            "glossary".into(),
            d.glossary.clone(),
            FieldKind::Multiline("swapchain = 交换链\nViewport = 视口\nWebGPU"),
            w,
            cx,
            |m, v| {
                if let Some(s) = &mut m.settings_ui {
                    s.draft.glossary = v;
                }
            },
        );
        let custom_styles_section = self.custom_styles_editor(d, w, cx);
        let terms = group(
            "翻译风格与术语表",
            [
                setting("默认翻译风格", profile),
                custom_styles_section,
                v_flex()
                    .py_2()
                    .gap_1()
                    .child("自定义术语表")
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("每行一条：source = target，或仅填原文保留不译"),
                    )
                    .child(glossary),
            ],
            cx,
        );
        let scene_rules_section = self.scene_rules_group(d, &style_choices, w, cx);
        let history = &m.read(cx).history;
        let history_row = row()
            .min_h(px(48.))
            .child("保存本地查询历史")
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "记录 {} / 生词 {}",
                        history.entries.len(),
                        history.starred_count()
                    )),
            )
            .child(div().flex_1())
            .when(!history.entries.is_empty(), |r| {
                r.child(
                    command("clear-unstarred", "清空未收藏")
                        .disabled(history.unstarred_count() == 0)
                        .on_click(action(&m, |m| {
                            m.clear_unstarred_history();
                        })),
                )
            })
            .child(switch(
                &m,
                "history-enabled",
                "保存本地查询历史",
                d.history_enabled,
                |d, v| d.history_enabled = v,
            ));
        let (anki_testing, anki_status, anki_decks, anki_models) = {
            let app = m.read(cx);
            (
                app.anki_testing,
                app.anki_status.clone(),
                app.anki_decks.clone(),
                app.anki_models.clone(),
            )
        };
        let context_vocab_row = v_flex()
            .child(instant_toggle(
                &m,
                "启用语境生词本（可选）",
                d.context_vocab_enabled,
                |s, v| s.context_vocab_enabled = v,
            ))
            .child(
                div()
                    .pb_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("开启后在生词本中启用 FSRS 闪卡抽查、高频查词提醒与语境原句展示；关闭时保持简洁词表。"),
            );
        let mut anki_section = v_flex()
            .child(instant_toggle(
                &m,
                "接入本地 Anki（AnkiConnect）",
                d.anki.enabled,
                |s, v| s.anki.enabled = v,
            ))
            .child(
                div()
                    .pb_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("通过本机 AnkiConnect 插件（默认 127.0.0.1:8765）一键制卡同步，不经任何云端。"),
            );
        if d.anki.enabled {
            let endpoint_input = self.field(
                "anki-endpoint".into(),
                d.anki.endpoint.clone(),
                FieldKind::Text(config::DEFAULT_ANKI_ENDPOINT),
                w,
                cx,
                |m, v| {
                    if let Some(s) = &mut m.settings_ui {
                        s.draft.anki.endpoint = v;
                    }
                },
            );
            let deck_input = self.field(
                "anki-deck".into(),
                d.anki.deck.clone(),
                FieldKind::Text(config::DEFAULT_ANKI_DECK),
                w,
                cx,
                |m, v| {
                    if let Some(s) = &mut m.settings_ui {
                        s.draft.anki.deck = v;
                    }
                },
            );
            let model_input = self.field(
                "anki-model".into(),
                d.anki.model.clone(),
                FieldKind::Text(config::DEFAULT_ANKI_MODEL),
                w,
                cx,
                |m, v| {
                    if let Some(s) = &mut m.settings_ui {
                        s.draft.anki.model = v;
                    }
                },
            );
            let tags_input = self.field(
                "anki-tags".into(),
                d.anki.tags.clone(),
                FieldKind::Text(config::DEFAULT_ANKI_TAGS),
                w,
                cx,
                |m, v| {
                    if let Some(s) = &mut m.settings_ui {
                        s.draft.anki.tags = v;
                    }
                },
            );
            anki_section = anki_section.child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .mb_2()
                    .rounded(px(8.))
                    .bg(cx.theme().muted)
                    .child(
                        row()
                            .gap_2()
                            .child(div().w(px(76.)).text_xs().child("接口地址"))
                            .child(div().flex_1().child(endpoint_input)),
                    )
                    .child(
                        row()
                            .gap_2()
                            .child(div().w(px(76.)).text_xs().child("牌组 / 模板"))
                            .child(div().flex_1().child(deck_input))
                            .child(div().flex_1().child(model_input)),
                    )
                    .child(
                        row()
                            .gap_2()
                            .child(div().w(px(76.)).text_xs().child("卡片标签"))
                            .child(div().flex_1().child(tags_input))
                            .child(
                                command(
                                    "test-anki",
                                    if anki_testing {
                                        "测试中…"
                                    } else {
                                        "测试连接"
                                    },
                                )
                                .disabled(anki_testing)
                                .on_click(action(&m, GlosynApp::test_anki_connection)),
                            ),
                    )
                    .when_some(anki_status, |box_div, (ok, msg)| {
                        box_div.child(
                            div()
                                .text_xs()
                                .text_color(if ok {
                                    cx.theme().success
                                } else {
                                    cx.theme().danger
                                })
                                .child(msg),
                        )
                    })
                    .when(!anki_decks.is_empty(), |box_div| {
                        let current_deck = d.anki.effective_deck().to_owned();
                        let mut picks = row().flex_wrap().gap_1().child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("可用牌组"),
                        );
                        for (idx, deck) in anki_decks.iter().take(6).enumerate() {
                            let active = current_deck == *deck;
                            let pick = deck.clone();
                            picks = picks.child(
                                command(format!("anki-deck-pick-{idx}"), deck.clone())
                                    .ghost()
                                    .selected(active)
                                    .on_click(action(&m, move |app| {
                                        if let Some(ui) = &mut app.settings_ui {
                                            ui.draft.anki.deck = pick.clone();
                                        }
                                    })),
                            );
                        }
                        box_div.child(picks)
                    })
                    .when(!anki_models.is_empty(), |box_div| {
                        let current_model = d.anki.effective_model().to_owned();
                        let mut picks = row().flex_wrap().gap_1().child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("可用模板"),
                        );
                        for (idx, card_model) in anki_models.iter().take(6).enumerate() {
                            let active = current_model == *card_model;
                            let pick = card_model.clone();
                            picks = picks.child(
                                command(format!("anki-model-pick-{idx}"), card_model.clone())
                                    .ghost()
                                    .selected(active)
                                    .on_click(action(&m, move |app| {
                                        if let Some(ui) = &mut app.settings_ui {
                                            ui.draft.anki.model = pick.clone();
                                        }
                                    })),
                            );
                        }
                        box_div.child(picks)
                    }),
            );
        }
        let storage = group(
            "本地存储与词库",
            [
                history_row,
                context_vocab_row,
                anki_section,
                self.storage_row(s, false, cx),
                self.storage_row(s, true, cx),
            ],
            cx,
        );
        let naming_group = group("开发者标识符转换", [styles.py_2()], cx);
        let searching = !query.trim().is_empty();
        let mut body = page();
        if searching && let Some(strip) = search_jump_strip(SettingsTab::General, query, &m, cx) {
            body = body.child(strip);
        }
        let groups = [
            (GeneralGroup::Appearance, appearance),
            (GeneralGroup::Popup, translation),
            (GeneralGroup::Storage, storage),
            (GeneralGroup::Selection, replacement),
            (GeneralGroup::Preprocess, preprocess),
            (GeneralGroup::Style, terms),
            (GeneralGroup::Scene, scene_rules_section),
            (GeneralGroup::Naming, naming_group),
        ];
        let mut shown = 0usize;
        for (id, content) in groups {
            if general_group_visible(id, query) {
                shown += 1;
                body = body.child(content);
            }
        }
        if shown == 0 {
            return page().child(self.search_empty_state(SettingsTab::General, query, cx));
        }
        body
    }

    fn custom_styles_editor(
        &mut self,
        d: &Settings,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let m = self.model.clone();
        let can_add = d.custom_styles.len() < config::MAX_CUSTOM_STYLES;
        let mut section = v_flex().py_2().gap_2().child(
            row()
                .items_center()
                .child(
                    v_flex().flex_1().min_w_0().child("自定义快捷风格").child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("最多 4 个，保存后显示在浮窗风格栏并支持 Alt+6..9 快捷切换"),
                    ),
                )
                .child(
                    command("add-custom-style", "+ 添加风格")
                        .disabled(!can_add)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let id = uuid::Uuid::new_v4();
                            this.expanded_custom_style = Some(id);
                            this.model.update(cx, |m, _| {
                                if let Some(s) = &mut m.settings_ui
                                    && s.draft.custom_styles.len() < config::MAX_CUSTOM_STYLES
                                {
                                    let idx = s.draft.custom_styles.len() + 1;
                                    s.draft.custom_styles.push(CustomLlmStyle {
                                        id,
                                        name: format!("自定义风格 {idx}"),
                                        short_label: format!("风格{idx}"),
                                        prompt: String::new(),
                                    });
                                    m.wake.send();
                                }
                            });
                            cx.notify();
                        })),
                ),
        );
        for style in &d.custom_styles {
            let id = style.id;
            let expanded = self.expanded_custom_style == Some(id);
            let display_name = if style.name.trim().is_empty() {
                "未命名风格".to_owned()
            } else {
                style.name.clone()
            };
            let badge = if style.short_label.trim().is_empty() {
                display_name.chars().take(4).collect::<String>()
            } else {
                style.short_label.clone()
            };
            let mut card = v_flex()
                .gap_2()
                .p_2()
                .rounded(px(8.))
                .bg(cx.theme().muted)
                .child(
                    row()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().child(display_name))
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(cx.theme().secondary)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(badge),
                        )
                        .child(
                            command(
                                format!("toggle-custom-style-{id}"),
                                if expanded { "收起" } else { "编辑" },
                            )
                            .ghost()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.expanded_custom_style = (!expanded).then_some(id);
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            tool(format!("del-custom-style-{id}"), "x", "删除风格").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if this.expanded_custom_style == Some(id) {
                                        this.expanded_custom_style = None;
                                    }
                                    this.model.update(cx, |m, _| {
                                        if let Some(s) = &mut m.settings_ui {
                                            let code = format!("custom:{id}");
                                            s.draft.custom_styles.retain(|item| item.id != id);
                                            if s.draft.llm_profile == code {
                                                s.draft.llm_profile = "standard".into();
                                            }
                                            for rule in &mut s.draft.app_scene_rules {
                                                if rule.llm_profile == code {
                                                    rule.llm_profile.clear();
                                                }
                                            }
                                            m.wake.send();
                                        }
                                    });
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            if expanded {
                let name_input = self.field(
                    format!("custom-style-name-{id}"),
                    style.name.clone(),
                    FieldKind::Text("如：Commit 规范英文 / 高情商回复"),
                    w,
                    cx,
                    move |m, v| {
                        if let Some(s) = &mut m.settings_ui
                            && let Some(item) =
                                s.draft.custom_styles.iter_mut().find(|item| item.id == id)
                        {
                            item.name = v;
                        }
                    },
                );
                let short_input = self.field(
                    format!("custom-style-short-{id}"),
                    style.short_label.clone(),
                    FieldKind::Text("浮窗按钮简称（最多 4 字，如 Commit）"),
                    w,
                    cx,
                    move |m, v| {
                        if let Some(s) = &mut m.settings_ui
                            && let Some(item) =
                                s.draft.custom_styles.iter_mut().find(|item| item.id == id)
                        {
                            item.short_label = v;
                        }
                    },
                );
                let prompt_input = self.field(
                    format!("custom-style-prompt-{id}"),
                    style.prompt.clone(),
                    FieldKind::Multiline(
                        "附加给大模型的风格指令，例如：改写为简洁规范的 Conventional Commit 英文消息，只输出一行结果。",
                    ),
                    w,
                    cx,
                    move |m, v| {
                        if let Some(s) = &mut m.settings_ui
                            && let Some(item) =
                                s.draft.custom_styles.iter_mut().find(|item| item.id == id)
                        {
                            item.prompt = v;
                        }
                    },
                );
                card = card
                    .child(
                        row()
                            .gap_2()
                            .child(v_flex().flex_1().gap_1().child("名称").child(name_input))
                            .child(
                                v_flex()
                                    .w(px(150.))
                                    .gap_1()
                                    .child("简称")
                                    .child(short_input),
                            ),
                    )
                    .child(v_flex().gap_1().child("提示词指令").child(prompt_input));
            }
            section = section.child(card);
        }
        let _ = m;
        section
    }

    fn scene_rules_group(
        &mut self,
        d: &Settings,
        style_choices: &[(String, String)],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let m = self.model.clone();
        let mut rows = vec![instant_toggle(
            &m,
            "按前景应用自动切换翻译场景",
            d.app_scene_presets,
            |s, v| s.app_scene_presets = v,
        )];
        if d.app_scene_presets {
            let last_app = m.read(cx).last_external_app_name();
            let mut body = v_flex().py_2().gap_2().child(
                row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "内置：IDE/终端（技术+去注释）· PDF/浏览器PDF（学术+合并断行）· 聊天软件（地道）。自定义规则优先匹配。",
                            ),
                    )
                    .child(
                        command("add-scene-rule", "+ 添加规则").on_click(cx.listener({
                            let last_app = last_app.clone();
                            move |this, _, _, cx| {
                                let id = uuid::Uuid::new_v4();
                                this.expanded_scene_rule = Some(id);
                                let default_app = last_app.clone().unwrap_or_default();
                                this.model.update(cx, |m, _| {
                                    if let Some(s) = &mut m.settings_ui {
                                        s.draft.app_scene_rules.push(AppSceneRule {
                                            id,
                                            app_pattern: default_app,
                                            label: "自定义场景".into(),
                                            llm_profile: String::new(),
                                            target_language: String::new(),
                                            strip_code_comments: None,
                                            flatten_newlines: None,
                                            replacement_policy: ReplacementPolicy::Auto,
                                            enabled: true,
                                        });
                                        m.wake.send();
                                    }
                                });
                                cx.notify();
                            }
                        })),
                    ),
            );
            let mut rule_style_opts = vec![(String::new(), "跟随默认风格".into())];
            rule_style_opts.extend(style_choices.iter().cloned());
            let mut lang_opts = vec![(String::new(), "按全局母语/外语自动".into())];
            lang_opts.extend(
                languages::list()
                    .into_iter()
                    .map(|code| (code.clone(), languages::name(&code).into())),
            );
            let policy_opts = vec![
                ("auto".to_owned(), "自动（遵循全局设置）".to_owned()),
                ("always_preview".to_owned(), "总是先预览再写回".to_owned()),
                ("copy_only".to_owned(), "仅复制不写回".to_owned()),
            ];
            let tri_opts = vec![
                ("inherit".to_owned(), "沿用全局".to_owned()),
                ("on".to_owned(), "强制开启".to_owned()),
                ("off".to_owned(), "强制关闭".to_owned()),
            ];
            let tri_code = |opt: Option<bool>| match opt {
                None => "inherit",
                Some(true) => "on",
                Some(false) => "off",
            };
            let tri_label = |opt: Option<bool>| match opt {
                None => "沿用全局",
                Some(true) => "强制开启",
                Some(false) => "强制关闭",
            };
            let policy_code = |p: ReplacementPolicy| match p {
                ReplacementPolicy::Auto => "auto",
                ReplacementPolicy::AlwaysPreview => "always_preview",
                ReplacementPolicy::CopyOnly => "copy_only",
            };
            let policy_label = |p: ReplacementPolicy| match p {
                ReplacementPolicy::Auto => "自动",
                ReplacementPolicy::AlwaysPreview => "总是预览",
                ReplacementPolicy::CopyOnly => "仅复制",
            };

            for rule in &d.app_scene_rules {
                let id = rule.id;
                let expanded = self.expanded_scene_rule == Some(id);
                let title_text = if rule.label.trim().is_empty() {
                    "未命名规则".to_owned()
                } else {
                    rule.label.clone()
                };
                let app_summary = if rule.app_pattern.trim().is_empty() {
                    "未填进程名".to_owned()
                } else {
                    rule.app_pattern.clone()
                };
                let mut card = v_flex()
                    .gap_2()
                    .p_2()
                    .rounded(px(8.))
                    .bg(cx.theme().muted)
                    .child(
                        row()
                            .items_center()
                            .gap_2()
                            .child(switch(
                                &m,
                                format!("scene-enabled-{id}"),
                                "启用应用规则",
                                rule.enabled,
                                move |settings, v| {
                                    if let Some(item) = settings
                                        .app_scene_rules
                                        .iter_mut()
                                        .find(|item| item.id == id)
                                    {
                                        item.enabled = v;
                                    }
                                },
                            ))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(title_text))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(app_summary),
                                    ),
                            )
                            .child(
                                command(
                                    format!("toggle-scene-rule-{id}"),
                                    if expanded { "收起" } else { "编辑" },
                                )
                                .ghost()
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.expanded_scene_rule = (!expanded).then_some(id);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                tool(format!("del-scene-rule-{id}"), "x", "删除规则").on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        if this.expanded_scene_rule == Some(id) {
                                            this.expanded_scene_rule = None;
                                        }
                                        this.model.update(cx, |m, _| {
                                            if let Some(s) = &mut m.settings_ui {
                                                s.draft
                                                    .app_scene_rules
                                                    .retain(|item| item.id != id);
                                                m.wake.send();
                                            }
                                        });
                                        cx.notify();
                                    }),
                                ),
                            ),
                    );
                if expanded {
                    let app_input = self.field(
                        format!("scene-app-{id}"),
                        rule.app_pattern.clone(),
                        FieldKind::Text("如：code.exe, cursor.exe（逗号分隔）"),
                        w,
                        cx,
                        move |m, v| {
                            if let Some(s) = &mut m.settings_ui
                                && let Some(item) = s
                                    .draft
                                    .app_scene_rules
                                    .iter_mut()
                                    .find(|item| item.id == id)
                            {
                                item.app_pattern = v;
                            }
                        },
                    );
                    let label_input = self.field(
                        format!("scene-label-{id}"),
                        rule.label.clone(),
                        FieldKind::Text("如：代码评审 / 英文邮件"),
                        w,
                        cx,
                        move |m, v| {
                            if let Some(s) = &mut m.settings_ui
                                && let Some(item) = s
                                    .draft
                                    .app_scene_rules
                                    .iter_mut()
                                    .find(|item| item.id == id)
                            {
                                item.label = v;
                            }
                        },
                    );
                    let style_label = if rule.llm_profile.is_empty() {
                        "跟随默认风格".to_owned()
                    } else {
                        translate::style_label(&rule.llm_profile, d)
                    };
                    let lang_label = if rule.target_language.is_empty() {
                        "按全局语言对自动".to_owned()
                    } else {
                        languages::name(&rule.target_language).to_owned()
                    };
                    let style_picker = choice(
                        command(format!("scene-style-{id}"), style_label),
                        rule_style_opts.clone(),
                        rule.llm_profile.clone(),
                        &m,
                        move |m, v| {
                            if let Some(s) = &mut m.settings_ui
                                && let Some(item) = s
                                    .draft
                                    .app_scene_rules
                                    .iter_mut()
                                    .find(|item| item.id == id)
                            {
                                item.llm_profile = v.into();
                            }
                        },
                    );
                    let lang_picker = choice(
                        command(format!("scene-lang-{id}"), lang_label),
                        lang_opts.clone(),
                        rule.target_language.clone(),
                        &m,
                        move |m, v| {
                            if let Some(s) = &mut m.settings_ui
                                && let Some(item) = s
                                    .draft
                                    .app_scene_rules
                                    .iter_mut()
                                    .find(|item| item.id == id)
                            {
                                item.target_language = v.into();
                            }
                        },
                    );
                    let policy_picker = choice(
                        command(
                            format!("scene-policy-{id}"),
                            policy_label(rule.replacement_policy),
                        ),
                        policy_opts.clone(),
                        policy_code(rule.replacement_policy).to_owned(),
                        &m,
                        move |m, v| {
                            if let Some(s) = &mut m.settings_ui
                                && let Some(item) = s
                                    .draft
                                    .app_scene_rules
                                    .iter_mut()
                                    .find(|item| item.id == id)
                            {
                                item.replacement_policy = match v {
                                    "always_preview" => ReplacementPolicy::AlwaysPreview,
                                    "copy_only" => ReplacementPolicy::CopyOnly,
                                    _ => ReplacementPolicy::Auto,
                                };
                            }
                        },
                    );
                    let comments_picker = choice(
                        command(
                            format!("scene-comments-{id}"),
                            tri_label(rule.strip_code_comments),
                        ),
                        tri_opts.clone(),
                        tri_code(rule.strip_code_comments).to_owned(),
                        &m,
                        move |m, v| {
                            if let Some(s) = &mut m.settings_ui
                                && let Some(item) = s
                                    .draft
                                    .app_scene_rules
                                    .iter_mut()
                                    .find(|item| item.id == id)
                            {
                                item.strip_code_comments = match v {
                                    "on" => Some(true),
                                    "off" => Some(false),
                                    _ => None,
                                };
                            }
                        },
                    );
                    let newlines_picker = choice(
                        command(
                            format!("scene-newlines-{id}"),
                            tri_label(rule.flatten_newlines),
                        ),
                        tri_opts.clone(),
                        tri_code(rule.flatten_newlines).to_owned(),
                        &m,
                        move |m, v| {
                            if let Some(s) = &mut m.settings_ui
                                && let Some(item) = s
                                    .draft
                                    .app_scene_rules
                                    .iter_mut()
                                    .find(|item| item.id == id)
                            {
                                item.flatten_newlines = match v {
                                    "on" => Some(true),
                                    "off" => Some(false),
                                    _ => None,
                                };
                            }
                        },
                    );
                    card = card
                        .child(
                            row()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(row().items_center().child("应用进程名").when_some(
                                            last_app.clone(),
                                            |r, exe| {
                                                r.child(div().flex_1()).child(
                                                    command(
                                                        format!("scene-fill-last-{id}"),
                                                        format!("填入 {exe}"),
                                                    )
                                                    .ghost()
                                                    .on_click(action(&m, move |m| {
                                                        if let Some(s) = &mut m.settings_ui
                                                            && let Some(item) = s
                                                                .draft
                                                                .app_scene_rules
                                                                .iter_mut()
                                                                .find(|item| item.id == id)
                                                        {
                                                            item.app_pattern.clone_from(&exe);
                                                        }
                                                    })),
                                                )
                                            },
                                        ))
                                        .child(app_input),
                                )
                                .child(
                                    v_flex()
                                        .w(px(150.))
                                        .gap_1()
                                        .child("场景标签")
                                        .child(label_input),
                                ),
                        )
                        .child(
                            row()
                                .flex_wrap()
                                .gap_2()
                                .child(row().gap_1().child("风格").child(style_picker))
                                .child(row().gap_1().child("目标语").child(lang_picker))
                                .child(row().gap_1().child("替换策略").child(policy_picker)),
                        )
                        .child(
                            row()
                                .flex_wrap()
                                .gap_2()
                                .child(row().gap_1().child("去注释").child(comments_picker))
                                .child(row().gap_1().child("合断行").child(newlines_picker)),
                        );
                }
                body = body.child(card);
            }
            rows.push(body);
        }
        group("应用场景与偏好", rows, cx)
    }

    fn storage_row(&self, s: &SettingsUi, dictionary: bool, cx: &App) -> Div {
        let paths = &s.storage_draft;
        let (label, current, customized) = if dictionary {
            (
                "本地词库目录",
                paths.effective_dictionary_dir(),
                !paths.dictionary_dir.is_empty(),
            )
        } else {
            (
                "本地配置目录",
                paths.effective_data_dir(),
                !paths.data_dir.is_empty(),
            )
        };
        let path = current.display().to_string();
        let open = current.clone();
        let detail = if dictionary && !customized {
            "跟随配置目录".to_owned()
        } else {
            path.clone()
        };
        let controls = row()
            .flex_wrap()
            .justify_end()
            .when(customized, |r| {
                r.child(
                    command(
                        format!("reset-{label}"),
                        if dictionary { "跟随配置" } else { "默认" },
                    )
                    .on_click(action(&self.model, move |m| {
                        if dictionary {
                            if let Some(s) = &mut m.settings_ui {
                                s.storage_draft.dictionary_dir.clear();
                            }
                            return;
                        }
                        m.reset_storage_dir_to_default();
                    })),
                )
            })
            .when(!dictionary || customized, |r| {
                r.child(
                    command(format!("copy-{label}"), "复制")
                        .on_click(action(&self.model, move |m| {
                            m.copy_text(&path, "目录已复制")
                        })),
                )
            })
            .child(
                command(format!("open-{label}"), "打开")
                    .on_click(move |_, _, _| platform::open_dir(&open)),
            )
            .child(command(format!("choose-{label}"), "更改…").on_click(action(
                &self.model,
                move |m| {
                    let Some(path) =
                        platform::pick_folder(platform::main_window(), Some(&current), label)
                    else {
                        return;
                    };
                    let Some(s) = &mut m.settings_ui else { return };
                    if dictionary {
                        s.storage_draft.dictionary_dir = path.display().to_string();
                        return;
                    }
                    match config::load_from(&path.join("settings.json")) {
                        Ok(existing) => {
                            s.storage_draft.data_dir = path.display().to_string();
                            s.error = None;
                            if let Some(settings) = existing {
                                s.tests.clear();
                                s.model_lists.clear();
                                m.dark = settings.dark_mode.unwrap_or_else(platform::is_dark_mode);
                                s.draft = settings;
                                m.window_revision += 1;
                            }
                        }
                        Err(err) => s.error = Some(err),
                    }
                },
            )));
        row()
            .py_2()
            .flex_wrap()
            .gap_2()
            .child(
                v_flex().flex_1().min_w(rems(8.)).child(label).child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail),
                ),
            )
            .child(controls.ml_auto())
    }

    fn services(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> Div {
        let model = self.model.clone();
        let list = &s.draft.services;
        let scroll = &self.settings_scroll[&SettingsTab::Services];
        let dragging = cx.has_active_drag();
        let mouse = w.mouse_position();
        if dragging
            && scroll.bounds().contains(&mouse)
            && let Some(delta) = gpui_kit::base::AutoScroll::compute_delta(mouse.y, scroll.bounds())
        {
            let offset = scroll.offset();
            let y = (offset.y - delta).clamp(-scroll.max_offset().y, px(0.));
            if y != offset.y {
                scroll.set_offset(point(offset.x, y));
                w.request_animation_frame();
            }
        }
        let scroll = scroll.clone();
        let network = s.proxy_status.clone();
        let menu_model = model.clone();
        let searching = !query.trim().is_empty();
        let network_matches =
            !searching || matches_setting_query(query, "网络 代理 proxy 系统代理 环境变量 直连");
        let mut body = page().gap_2();
        if let Some(strip) = search_jump_strip(SettingsTab::Services, query, &model, cx) {
            body = body.child(strip);
        }
        if network_matches {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(network),
            );
        }
        if !searching {
            body = body.child(
                row()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .flex_1()
                            .child("并发引擎与优先级"),
                    )
                    .child(
                        command("add", "添加自定义服务")
                            .dropdown_caret(true)
                            .dropdown_menu(move |mut menu, _, _| {
                                for &(label, name, base_url, preset_model, fetch) in
                                    CUSTOM_SERVICE_PRESETS
                                {
                                    let model = menu_model.clone();
                                    menu = menu.item(PopupMenuItem::new(label).on_click(action(
                                        &model,
                                        move |m| {
                                            let Some(s) = &mut m.settings_ui else { return };
                                            let svc = s.draft.services.add_custom_preset(
                                                name,
                                                base_url,
                                                preset_model,
                                            );
                                            s.expanded = Some(svc);
                                            s.scroll_to_service = Some(svc);
                                            if fetch {
                                                m.fetch_models(svc);
                                            }
                                        },
                                    )));
                                }
                                menu
                            }),
                    )
                    .child(
                        tool("reset-order", "list-restart", "恢复默认顺序").on_click(action(
                            &model,
                            |m| {
                                if service_reorder_stays_on_draft(m, None) {
                                    if let Some(s) = &mut m.settings_ui {
                                        s.draft.services.order = config::DEFAULT_ORDER
                                            .iter()
                                            .map(|s| s.to_string())
                                            .collect();
                                        s.draft.normalize();
                                    }
                                } else {
                                    m.apply_instant_setting(|s| {
                                        s.services.order = config::DEFAULT_ORDER
                                            .iter()
                                            .map(|s| s.to_string())
                                            .collect();
                                    });
                                }
                            },
                        )),
                    ),
            );
        }
        let mut matched = 0usize;
        for (index, name) in list.order.iter().enumerate() {
            let Some(svc) = list.resolve(name) else {
                continue;
            };
            let keys = svc.required_keys();
            let configured = keys.iter().all(|k| {
                (s.configured.contains(*k) && !s.cleared.contains(*k))
                    || s.creds.get(*k).is_some_and(|v| !v.trim().is_empty())
            });
            let status = match svc {
                Service::Custom(uuid) => {
                    if list.custom.iter().find(|s| s.id == uuid).is_some_and(|s| {
                        !s.name.trim().is_empty()
                            && !s.api.model.trim().is_empty()
                            && s.api.endpoint().is_ok()
                    }) {
                        "OpenAI 兼容"
                    } else {
                        "待配置"
                    }
                }
                Service::Dictionary => "本地离线",
                _ if keys.is_empty() => "免密钥",
                _ if configured => "已配置",
                _ => "需配置",
            };
            let label = svc.label(list);
            if searching && !service_matches_query(query, svc, label, status) {
                continue;
            }
            matched += 1;
            let id = svc.name();
            let on = list.enabled.contains(name);
            let key_up = id.clone();
            let key_down = id.clone();
            let drag = ServiceDrag {
                service: id.clone(),
                label: label.to_owned(),
            };
            let drop_target = |card: Stateful<Div>| {
                card.when(dragging, |card| {
                    card.child(service_drop_targets(&model, index))
                })
            };
            let local_offline = svc == Service::Dictionary;
            let needs_config = match svc {
                Service::Custom(_) => status == "待配置",
                _ => !local_offline && !keys.is_empty() && !configured,
            };
            let tone = service_tone(on, local_offline, needs_config);
            let tone_color = service_tone_color(tone, cx);
            let mut card = style::surface(cx)
                .id(format!("service-{id}"))
                .relative()
                .flex()
                .flex_col()
                .px(px(15.))
                .py_1()
                .gap_1();
            if s.scroll_to_service == Some(svc) {
                let anchor = ScrollAnchor::for_handle(scroll.clone());
                anchor.scroll_to(w, cx);
                card = card.anchor_scroll(Some(anchor));
                self.model.update(cx, |m, _| {
                    if let Some(s) = &mut m.settings_ui {
                        s.scroll_to_service = None;
                    }
                });
            }
            let bilibili_badge = (svc == Service::IndexTranslate).then(|| {
                let active = Service::IndexTranslate.model_name(&list.index_translate.model);
                active
                    .strip_prefix("Index-Translate-")
                    .unwrap_or(active)
                    .to_owned()
            });
            let line = row()
                .min_h(px(45.))
                .child(
                    div()
                        .id(format!("grip-{id}"))
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(rems(2.2))
                        .h(rems(2.6))
                        .flex_shrink_0()
                        .rounded_md()
                        .text_color(cx.theme().muted_foreground)
                        .hover(|s| {
                            s.bg(cx.theme().secondary_hover)
                                .text_color(cx.theme().foreground)
                        })
                        .cursor(CursorStyle::OpenHand)
                        .tooltip(|w, cx| Tooltip::new("拖动调整优先级").build(w, cx))
                        .child(Icon::empty().path("icons/grip-vertical.svg"))
                        .on_drag(drag, |v, _, _, cx| cx.new(|_| v.clone())),
                )
                .child(
                    Switch::new(format!("enable-{id}"))
                        .accessibility_label(svc.label(list).to_owned())
                        .checked(on)
                        .on_click({
                            let key = id.clone();
                            let model = model.clone();
                            move |_, _, cx| {
                                model.update(cx, |m, _| {
                                    if m.settings.services.resolve(&key).is_some() {
                                        m.apply_instant_setting(|s| {
                                            toggle_name(&mut s.services.enabled, &key)
                                        });
                                    } else if let Some(s) = &mut m.settings_ui {
                                        toggle_name(&mut s.draft.services.enabled, &key);
                                        m.wake.send();
                                    }
                                });
                            }
                        }),
                )
                .child(
                    command(format!("expand-{id}"), svc.label(list).to_owned())
                        .ghost()
                        .on_click(edit(&model, move |s| {
                            s.expanded = if s.expanded == Some(svc) {
                                None
                            } else {
                                Some(svc)
                            }
                        })),
                )
                .child(
                    row()
                        .flex_shrink_0()
                        .gap_1()
                        .child(style::dot(tone_color))
                        .child(
                            div()
                                .text_xs()
                                .px_1()
                                .rounded(px(4.))
                                .bg(cx.theme().secondary)
                                .text_color(if tone == ServiceTone::Disabled {
                                    cx.theme().muted_foreground
                                } else {
                                    tone_color
                                })
                                .child(status),
                        ),
                )
                .when_some(bilibili_badge, |line, badge| {
                    line.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_family("Consolas")
                            .px_1()
                            .rounded(px(4.))
                            .bg(cx.theme().secondary)
                            .text_color(cx.theme().muted_foreground)
                            .child(badge),
                    )
                })
                .child(div().flex_1())
                .when_some(s.tests.get(&svc), |line, test| {
                    let (label, color) = connection_status(test, cx);
                    let detail = test.message.clone();
                    line.child(
                        div()
                            .id(format!("test-result-{id}"))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(color.opacity(0.12))
                            .text_xs()
                            .text_color(color)
                            .tooltip(move |w, cx| Tooltip::new(detail.clone()).build(w, cx))
                            .child(style::dot(color))
                            .child(label),
                    )
                })
                .child(
                    tool(format!("up-{id}"), "arrow-up", "上移")
                        .disabled(index == 0)
                        .on_click(action(&model, move |m| {
                            if service_reorder_stays_on_draft(m, Some(&key_up)) {
                                if let Some(s) = &mut m.settings_ui {
                                    s.draft
                                        .services
                                        .move_service(&key_up, index.saturating_sub(1));
                                }
                            } else {
                                m.apply_instant_setting(|s| {
                                    s.services.move_service(&key_up, index.saturating_sub(1))
                                });
                            }
                        })),
                )
                .child(
                    tool(format!("down-{id}"), "arrow-down", "下移")
                        .disabled(index + 1 == list.order.len())
                        .on_click(action(&model, move |m| {
                            if service_reorder_stays_on_draft(m, Some(&key_down)) {
                                if let Some(s) = &mut m.settings_ui {
                                    s.draft.services.move_service(&key_down, index + 2);
                                }
                            } else {
                                m.apply_instant_setting(|s| {
                                    s.services.move_service(&key_down, index + 2)
                                });
                            }
                        })),
                )
                .child(
                    tool(
                        format!("details-{id}"),
                        if s.expanded == Some(svc) {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        "服务配置",
                    )
                    .on_click(edit(&model, move |s| {
                        s.expanded = if s.expanded == Some(svc) {
                            None
                        } else {
                            Some(svc)
                        }
                    })),
                );
            card = card.child(line);
            if s.expanded != Some(svc) {
                body = body.child(drop_target(card));
                continue;
            }
            if let Service::Custom(uuid) = svc
                && let Some(custom) = list.custom.iter().find(|c| c.id == uuid)
            {
                card = card.child(self.service_field(
                    &id,
                    ("名称", "名称"),
                    custom.name.clone(),
                    w,
                    cx,
                    move |s, v| {
                        if let Some(c) = s.draft.services.custom.iter_mut().find(|c| c.id == uuid) {
                            c.name = v;
                        }
                    },
                ));
            }
            let api = match svc {
                Service::OpenAI => Some(&list.openai),
                Service::Custom(uuid) => list.custom.iter().find(|c| c.id == uuid).map(|c| &c.api),
                _ => None,
            };
            if let Some(api) = api {
                card = card.child(self.service_field(
                    &id,
                    ("接口地址", "接口地址"),
                    api.base_url.clone(),
                    w,
                    cx,
                    move |s, v| {
                        if let Some(a) = api_mut(s, svc)
                            && a.base_url != v
                        {
                            a.base_url = v;
                            s.invalidate_service_connection(svc);
                        }
                    },
                ));
            }
            let model_name = match svc {
                Service::IndexTranslate => Some(&list.index_translate.model),
                Service::SiliconFlow => Some(&list.siliconflow.model),
                Service::Zhipu => Some(&list.zhipu.model),
                _ => api.map(|a| &a.model),
            };
            if svc == Service::IndexTranslate {
                let effective = Service::IndexTranslate.model_name(&list.index_translate.model);
                let mut presets = row().flex_wrap().gap_1();
                for &(model_id, preset_label) in config::INDEX_TRANSLATE_MODELS {
                    let active = effective.eq_ignore_ascii_case(model_id);
                    presets = presets.child(
                        command(format!("bilibili-model-{model_id}"), preset_label)
                            .ghost()
                            .h(rems(1.8))
                            .px_2()
                            .selected(active)
                            .on_click(action(&model, move |m| {
                                m.apply_instant_setting(|s| {
                                    s.services.index_translate.model = model_id.into();
                                });
                                if let Some(ui) = &mut m.settings_ui {
                                    ui.tests.remove(&Service::IndexTranslate);
                                }
                            })),
                    );
                }
                card = card.child(
                    row()
                        .child(div().w(px(90.)).child("推荐模型"))
                        .child(div().flex_1().child(presets)),
                );
            }
            if let Some(value) = model_name {
                card = card.child(self.service_field(
                    &id,
                    (
                        "模型",
                        if matches!(svc, Service::Custom(_)) {
                            "模型"
                        } else {
                            svc.model_name("")
                        },
                    ),
                    value.clone(),
                    w,
                    cx,
                    move |s, v| set_service_model(s, svc, &v),
                ));
            }
            if api.is_some() {
                let list = s.model_lists.get(&svc);
                let mut controls = row().flex_wrap().justify_end();
                if let Some(ModelList::Ready(names)) = list {
                    let names = names.clone();
                    let selected = model_name.cloned().unwrap_or_default();
                    let model = model.clone();
                    controls = controls.child(
                        command(
                            format!("models-{id}"),
                            format!("选择模型（{}）", names.len()),
                        )
                        .dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            for name in names.iter() {
                                let value = name.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(name.clone())
                                        .checked(name == &selected)
                                        .on_click(edit(&model, move |s| {
                                            set_service_model(s, svc, &value);
                                        })),
                                );
                            }
                            menu.scrollable(true)
                        }),
                    );
                }
                if let Some(ModelList::Failed(error)) = list {
                    controls = controls.child(
                        div()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(error.clone()),
                    );
                }
                let loading = matches!(list, Some(ModelList::Loading(_)));
                controls = controls.child(
                    command(
                        format!("fetch-models-{id}"),
                        if loading {
                            "获取中…"
                        } else if matches!(list, Some(ModelList::Ready(_))) {
                            "刷新列表"
                        } else {
                            "获取模型"
                        },
                    )
                    .icon(Icon::empty().path("icons/rotate-cw.svg"))
                    .disabled(loading)
                    .on_click(action(&model, move |m| m.fetch_models(svc))),
                );
                card = card.child(controls);
            }
            let mut keys: Vec<String> = svc.required_keys().iter().map(|s| s.to_string()).collect();
            if matches!(svc, Service::Custom(_)) {
                keys = vec![id.clone()];
            }
            if svc == Service::YoudaoWeb {
                keys.extend([
                    crate::keys::YOUDAO_WEB_KEY.into(),
                    crate::keys::YOUDAO_WEB_DICT_KEY.into(),
                ]);
            }
            if svc == Service::Azure && !keys.iter().any(|k| k == crate::keys::AZURE_REGION) {
                keys.push(crate::keys::AZURE_REGION.into());
            }
            for key in keys {
                let visible = s.visible_secrets.contains(&key);
                let field_key = key.clone();
                let show = key.clone();
                let clear = key.clone();
                let value = s.creds.get(&key).cloned().unwrap_or_default();
                let hint = if s.configured.contains(&key) && !s.cleared.contains(&key) {
                    "已保存，输入以替换"
                } else {
                    "未设置"
                };
                let input = self.field(
                    format!("secret-{key}"),
                    value,
                    FieldKind::Secret(hint, !visible),
                    w,
                    cx,
                    move |m, v| {
                        if let Some(s) = &mut m.settings_ui {
                            if s.creds
                                .get(&field_key)
                                .map(String::as_str)
                                .unwrap_or_default()
                                != v
                            {
                                s.invalidate_service_connection(svc);
                            }
                            if !v.is_empty() {
                                s.cleared.remove(&field_key);
                            }
                            s.creds.insert(field_key.clone(), v);
                        }
                    },
                );
                card =
                    card.child(title(key_label(&key))).child(
                        row()
                            .child(div().flex_1().child(input))
                            .child(
                                tool(format!("eye-{key}"), "eye", "显示或隐藏").on_click(edit(
                                    &model,
                                    move |s| {
                                        if !s.visible_secrets.remove(&show) {
                                            s.visible_secrets.insert(show.clone());
                                        }
                                    },
                                )),
                            )
                            .child(tool(format!("clear-{key}"), "trash", "清除凭据").on_click(
                                edit(&model, move |s| {
                                    s.invalidate_service_connection(svc);
                                    s.creds.remove(&clear);
                                    if s.configured.contains(&clear) {
                                        s.cleared.insert(clear.clone());
                                    }
                                }),
                            )),
                    );
            }
            let test = s.tests.get(&svc);
            let running = test.is_some_and(|t| t.running);
            let mut actions = row().flex_wrap().child(
                command(
                    format!("test-{id}"),
                    if running {
                        "正在测试…"
                    } else {
                        "测试连接"
                    },
                )
                .disabled(running)
                .on_click(action(&model, move |m| m.test_service(svc))),
            );
            if let Service::Custom(uuid) = svc {
                actions = actions.child(command(format!("remove-{id}"), "删除服务").on_click(
                    edit(&model, move |s| {
                        s.draft.services.remove_custom(uuid);
                        s.invalidate_service_connection(svc);
                        if s.configured.contains(&svc.name()) {
                            s.cleared.insert(svc.name());
                        }
                        s.creds.remove(&svc.name());
                        s.expanded = None;
                    }),
                ));
            }
            card = card
                .child(actions)
                .when_some(test.filter(|t| !t.running), |card, test| {
                    let (_, color) = connection_status(test, cx);
                    card.child(
                        div()
                            .min_w_0()
                            .w_full()
                            .text_sm()
                            .text_color(color)
                            .child(test.message.clone()),
                    )
                });
            body = body.child(drop_target(card.pb_2()));
        }
        if searching && matched == 0 && !network_matches {
            return page().child(self.search_empty_state(SettingsTab::Services, query, cx));
        }
        body
    }

    fn service_field(
        &mut self,
        id: &str,
        (label, hint): (&'static str, &'static str),
        value: String,
        w: &mut Window,
        cx: &mut Context<Self>,
        set: impl Fn(&mut SettingsUi, String) + 'static,
    ) -> Div {
        let input = self.field(
            format!("{id}-{label}"),
            value,
            FieldKind::Text(hint),
            w,
            cx,
            move |m, v| {
                if let Some(s) = &mut m.settings_ui {
                    set(s, v);
                }
            },
        );
        row()
            .child(div().w(px(90.)).child(label))
            .child(div().flex_1().child(input))
    }

    fn hotkeys(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> Div {
        let m = self.model.clone();
        let hk = &s.draft.hotkeys;
        let searching = !query.trim().is_empty();
        let binding = |id: &'static str, label: &'static str| {
            setting(
                label,
                row()
                    .child(
                        command(
                            id,
                            if s.recording.as_deref() == Some(id) {
                                "等待按键…"
                            } else if hk.raw_combo(id).is_empty() {
                                "未设置"
                            } else {
                                hk.raw_combo(id)
                            }
                            .to_string(),
                        )
                        .w(px(150.))
                        .selected(s.recording.as_deref() == Some(id))
                        .on_click(edit(&m, move |s| s.recording = Some(id.into()))),
                    )
                    .child(switch(
                        &m,
                        format!("enabled-{id}"),
                        label,
                        hk.is_enabled(id),
                        move |d, on| d.hotkeys.set_enabled(id, on),
                    )),
            )
        };
        let defaults = config::HotkeySettings::default();
        let is_default = config::KNOWN_HOTKEY_IDS.iter().all(|id| {
            hk.raw_combo(id) == defaults.raw_combo(id)
                && hk.is_enabled(id) == defaults.is_enabled(id)
        });
        let heading = row().child("全局快捷键").child(div().flex_1()).child(
            command("reset-keys", "恢复默认")
                .disabled(is_default)
                .on_click(edit(&m, move |s| {
                    for id in config::KNOWN_HOTKEY_IDS {
                        if let Some(v) = s.draft.hotkeys.raw_combo_mut(id) {
                            *v = defaults.raw_combo(id).into();
                        }
                        s.draft.hotkeys.set_enabled(id, defaults.is_enabled(id));
                    }
                    s.recording = None;
                })),
        );
        let global: Vec<(&'static str, &'static str)> = crate::app::GLOBAL_SHORTCUTS
            .iter()
            .filter(|&&(id, label, _)| {
                !searching
                    || hotkey_binding_matches(
                        query,
                        GLOBAL_HOTKEY_SEARCH,
                        id,
                        label,
                        hk.raw_combo(id),
                    )
            })
            .map(|&(id, label, _)| (id, label))
            .collect();
        let panel: Vec<(&'static str, &'static str)> = config::PANEL_SHORTCUTS
            .iter()
            .filter(|&&(id, label)| {
                !searching
                    || hotkey_binding_matches(
                        query,
                        PANEL_HOTKEY_SEARCH,
                        id,
                        label,
                        hk.raw_combo(id),
                    )
            })
            .map(|&(id, label)| (id, label))
            .collect();
        let input_matches = !searching || matches_setting_query(query, INPUT_HOTKEY_SEARCH);
        let mut body = page();
        if let Some(strip) = search_jump_strip(SettingsTab::Hotkeys, query, &m, cx) {
            body = body.child(strip);
        }
        let mut shown = 0usize;
        if !global.is_empty() {
            shown += 1;
            body = body.child(group(
                heading,
                global.iter().map(|&(id, label)| binding(id, label)),
                cx,
            ));
        }
        if !panel.is_empty() {
            shown += 1;
            body = body.child(group(
                "浮窗快捷键",
                panel.iter().map(|&(id, label)| binding(id, label)),
                cx,
            ));
        }
        if input_matches {
            shown += 1;
            let excluded = self.field(
                "excluded".into(),
                hk.excluded_apps.clone(),
                FieldKind::Text("Code.exe, WindowsTerminal.exe, devenv.exe"),
                w,
                cx,
                |m, v| {
                    if let Some(s) = &mut m.settings_ui {
                        s.draft.hotkeys.excluded_apps = v;
                    }
                },
            );
            body = body.child(group(
                "输入与划词",
                [
                    instant_toggle(
                        &m,
                        "使用 Ctrl+Enter 提交翻译",
                        hk.app.submit_with_ctrl_enter,
                        |s, v| s.hotkeys.app.submit_with_ctrl_enter = v,
                    ),
                    v_flex()
                        .child(instant_toggle(
                            &m,
                            "双击 Ctrl 划词翻译",
                            hk.double_ctrl,
                            |s, v| s.hotkeys.double_ctrl = v,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("无法检测其他应用是否使用双击 Ctrl；同时触发时，请关闭其中一方，或改用划词组合快捷键。"),
                        ),
                    v_flex()
                        .child(instant_toggle(
                            &m,
                            "划词悬浮微图标",
                            hk.selection_badge,
                            |s, v| s.hotkeys.selection_badge = v,
                        ))
                        .when(hk.selection_badge, |col| {
                            col.child(instant_toggle(
                                &m,
                                "非 UIA 应用文本光标兜底（仅点击微图标时取词）",
                                hk.selection_badge_ibeam,
                                |s, v| s.hotkeys.selection_badge_ibeam = v,
                            ))
                            .child(
                                div()
                                    .pb_2()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("在不支持无障碍接口的应用中，检测到文本光标（I-Beam）拖选或双击时显示微图标；平时不触碰剪贴板，点击后才取词。"),
                            )
                        }),
                    v_flex()
                        .py_2()
                        .gap_1()
                        .child("划词免打扰应用名单")
                        .child(excluded)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("仅在名单中的应用位于前台时停用自动划词，不能解决其他应用的全局手势冲突。"),
                        ),
                ],
                cx,
            ));
        }
        if searching && shown == 0 {
            return page().child(self.search_empty_state(SettingsTab::Hotkeys, query, cx));
        }
        body
    }

    fn about(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> Div {
        let m = self.model.clone();
        let u = &s.draft.update;
        let version = format!(
            "v{} ({})  /  Windows {}  /  MIT License",
            updater::current_version(),
            env!("GLOSYN_GIT_HASH"),
            std::env::consts::ARCH
        );
        let brand = v_flex()
            .items_center()
            .gap_1()
            .child(style::logo(m.read(cx).dark, 50.))
            .child(title("Glosyn").text_size(rems(1.46)))
            .child(
                command("version", version.clone())
                    .tooltip("复制版本信息")
                    .on_click(action(&m, move |m| m.copy_text(&version, "版本信息已复制"))),
            );
        let preset = config::UPDATE_MIRROR_PRESETS
            .iter()
            .find(|(v, _)| u.mirror.eq_ignore_ascii_case(v));
        let mirror = choice(
            command(
                "mirrors",
                preset.map_or("自定义镜像地址", |(_, label)| *label),
            ),
            config::UPDATE_MIRROR_PRESETS
                .iter()
                .map(|(value, label)| (value.to_string(), label.to_string()))
                .chain(std::iter::once((
                    "https://".into(),
                    "自定义镜像地址".into(),
                )))
                .collect(),
            if preset.is_some() {
                preset
                    .map(|(value, _)| (*value).to_owned())
                    .unwrap_or_else(|| u.mirror.clone())
            } else {
                "https://".into()
            },
            &m,
            |m, v| {
                if config::UPDATE_MIRROR_PRESETS
                    .iter()
                    .any(|(preset, _)| preset.eq_ignore_ascii_case(v))
                {
                    m.apply_instant_setting(|s| s.update.mirror = v.into());
                } else if let Some(s) = &mut m.settings_ui {
                    s.draft.update.mirror = v.into();
                }
            },
        );
        let mut rows = vec![
            instant_toggle(
                &m,
                "启动及后台自动检测新版本",
                u.auto_check,
                |s, v| {
                    s.update.auto_check = v;
                    if !v {
                        s.update.auto_update = false;
                    }
                },
            ),
            instant_toggle(
                &m,
                "发现新版本后自动后台下载并等待重启更新",
                u.auto_update,
                |s, v| {
                    s.update.auto_update = v;
                    if v {
                        s.update.auto_check = true;
                    }
                },
            ),
            div()
                .pb_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("自动检查仅探测版本；开启自动更新后会在后台下载并校验，窗口隐藏且无需管理员权限时自动重启生效，否则在此处等待手动重启。"),
            instant_toggle(
                &m,
                "接收预览版更新 (Pre-release)",
                u.include_prerelease,
                |s, v| s.update.include_prerelease = v,
            ),
            setting("下载加速镜像", mirror),
        ];
        if preset.is_none() {
            rows.push(div().py_2().child(self.field(
                "mirror".into(),
                u.mirror.clone(),
                FieldKind::Text("自动、直连或自定义镜像地址"),
                w,
                cx,
                |m, v| {
                    if let Some(s) = &mut m.settings_ui {
                        s.draft.update.mirror = v;
                    }
                },
            )));
        }
        let (state, auto_update_enabled, probe_running, probe_status) = {
            let app = m.read(cx);
            (
                app.update_state.clone(),
                app.settings.update.auto_update,
                app.probe_running,
                app.probe_status.clone(),
            )
        };
        let mut actions = row()
            .child(
                command("check", "检查更新")
                    .disabled(state.is_busy())
                    .on_click(action(&m, |m| m.check_updates(true))),
            )
            .child(
                tool("releases", "external-link", "发布记录")
                    .on_click(|_, _, cx| cx.open_url(updater::RELEASES_PAGE_URL)),
            );
        let status = match &state {
            UpdateState::Idle => format!("当前版本 v{}", updater::current_version()),
            UpdateState::Checking => "正在检查…".into(),
            UpdateState::UpToDate { checked_at } => format!(
                "已是最新版本（{} 分钟前检查）",
                checked_at.elapsed().as_secs() / 60
            ),
            UpdateState::Available(info) => format!("发现新版本 {}", info.tag),
            UpdateState::Downloading { progress, .. } => {
                updater::format_download_status(progress, false)
            }
            UpdateState::ReadyToRestart { info, staged } => {
                if staged.needs_elevation {
                    format!(
                        "新版本 {} 已就绪（安装目录需管理员权限，请点击「重启更新」并确认 UAC）",
                        info.tag
                    )
                } else if auto_update_enabled {
                    format!(
                        "新版本 {} 已就绪（关闭窗口后自动重启生效，或立即点击「重启更新」）",
                        info.tag
                    )
                } else {
                    format!("新版本 {} 已就绪，点击「重启更新」即可生效", info.tag)
                }
            }
            UpdateState::SavingHistory { .. } => "正在保存历史…".into(),
            UpdateState::Installing => "正在安装…".into(),
            UpdateState::Restarting => "正在重启…".into(),
            UpdateState::Failed { message, .. } => message.clone(),
        };
        let mut release_notes_card: Option<Div> = None;
        if let Some(info) = state.available_info() {
            let html_url = info.html_url.clone();
            let expanded = self.expanded_release_notes;
            let has_notes = !info.notes.trim().is_empty();
            let long_notes =
                has_notes && (info.notes.lines().count() > 8 || info.notes.chars().count() > 260);
            let meta = row()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .px_2()
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(cx.theme().accent)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().accent_foreground)
                        .child(info.tag.clone()),
                )
                .when(info.prerelease, |r| {
                    r.child(
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(rgb(0xc98719).opacity(0.16))
                            .text_xs()
                            .text_color(rgb(0xc98719))
                            .child("预览版"),
                    )
                })
                .when(!info.published_at.is_empty(), |r| {
                    r.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(info.published_at.clone()),
                    )
                })
                .when_some(info.asset_size, |r, size| {
                    r.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(updater::format_bytes(size)),
                    )
                })
                .child(div().flex_1())
                .when(long_notes, |r| {
                    r.child(
                        command(
                            "toggle-release-notes",
                            if expanded { "收起" } else { "展开全部" },
                        )
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.expanded_release_notes = !this.expanded_release_notes;
                            cx.notify();
                        })),
                    )
                })
                .child(
                    command("open-release-url", "完整页面")
                        .ghost()
                        .icon(Icon::empty().path("icons/external-link.svg"))
                        .on_click(move |_, _, cx| cx.open_url(&html_url)),
                );
            let notes_body = if has_notes {
                div()
                    .id("release-notes-body")
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .when(!expanded, |d| d.max_h(px(220.)).overflow_y_scroll())
                    .child(markdown::render_markdown_document(
                        "release-notes-md",
                        &info.notes,
                        cx,
                    ))
            } else {
                div()
                    .id("release-notes-body")
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无在线更新日志，可点击「完整页面」查看 GitHub Release。")
            };
            let mut card = v_flex()
                .my_2()
                .p_3()
                .gap_2()
                .rounded(px(8.))
                .bg(cx.theme().muted)
                .border_1()
                .border_color(cx.theme().border)
                .child(meta)
                .child(notes_body);
            if let Some(hash) = info
                .inline_asset_sha256
                .as_ref()
                .or(info.inline_exe_sha256.as_ref())
            {
                let short_hash: String = hash.chars().take(16).collect();
                let full_hash = hash.clone();
                let asset_label = if info.asset_name.is_empty() {
                    "SHA-256".to_owned()
                } else {
                    info.asset_name.clone()
                };
                card =
                    card.child(
                        row()
                            .pt_1()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                div()
                                    .truncate()
                                    .font_family("Consolas")
                                    .child(format!("{asset_label} · sha256:{short_hash}…")),
                            )
                            .child(div().flex_1())
                            .child(command("copy-release-sha", "复制校验值").ghost().on_click(
                                action(&m, move |m| {
                                    m.copy_text(&full_hash, "SHA-256 校验值已复制")
                                }),
                            )),
                    );
            }
            release_notes_card = Some(card);
            let info = info.clone();
            let tag = info.tag.clone();
            let has_staged_retry = matches!(
                state,
                UpdateState::Failed {
                    staged: Some(_),
                    ..
                }
            );
            if has_staged_retry {
                actions = actions.child(
                    command("retry-install", "重试安装")
                        .primary()
                        .on_click(action(&m, GlosynApp::retry_install_update)),
                );
            }
            if info.asset_url.is_some()
                && !state.is_busy()
                && !matches!(state, UpdateState::ReadyToRestart { .. })
            {
                let label = if has_staged_retry {
                    "重新下载"
                } else if matches!(state, UpdateState::Failed { .. }) {
                    "重试下载"
                } else {
                    "下载更新"
                };
                actions =
                    actions.child(command("download", label).on_click(action(&m, move |m| {
                        m.start_update_download(info.clone(), true)
                    })));
            }
            if matches!(state, UpdateState::Downloading { .. }) {
                actions = actions.child(
                    command("cancel-download", "取消下载")
                        .on_click(action(&m, |m| m.cancel_update_download())),
                );
            }
            actions = actions.child(
                command("skip", "跳过该版本")
                    .disabled(state.is_busy())
                    .on_click(action(&m, move |m| m.skip_update_version(&tag))),
            );
        }
        if matches!(state, UpdateState::ReadyToRestart { .. }) {
            actions = actions.child(
                command("restart", "重启更新")
                    .primary()
                    .on_click(action(&m, |m| m.apply_ready_update(false))),
            );
        }
        let mut status_row = v_flex().gap_1().child(setting(&status, actions));
        if let UpdateState::Downloading { progress, .. } = &state
            && let Some(fraction) = updater::download_fraction(progress)
        {
            status_row = status_row.child(
                div().pb_2().child(
                    div()
                        .h(px(4.))
                        .w_full()
                        .rounded_full()
                        .bg(cx.theme().secondary)
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(cx.theme().primary)
                                .w(relative(fraction.clamp(0.0, 1.0))),
                        ),
                ),
            );
        }
        if let Some(card) = release_notes_card {
            status_row = status_row.child(card);
        }
        rows.insert(0, status_row);

        let diag_group = group(
            "故障排查与诊断",
            [
                v_flex()
                    .child(instant_toggle(
                        &m,
                        "持续写入诊断日志文件（diagnostics.log）",
                        s.draft.diagnostics_logging,
                        |s, v| s.diagnostics_logging = v,
                    ))
                    .child(
                        div()
                            .pb_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("即使关闭也会在内存中保留最近事件供导出；日志默认脱敏，绝不记录 API 密钥、用户原文或剪贴板内容。"),
                    ),
                setting(
                    "导出诊断报告",
                    row()
                        .child(
                            command("copy-diag-summary", "复制摘要")
                                .on_click(action(&m, GlosynApp::copy_diagnostics_summary)),
                        )
                        .child(
                            command("export-diag", "导出诊断日志")
                                .on_click(action(&m, GlosynApp::export_diagnostics_report)),
                        ),
                ),
                v_flex()
                    .child(setting(
                        "应用兼容性探针（3 秒延迟采样）",
                        command(
                            "probe-window",
                            if probe_running {
                                "3 秒采样中…"
                            } else {
                                "探测当前应用"
                            },
                        )
                        .disabled(probe_running)
                        .on_click(action(&m, GlosynApp::start_window_probe)),
                    ))
                    .child(
                        div()
                            .pb_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(probe_status.unwrap_or_else(|| {
                                "点击后在 3 秒内切到异常软件并选中文字，自动记录窗口权限、全屏判定、UIA 树与剪贴板格式供导出分析。".into()
                            })),
                    ),
            ],
            cx,
        );

        let searching = !query.trim().is_empty();
        let show_brand = matches_setting_query(query, ABOUT_BRAND_SEARCH);
        let show_update = matches_setting_query(query, ABOUT_UPDATE_SEARCH);
        let show_diag = matches_setting_query(query, ABOUT_DIAG_SEARCH);
        let mut body = page();
        if let Some(strip) = search_jump_strip(SettingsTab::About, query, &m, cx) {
            body = body.child(strip);
        }
        let mut shown = 0usize;
        if show_brand {
            shown += 1;
            body = body.child(brand).child(
                command("whats-new", "查看本版更新内容")
                    .on_click(action(&m, GlosynApp::open_whats_new)),
            );
        }
        if show_update {
            shown += 1;
            body = body.child(group("版本更新", rows, cx));
        }
        if show_diag {
            shown += 1;
            body = body.child(diag_group);
        }
        if show_brand {
            body = body.child(
                row()
                    .child(
                        command("project", "GitHub 项目")
                            .ghost()
                            .on_click(|_, _, cx| cx.open_url(env!("CARGO_PKG_REPOSITORY"))),
                    )
                    .child(
                        command("release-page", "Releases 版本发布页")
                            .ghost()
                            .on_click(|_, _, cx| cx.open_url(updater::RELEASES_PAGE_URL)),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("GPUI Kit · {}", env!("GLOSYN_RUSTC_VER"))),
                    ),
            );
        }
        if searching && shown == 0 {
            return page().child(self.search_empty_state(SettingsTab::About, query, cx));
        }
        body
    }
}

fn toggle_name(names: &mut Vec<String>, key: &str) {
    if names.iter().any(|n| n == key) {
        names.retain(|n| n != key);
    } else {
        names.push(key.into());
    }
}
fn set_service_model(s: &mut SettingsUi, svc: Service, value: &str) {
    let model = match svc {
        Service::IndexTranslate => &mut s.draft.services.index_translate.model,
        Service::SiliconFlow => &mut s.draft.services.siliconflow.model,
        Service::Zhipu => &mut s.draft.services.zhipu.model,
        _ => {
            let Some(api) = api_mut(s, svc) else { return };
            &mut api.model
        }
    };
    if model != value {
        value.clone_into(model);
        s.tests.remove(&svc);
    }
}

fn api_mut(s: &mut SettingsUi, svc: Service) -> Option<&mut config::OpenAISettings> {
    match svc {
        Service::OpenAI => Some(&mut s.draft.services.openai),
        Service::Custom(id) => s
            .draft
            .services
            .custom
            .iter_mut()
            .find(|c| c.id == id)
            .map(|c| &mut c.api),
        _ => None,
    }
}

fn key_label(name: &str) -> &str {
    use crate::keys::*;
    match name {
        BAIDU_APPID => "百度 App ID",
        TENCENT_SECRET_ID => "腾讯 Secret ID",
        YOUDAO_APP_KEY => "有道应用 ID",
        AZURE_REGION => "Azure 区域",
        VOLCENGINE_ACCESS_KEY => "火山引擎 Access Key",
        YOUDAO_WEB_KEY => "网页翻译签名密钥",
        YOUDAO_WEB_DICT_KEY => "网页词典签名密钥",
        _ => "API 密钥",
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: `use super::*` would also pull in gpui's `#[test]` attribute
    // macro and shadow the built-in test attribute.
    use super::{
        GLOBAL_HOTKEY_SEARCH, GeneralGroup, ServiceTone, general_group_visible,
        hotkey_binding_matches, matches_setting_query, other_tab_matches, service_matches_query,
        service_tone, tab_haystack,
    };
    use crate::{app::SettingsTab, config, translate::Service};

    const GROUPS: [GeneralGroup; 8] = [
        GeneralGroup::Appearance,
        GeneralGroup::Popup,
        GeneralGroup::Storage,
        GeneralGroup::Selection,
        GeneralGroup::Preprocess,
        GeneralGroup::Style,
        GeneralGroup::Scene,
        GeneralGroup::Naming,
    ];

    fn visible(query: &str) -> Vec<GeneralGroup> {
        GROUPS
            .into_iter()
            .filter(|&group| general_group_visible(group, query))
            .collect()
    }

    #[test]
    fn general_search_matches_groups_across_languages_and_synonyms() {
        assert_eq!(visible(""), GROUPS);
        assert_eq!(visible("OCR"), [GeneralGroup::Popup]);
        assert_eq!(visible("Mica"), [GeneralGroup::Appearance]);
        assert_eq!(visible("亚克力"), [GeneralGroup::Appearance]);
        assert_eq!(visible("LLM"), [GeneralGroup::Style]);
        assert_eq!(visible("Anki"), [GeneralGroup::Storage]);
        assert_eq!(visible("生词本"), [GeneralGroup::Storage]);
        assert_eq!(visible("camel"), [GeneralGroup::Naming]);
        assert_eq!(visible("原地替换"), [GeneralGroup::Selection]);
        assert_eq!(visible("markdown"), [GeneralGroup::Preprocess]);
        assert_eq!(visible("截图"), [GeneralGroup::Popup]);
        assert_eq!(visible("术语表"), [GeneralGroup::Style]);
        assert!(visible("不存在关键词").is_empty());
        assert_eq!(visible("深色 mica"), [GeneralGroup::Appearance]);
    }

    #[test]
    fn tab_search_catalog_finds_cross_page_matches() {
        assert!(matches_setting_query(
            "代理",
            &tab_haystack(SettingsTab::Services)
        ));
        assert!(!matches_setting_query(
            "代理",
            &tab_haystack(SettingsTab::General)
        ));
        assert!(other_tab_matches(SettingsTab::General, "代理").contains(&SettingsTab::Services));
        assert!(matches_setting_query(
            "快捷键",
            &tab_haystack(SettingsTab::Hotkeys)
        ));
        assert!(matches_setting_query(
            "诊断",
            &tab_haystack(SettingsTab::About)
        ));
        assert!(tab_haystack(SettingsTab::General).contains("ocr"));
        assert!(other_tab_matches(SettingsTab::General, "   ").is_empty());
    }

    #[test]
    fn service_search_uses_provider_keywords_and_status_dots() {
        assert!(service_matches_query(
            "离线",
            Service::Dictionary,
            "离线词典",
            "本地离线"
        ));
        assert!(service_matches_query(
            "api",
            Service::OpenAI,
            "OpenAI 兼容",
            "需配置"
        ));
        assert!(service_matches_query(
            "有道",
            Service::YoudaoWeb,
            "有道网页",
            "免密钥"
        ));
        assert!(service_matches_query(
            "9B",
            Service::IndexTranslate,
            "Bilibili",
            "免密钥"
        ));
        assert!(service_matches_query(
            "2B",
            Service::IndexTranslate,
            "Bilibili",
            "免密钥"
        ));
        assert!(!service_matches_query(
            "有道",
            Service::Google,
            "Google",
            "免密钥"
        ));
        assert!(!service_matches_query(
            "不存在的引擎",
            Service::Dictionary,
            "离线词典",
            "本地离线"
        ));

        assert_eq!(service_tone(true, false, false), ServiceTone::Ready);
        assert_eq!(service_tone(true, false, true), ServiceTone::NeedsConfig);
        assert_eq!(service_tone(true, true, false), ServiceTone::Local);
        assert_eq!(service_tone(false, false, true), ServiceTone::Disabled);
    }

    #[test]
    fn hotkey_search_matches_labels_ids_and_combos() {
        assert!(hotkey_binding_matches(
            "截图",
            GLOBAL_HOTKEY_SEARCH,
            config::HK_OCR,
            "截图翻译",
            "Ctrl+Alt+S"
        ));
        assert!(hotkey_binding_matches(
            "ctrl+alt+s",
            GLOBAL_HOTKEY_SEARCH,
            config::HK_OCR,
            "截图翻译",
            "Ctrl+Alt+S"
        ));
        assert!(!hotkey_binding_matches(
            "截图",
            GLOBAL_HOTKEY_SEARCH,
            config::HK_PANEL,
            "打开翻译面板",
            "Ctrl+Alt+A"
        ));
        assert!(hotkey_binding_matches(
            "ocr",
            GLOBAL_HOTKEY_SEARCH,
            config::HK_OCR,
            "截图翻译",
            "Ctrl+Alt+S"
        ));
    }
}
