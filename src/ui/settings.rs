use super::*;
use crate::{
    app::{ModelList, SettingsTab, SettingsTarget, SettingsUi, TestState},
    config::{
        self, AppSceneRule, BackdropStyle, CustomLlmStyle, LoginMode, ReplacementPolicy, Settings,
        UpdatePolicy,
    },
    languages, naming, platform,
    translate::{self, Service},
    updater::{self, UpdateState},
};
use gpui_kit::component::{scroll::ScrollableElement, switch::Switch, tooltip::Tooltip};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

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
        !ui.removed_services.is_empty()
            || ui.draft.services.custom != m.settings.services.custom
            || ui.draft.services.order != m.settings.services.order
            || ui.draft.services.enabled != m.settings.services.enabled
    });
    draft_diverged || service.is_some_and(|name| m.settings.services.resolve(name).is_none())
}
fn service_model(services: &config::ServiceSettings, service: Service) -> Option<&String> {
    match service {
        Service::IndexTranslate => Some(&services.index_translate.model),
        Service::SiliconFlow => Some(&services.siliconflow.model),
        Service::Zhipu => Some(&services.zhipu.model),
        Service::OpenAI => Some(&services.openai.model),
        Service::Custom(id) => services
            .custom
            .iter()
            .find(|item| item.id == id)
            .map(|item| &item.api.model),
        _ => None,
    }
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

/// Scenario navigation shown in the settings sidebar. The six scenario groups
/// are mapped onto the four existing `SettingsTab` variants so persisted UI
/// state and external callers stay compatible; Hotkeys and About remain bottom
/// entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Scenario {
    Appearance,
    SelectionReplace,
    Engines,
    CaptureOcr,
    Developer,
    Data,
    Hotkeys,
    About,
}

impl Scenario {
    /// The six scenario groups in sidebar order.
    #[cfg_attr(not(test), allow(dead_code))]
    const SCENARIOS: [Scenario; 6] = [
        Scenario::Appearance,
        Scenario::SelectionReplace,
        Scenario::Engines,
        Scenario::CaptureOcr,
        Scenario::Developer,
        Scenario::Data,
    ];

    /// Full sidebar: scenarios first, then the persistent bottom shortcuts and about.
    const SIDEBAR: [Scenario; 8] = [
        Scenario::Appearance,
        Scenario::SelectionReplace,
        Scenario::Engines,
        Scenario::CaptureOcr,
        Scenario::Developer,
        Scenario::Data,
        Scenario::Hotkeys,
        Scenario::About,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观与浮窗",
            Self::SelectionReplace => "划词与替换",
            Self::Engines => "翻译引擎",
            Self::CaptureOcr => "截图与 OCR",
            Self::Developer => "开发者与进阶",
            Self::Data => "学习与数据",
            Self::Hotkeys => "快捷键",
            Self::About => "关于与诊断",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Appearance => "sliders-horizontal",
            Self::SelectionReplace => "clipboard",
            Self::Engines => "layout-grid",
            Self::CaptureOcr => "crop",
            Self::Developer => "book-open",
            Self::Data => "star",
            Self::Hotkeys => "keyboard",
            Self::About => "info",
        }
    }

    fn tab(self) -> SettingsTab {
        match self {
            Self::Engines => SettingsTab::Services,
            Self::Hotkeys => SettingsTab::Hotkeys,
            Self::About => SettingsTab::About,
            _ => SettingsTab::General,
        }
    }

    fn is_general_scenario(self) -> bool {
        self.tab() == SettingsTab::General
    }

    fn from_tab(tab: SettingsTab, general: Scenario) -> Self {
        match tab {
            SettingsTab::General => {
                if general.is_general_scenario() {
                    general
                } else {
                    Scenario::Appearance
                }
            }
            SettingsTab::Services => Scenario::Engines,
            SettingsTab::Selection => Scenario::SelectionReplace,
            SettingsTab::Hotkeys => Scenario::Hotkeys,
            SettingsTab::About => Scenario::About,
        }
    }
}

/// One searchable setting row. Every row rendered on a scenario page registers
/// its keywords here so cross-page search and catalog tests stay in sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SettingEntry {
    id: &'static str,
    scenario: Scenario,
    label: &'static str,
    haystack: &'static str,
}

const SETTING_CATALOG: &[SettingEntry] = &[
    // 外观与浮窗
    SettingEntry {
        id: "appearance.theme",
        scenario: Scenario::Appearance,
        label: "外观主题",
        haystack: "外观主题 外观 主题 深色 浅色 跟随系统 theme dark light appearance",
    },
    SettingEntry {
        id: "appearance.scale",
        scenario: Scenario::Appearance,
        label: "界面字号缩放",
        haystack: "界面字号缩放 界面 字号 缩放 大小 字体大小 125 110 100 90 scale zoom dpi",
    },
    SettingEntry {
        id: "appearance.backdrop",
        scenario: Scenario::Appearance,
        label: "窗口材质",
        haystack: "窗口材质 外观 主题 深色 浅色 材质 纯净 云母 mica 亚克力 acrylic 毛玻璃 透明 背景 backdrop material",
    },
    SettingEntry {
        id: "appearance.onboarding",
        scenario: Scenario::Appearance,
        label: "新手引导",
        haystack: "新手引导 新手 引导 onboarding 快速体验 重新显示 隐藏 收起",
    },
    SettingEntry {
        id: "appearance.language",
        scenario: Scenario::Appearance,
        label: "母语与常用外语",
        haystack: "母语 常用外语 目标语言 默认目标语言 语言方向 语言对 智能双向翻译 language native foreign pair direction",
    },
    SettingEntry {
        id: "appearance.senses",
        scenario: Scenario::Appearance,
        label: "词典默认显示义项数",
        haystack: "词典默认显示义项数 词典 义项 释义 显示 dictionary senses",
    },
    SettingEntry {
        id: "appearance.auto_translate",
        scenario: Scenario::Appearance,
        label: "停止输入后自动翻译",
        haystack: "停止输入后自动翻译 自动翻译 延迟 输入 auto translate delay",
    },
    SettingEntry {
        id: "appearance.merge_dictionary",
        scenario: Scenario::Appearance,
        label: "合并离线与在线词典为精编卡",
        haystack: "合并离线与在线词典为精编卡 合并词典 精编卡 离线 在线 词典 merge dictionary card",
    },
    SettingEntry {
        id: "appearance.online_pronunciation",
        scenario: Scenario::Appearance,
        label: "有道在线发音",
        haystack: "有道在线发音 在线发音 发音 朗读 语音 pronunciation tts audio",
    },
    SettingEntry {
        id: "appearance.minimal",
        scenario: Scenario::Appearance,
        label: "划词翻译默认使用极简浮窗",
        haystack: "划词翻译默认使用极简浮窗 极简浮窗 极简 浮窗 minimal",
    },
    SettingEntry {
        id: "selection.pin_follow",
        scenario: Scenario::SelectionReplace,
        label: "固定窗口时自动跟随划词",
        haystack: "固定窗口时自动跟随划词 固定 跟随 划词 pin follow",
    },
    SettingEntry {
        id: "appearance.auto_hide",
        scenario: Scenario::Appearance,
        label: "失焦后自动收起浮窗",
        haystack: "失焦后自动收起浮窗 失焦 自动收起 浮窗 auto hide",
    },
    SettingEntry {
        id: "selection.fullscreen_dnd",
        scenario: Scenario::SelectionReplace,
        label: "全屏勿扰模式",
        haystack: "全屏勿扰模式 全屏 勿扰 免打扰 fullscreen dnd",
    },
    SettingEntry {
        id: "appearance.collapse_thinking",
        scenario: Scenario::Appearance,
        label: "折叠大模型思考过程",
        haystack: "折叠大模型思考过程 折叠 大模型 思考 推理 过程 隐藏 think thinking collapse llm",
    },
    SettingEntry {
        id: "appearance.open_at_login",
        scenario: Scenario::Appearance,
        label: "登录 Windows 后",
        haystack: "登录 Windows 后 开机自动启动 开机 启动 自启 静默 驻留 托盘 打开面板 修复启动路径 autostart startup login",
    },
    // 划词与替换
    SettingEntry {
        id: "selection.toolbar",
        scenario: Scenario::SelectionReplace,
        label: "划词工具栏",
        haystack: "自动划词 显示方式 工具栏 微图标 徽章 翻译 润色 替换 更多 朗读 查词 复制纯文本 排序 自定义 非 UIA 光标 兜底 i-beam ibeam toolbar badge polish",
    },
    SettingEntry {
        id: "selection.excluded",
        scenario: Scenario::SelectionReplace,
        label: "划词免打扰应用名单",
        haystack: "划词免打扰应用名单 排除应用 排除名单 勿扰 排除 自动划词 excluded apps",
    },
    SettingEntry {
        id: "selection.direct_replacement",
        scenario: Scenario::SelectionReplace,
        label: "方向明确且可验证选区时直接替换",
        haystack: "方向明确且可验证选区时直接替换 划词 替换 直接替换 原地替换 写回 selection replace replacement direct",
    },
    SettingEntry {
        id: "selection.preprocess_identifier",
        scenario: Scenario::SelectionReplace,
        label: "自动拆分代码标识符",
        haystack: "原文预处理 预处理 自动拆分代码标识符 标识符 拆分 preprocess identifier split",
    },
    SettingEntry {
        id: "selection.preprocess_markdown",
        scenario: Scenario::SelectionReplace,
        label: "清理原文 Markdown 标记",
        haystack: "原文预处理 预处理 清理原文 Markdown 标记 markdown 标记 preprocess",
    },
    SettingEntry {
        id: "selection.preprocess_comments",
        scenario: Scenario::SelectionReplace,
        label: "剥离代码注释符号",
        haystack: "原文预处理 预处理 剥离代码注释符号 代码注释 注释 comments preprocess",
    },
    SettingEntry {
        id: "selection.preprocess_newlines",
        scenario: Scenario::SelectionReplace,
        label: "合并多余断行",
        haystack: "原文预处理 预处理 合并多余断行 断行 换行 newline preprocess",
    },
    // 截图与 OCR
    SettingEntry {
        id: "capture.minimal",
        scenario: Scenario::CaptureOcr,
        label: "截图翻译使用极简浮窗",
        haystack: "截图翻译使用极简浮窗 截图 翻译 极简 浮窗 仅取字 ocr screenshot minimal",
    },
    SettingEntry {
        id: "capture.overlay",
        scenario: Scenario::CaptureOcr,
        label: "截图翻译后自动显示原位叠字",
        haystack: "截图 翻译 译文 原位 叠字 叠加 覆盖 原图 对照 ocr overlay alt+o",
    },
    SettingEntry {
        id: "capture.language",
        scenario: Scenario::CaptureOcr,
        label: "截图识别语言",
        haystack: "截图识别语言 截图 ocr 识别 语言 screenshot language",
    },
    // 翻译引擎
    SettingEntry {
        id: "engines.network",
        scenario: Scenario::Engines,
        label: "网络代理",
        haystack: "网络 代理 系统代理 环境变量 直连 proxy network",
    },
    SettingEntry {
        id: "engines.hedged",
        scenario: Scenario::Engines,
        label: "等待过久时同时请求备用引擎",
        haystack: "等待过久时同时请求备用引擎 极简模式对冲竞速 极简模式 极简 对冲 竞速 备选引擎 并行 900 ms 900ms 首字 费用 hedge hedged race fallback minimal",
    },
    SettingEntry {
        id: "engines.enabled",
        scenario: Scenario::Engines,
        label: "已启用引擎",
        haystack: "已启用引擎 翻译服务 引擎 服务 优先级 排序 拖拽 健康状态 延迟 并发 enabled order drag health latency",
    },
    SettingEntry {
        id: "engines.available",
        scenario: Scenario::Engines,
        label: "可用引擎库",
        haystack: "可用引擎库 引擎库 一键接入 添加服务 available library",
    },
    SettingEntry {
        id: "engines.deepseek",
        scenario: Scenario::Engines,
        label: "DeepSeek",
        haystack: "deepseek 深度求索 大模型 llm openai 兼容 引擎库 一键接入 api 密钥",
    },
    SettingEntry {
        id: "engines.ollama",
        scenario: Scenario::Engines,
        label: "Ollama（本机）",
        haystack: "ollama 本机 本地 大模型 llm openai 兼容 引擎库 一键接入",
    },
    SettingEntry {
        id: "engines.lm_studio",
        scenario: Scenario::Engines,
        label: "LM Studio（本机）",
        haystack: "lm studio 本机 本地 大模型 llm openai 兼容 引擎库 一键接入",
    },
    SettingEntry {
        id: "engines.openrouter",
        scenario: Scenario::Engines,
        label: "OpenRouter",
        haystack: "openrouter 大模型 llm openai 兼容 引擎库 一键接入 api 密钥",
    },
    SettingEntry {
        id: "engines.siliconflow",
        scenario: Scenario::Engines,
        label: "硅基流动",
        haystack: "硅基流动 siliconflow 大模型 llm 引擎库 一键接入 api 密钥",
    },
    SettingEntry {
        id: "engines.deepl",
        scenario: Scenario::Engines,
        label: "DeepL",
        haystack: "deepl 深度翻译 高精度 引擎库 一键接入 api 密钥",
    },
    SettingEntry {
        id: "engines.openai",
        scenario: Scenario::Engines,
        label: "OpenAI",
        haystack: "openai 兼容 大模型 llm gpt 接口地址 api 密钥 引擎库 一键接入",
    },
    SettingEntry {
        id: "engines.custom",
        scenario: Scenario::Engines,
        label: "自定义 OpenAI 兼容服务",
        haystack: "自定义服务 自定义接口 自定义 openai 兼容 添加自定义服务 接口地址 密钥 模型 custom",
    },
    // 开发者与进阶
    SettingEntry {
        id: "developer.naming",
        scenario: Scenario::Developer,
        label: "开发者标识符转换",
        haystack: "开发者标识符转换 开发者 标识符 命名 命名转换 驼峰 小驼峰 大驼峰 下划线 常量 短横线 camel snake kebab constant naming copy format 复制格式",
    },
    SettingEntry {
        id: "developer.style",
        scenario: Scenario::Developer,
        label: "默认翻译风格",
        haystack: "翻译风格 翻译风格与术语表 默认翻译风格 风格 大模型 llm 模型 润色 提示词 prompt polish style profile",
    },
    SettingEntry {
        id: "developer.custom_styles",
        scenario: Scenario::Developer,
        label: "自定义快捷风格",
        haystack: "自定义快捷风格 自定义风格 添加风格 快捷风格 custom style llm prompt",
    },
    SettingEntry {
        id: "developer.glossary",
        scenario: Scenario::Developer,
        label: "自定义术语表",
        haystack: "自定义术语表 术语表 术语 glossary",
    },
    SettingEntry {
        id: "developer.scene",
        scenario: Scenario::Developer,
        label: "应用场景与偏好",
        haystack: "应用场景与偏好 场景 应用场景 规则 前景应用 自定义场景规则 自动切换 翻译场景 应用进程 scene rule app preset",
    },
    // 学习与数据
    SettingEntry {
        id: "data.history",
        scenario: Scenario::Data,
        label: "保存本地查询历史",
        haystack: "保存本地查询历史 本地查询历史 历史 清空未收藏 history record",
    },
    SettingEntry {
        id: "data.disk_cache",
        scenario: Scenario::Data,
        label: "本地持久化翻译缓存（译文落盘）",
        haystack: "本地持久化翻译缓存 本地持久化 持久化 翻译缓存 缓存 译文落盘 落盘 磁盘 清空 本地 历史 cache disk persist clear",
    },
    SettingEntry {
        id: "data.context_vocab",
        scenario: Scenario::Data,
        label: "启用语境生词本（可选）",
        haystack: "启用语境生词本 语境生词本 生词本 语境 fsrs 闪卡 可选 context vocabulary",
    },
    SettingEntry {
        id: "data.anki",
        scenario: Scenario::Data,
        label: "接入本地 Anki（AnkiConnect）",
        haystack: "接入本地 anki ankiconnect 本地 制卡 牌组 deck 模板 model 标签 tags 同步 存储",
    },
    SettingEntry {
        id: "data.storage_data",
        scenario: Scenario::Data,
        label: "本地配置目录",
        haystack: "本地配置目录 配置目录 数据目录 存储 目录 路径 迁移 storage data folder path",
    },
    SettingEntry {
        id: "data.storage_dictionary",
        scenario: Scenario::Data,
        label: "本地词库目录",
        haystack: "本地词库目录 词库目录 词典目录 词库 词典 存储 目录 路径 storage dictionary folder path",
    },
    // 快捷键
    SettingEntry {
        id: "hotkeys.global",
        scenario: Scenario::Hotkeys,
        label: "全局快捷键",
        haystack: "全局快捷键 全局 触发 快捷键 按键 键位 组合键 绑定 恢复默认 打开翻译面板 划词翻译 翻译并替换选区 截图翻译 切换极简模式 hotkey shortcut",
    },
    SettingEntry {
        id: "hotkeys.panel",
        scenario: Scenario::Hotkeys,
        label: "浮窗快捷键",
        haystack: "浮窗快捷键 浮窗 复制首选译文 按序号复制译文 固定浮窗 打开历史与生词本 hotkey shortcut",
    },
    SettingEntry {
        id: "hotkeys.input",
        scenario: Scenario::Hotkeys,
        label: "输入与划词",
        haystack: "输入与划词 输入 划词 提交 ctrl+enter ctrl enter 双击 ctrl 快捷键 按键 组合键",
    },
    // 关于与诊断
    SettingEntry {
        id: "about.brand",
        scenario: Scenario::About,
        label: "关于 Glosyn",
        haystack: "关于 关于本应用 应用信息 应用 glosyn github 项目 发布页 releases 许可证 license mit gpui rustc 版本信息 whats new changelog",
    },
    SettingEntry {
        id: "about.update",
        scenario: Scenario::About,
        label: "版本更新",
        haystack: "版本更新 版本 更新 升级 检查更新 自动更新 手动检查 新版提醒 后台下载 退出时安装 预览版 pre-release prerelease 下载加速 镜像 下载 发布 重启 跳过 校验 启动 release update",
    },
    SettingEntry {
        id: "about.diagnostics",
        scenario: Scenario::About,
        label: "故障排查与诊断",
        haystack: "故障排查与诊断 故障 排查 诊断 日志 diagnostics logging 探针 兼容性 应用 采样 导出诊断报告 复制摘要 探测窗口",
    },
];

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
    &["anki", "ankiconnect", "制卡"],
    &[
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
        "theme", "主题", "外观", "深色", "夜读", "浅色", "暗色", "亮色", "dark", "light",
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
    &["health", "latency", "健康", "状态灯", "延迟"],
    &[
        "cache",
        "disk",
        "缓存",
        "磁盘",
        "持久化",
        "落盘",
        "译文落盘",
    ],
    &[
        "hedge",
        "hedged",
        "对冲",
        "竞速",
        "备选引擎",
        "race",
        "fallback",
    ],
    &["think", "thinking", "思考", "推理", "折叠", "collapse"],
];

/// Case-insensitive keyword filter: every whitespace-separated query token must
/// match one of its synonyms inside `haystack`. An empty query matches everything.
fn matches_setting_query(query: &str, haystack: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let haystack = haystack.to_lowercase();
    query.to_lowercase().split_whitespace().all(|token| {
        haystack.contains(token)
            || SEARCH_SYNONYMS.iter().any(|group| {
                group.contains(&token) && group.iter().any(|alias| haystack.contains(alias))
            })
    })
}

fn catalog_entry(id: &str) -> Option<&'static SettingEntry> {
    SETTING_CATALOG.iter().find(|entry| entry.id == id)
}

fn search_hit(query: &str, id: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    match catalog_entry(id) {
        Some(entry) => matches_setting_query(query, entry.haystack),
        None => {
            debug_assert!(false, "missing setting catalog entry: {id}");
            matches_setting_query(query, id)
        }
    }
}

/// Cross-page search over the setting catalog. An empty query returns every entry.
#[cfg_attr(not(test), allow(dead_code))]
fn search_catalog(query: &str) -> Vec<&'static SettingEntry> {
    SETTING_CATALOG
        .iter()
        .filter(|entry| matches_setting_query(query, entry.haystack))
        .collect()
}

#[cfg_attr(not(test), allow(dead_code))]
fn catalog_scenarios(query: &str) -> Vec<Scenario> {
    let mut scenarios = Vec::new();
    for entry in search_catalog(query) {
        if !scenarios.contains(&entry.scenario) {
            scenarios.push(entry.scenario);
        }
    }
    scenarios
}

#[cfg_attr(not(test), allow(dead_code))]
fn scenario_entry_matches(query: &str, scenario: Scenario) -> bool {
    SETTING_CATALOG
        .iter()
        .any(|entry| entry.scenario == scenario && matches_setting_query(query, entry.haystack))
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
        ServiceTone::Local => cx.theme().accent_foreground,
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

fn draft_dot() -> Div {
    style::dot(rgb(0xf59e0b).into())
}

fn draft_label(label: &str, changed: bool) -> Div {
    row()
        .min_w_0()
        .gap_2()
        .child(div().min_w_0().whitespace_normal().child(label.to_owned()))
        .when(changed, |row| row.child(draft_dot()))
}

fn shortcut_differs(
    current: &config::HotkeySettings,
    other: &config::HotkeySettings,
    id: &str,
) -> bool {
    current.raw_combo(id) != other.raw_combo(id) || current.is_enabled(id) != other.is_enabled(id)
}

fn reset_shortcut_group(ui: &mut SettingsUi, ids: &[&str]) {
    let defaults = config::HotkeySettings::default();
    for id in ids {
        if let Some(combo) = ui.draft.hotkeys.raw_combo_mut(id) {
            defaults.raw_combo(id).clone_into(combo);
            ui.draft.hotkeys.set_enabled(id, defaults.is_enabled(id));
        }
    }
    ui.recording = None;
    ui.error = None;
}

fn setting(label: &str, control: impl IntoElement) -> Div {
    draft_setting(label, false, control)
}

fn draft_setting(label: &str, changed: bool, control: impl IntoElement) -> Div {
    row()
        .flex_wrap()
        .gap_2()
        .justify_between()
        .min_h(px(48.))
        .py(px(10.))
        .child(
            div()
                .flex_1()
                .min_w(rems(7.))
                .child(draft_label(label, changed)),
        )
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

const UI_SCALE_PRESETS: &[(&str, f32)] =
    &[("125%", 1.25), ("110%", 1.10), ("100%", 1.), ("90%", 0.90)];

fn ui_scale_label(scale: f32) -> String {
    if UI_SCALE_PRESETS.iter().any(|&(_, value)| value == scale) {
        return "界面字号缩放".into();
    }
    format!("界面字号缩放（当前 {:.0}%）", scale * 100.)
}

fn segments<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(&'static str, T)],
    current: T,
    model: &Entity<GlosynApp>,
    set: impl Fn(&mut Settings, T) + Clone + 'static,
    cx: &App,
) -> Div {
    let mut strip = row()
        .max_w_full()
        .flex_wrap()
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
                .toggled(active)
                .flex_shrink_0()
                .px_2()
                .h(px(28.))
                .when(active, |b| {
                    b.bg(cx.theme().popover)
                        .border_1()
                        .border_color(cx.theme().input)
                })
                .on_click(action(model, {
                    let set = set.clone();
                    move |m| with_undo(m, |s| set(s, value))
                })),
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
                m.request_ui_refresh();
            })
        })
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
                with_undo(m, |s| set(s, value));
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

fn toolbar_rows(model: &Entity<GlosynApp>, settings: &Settings, cx: &App) -> Vec<Div> {
    let toolbar = &settings.selection_toolbar;
    let mode = settings
        .hotkeys
        .selection_badge
        .then_some(toolbar.micro_icon);
    let mut rows = vec![setting(
        "选中文字后",
        segments(
            "selection-mode",
            &[
                ("关闭", None),
                ("工具栏", Some(false)),
                ("微图标", Some(true)),
            ],
            mode,
            model,
            |settings, mode| {
                settings.hotkeys.selection_badge = mode.is_some();
                if let Some(micro_icon) = mode {
                    settings.selection_toolbar.micro_icon = micro_icon;
                }
            },
            cx,
        ),
    )];
    if mode.is_none() {
        return rows;
    }
    if !toolbar.micro_icon {
        let (quick, menu) = toolbar.actions(
            true,
            settings.services.active().any(Service::supports_polish),
            usize::MAX,
        );
        let preview = row()
            .flex_wrap()
            .py_2()
            .gap_2()
            .children(
                quick
                    .into_iter()
                    .map(|item| div().px_1().child(item.short_label())),
            )
            .child(div().text_color(cx.theme().muted_foreground).child("···"));
        let more = menu
            .iter()
            .map(|item| item.label())
            .collect::<Vec<_>>()
            .join("、");
        rows.push(
            v_flex().pb_2().child(preview).child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("更多 · {more}")),
            ),
        );
        for (index, item) in toolbar.items.iter().enumerate() {
            let action_id = item.action;
            let move_to = |destination: usize| {
                action(model, move |app| {
                    with_undo(app, |settings| {
                        let items = &mut settings.selection_toolbar.items;
                        if destination < items.len()
                            && items
                                .get(index)
                                .is_some_and(|item| item.action == action_id)
                        {
                            items.swap(index, destination);
                        }
                    });
                })
            };
            let controls = row()
                .child(
                    tool(("toolbar-up", index), "arrow-up", "上移")
                        .accessibility_label(format!("上移{}", action_id.label()))
                        .disabled(index == 0)
                        .on_click(move_to(index.saturating_sub(1))),
                )
                .child(
                    tool(("toolbar-down", index), "arrow-down", "下移")
                        .accessibility_label(format!("下移{}", action_id.label()))
                        .disabled(index + 1 >= toolbar.items.len())
                        .on_click(move_to(index + 1)),
                )
                .child(instant_switch(
                    model,
                    ("toolbar-visible", index),
                    action_id.label(),
                    item.visible,
                    move |settings, visible| {
                        if let Some(item) = settings
                            .selection_toolbar
                            .items
                            .iter_mut()
                            .find(|item| item.action == action_id)
                        {
                            item.visible = visible;
                        }
                    },
                ));
            rows.push(setting(action_id.label(), controls));
        }
    }
    rows.push(instant_toggle(
        model,
        "非 UIA 文本光标兜底（点击操作后取词）",
        settings.hotkeys.selection_badge_ibeam,
        |settings, value| settings.hotkeys.selection_badge_ibeam = value,
    ));
    rows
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

fn add_preset(app: &mut GlosynApp, name: &str, endpoint: &str, model: &str, fetch: bool) {
    let Some(ui) = &mut app.settings_ui else {
        return;
    };
    let service = ui.draft.services.add_custom_preset(name, endpoint, model);
    ui.locate(SettingsTarget::Service(service));
    if fetch {
        app.fetch_models(service);
    }
}

fn missing_service_field(ui: &SettingsUi, service: Service) -> Option<String> {
    let list = &ui.draft.services;
    let has_key = |key: &str| {
        !ui.cleared.contains(key)
            && (ui.configured.contains(key)
                || ui
                    .creds
                    .get(key)
                    .is_some_and(|value| !value.trim().is_empty()))
    };
    if let Service::Custom(uuid) = service {
        let custom = list.custom.iter().find(|item| item.id == uuid)?;
        let id = service.name();
        if custom.name.trim().is_empty() {
            return Some(format!("{id}-名称"));
        }
        let Ok(endpoint) = custom.api.endpoint() else {
            return Some(format!("{id}-接口地址"));
        };
        if custom.api.model.trim().is_empty() {
            return Some(format!("{id}-模型"));
        }
        if matches!(
            endpoint.host_str(),
            Some("api.deepseek.com" | "openrouter.ai")
        ) && !has_key(&id)
        {
            return Some(format!("secret-{id}"));
        }
    }
    if service == Service::OpenAI && list.openai.endpoint().is_err() {
        return Some(format!("{}-接口地址", service.name()));
    }
    service
        .required_keys()
        .iter()
        .find(|key| !has_key(key))
        .map(|key| format!("secret-{key}"))
}

fn service_draft_changed(ui: &SettingsUi, saved: &Settings, service: Service) -> bool {
    let id = service.name();
    let draft = &ui.draft.services;
    let active = &saved.services;
    let edited = |key: &str| {
        ui.cleared.contains(key)
            || ui
                .creds
                .get(key)
                .is_some_and(|value| !value.trim().is_empty())
    };
    if ui.draft.service_enabled(&id) != saved.service_enabled(&id)
        || service.required_keys().iter().any(|key| edited(key))
    {
        return true;
    }
    match service {
        Service::Custom(uuid) => {
            edited(&id)
                || draft.custom.iter().find(|item| item.id == uuid)
                    != active.custom.iter().find(|item| item.id == uuid)
        }
        Service::OpenAI => draft.openai != active.openai,
        Service::IndexTranslate => draft.index_translate != active.index_translate,
        Service::SiliconFlow => draft.siliconflow != active.siliconflow,
        Service::Zhipu => draft.zhipu != active.zhipu,
        Service::Azure => edited(crate::keys::AZURE_REGION),
        Service::YoudaoWeb => {
            edited(crate::keys::YOUDAO_WEB_KEY) || edited(crate::keys::YOUDAO_WEB_DICT_KEY)
        }
        _ => false,
    }
}

fn toggle_engine(app: &mut GlosynApp, service: Service) {
    let Some(ui) = &mut app.settings_ui else {
        return;
    };
    let id = service.name();
    if !ui.draft.service_enabled(&id) && missing_service_field(ui, service).is_some() {
        ui.locate(SettingsTarget::Service(service));
    } else if service_draft_changed(ui, &app.settings, service) {
        toggle_name(&mut ui.draft.services.enabled, &id);
    } else {
        with_undo(app, |settings| {
            toggle_name(&mut settings.services.enabled, &id)
        });
    }
    app.request_ui_refresh();
}

fn preset_catalog_id(name: &str) -> &'static str {
    match name {
        "DeepSeek" => "engines.deepseek",
        "Ollama" => "engines.ollama",
        "LM Studio" => "engines.lm_studio",
        "OpenRouter" => "engines.openrouter",
        _ => "engines.custom",
    }
}

fn zone_heading(title: &'static str, hint: &'static str, count: usize, cx: &App) -> Div {
    row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .pt_1()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
        .child(
            div()
                .px_1()
                .rounded(px(4.))
                .bg(cx.theme().secondary)
                .text_xs()
                .font_family("Consolas")
                .text_color(cx.theme().muted_foreground)
                .child(count.to_string()),
        )
        .child(div().flex_1())
        .when(!hint.is_empty(), |row| {
            row.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
        })
}

thread_local! {
    static LAST_INSTANT_CHANGE: RefCell<Option<(Settings, Settings)>> = const { RefCell::new(None) };
    static TEST_STARTED_AT: RefCell<HashMap<Service, Instant>> = RefCell::new(HashMap::new());
    static TEST_LAST_LATENCY: RefCell<HashMap<Service, Duration>> = RefCell::new(HashMap::new());
}

/// Scroll state is kept per view slot so search results never borrow the
/// engines page handle and general sub-scenarios don't inherit each other's offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ScrollSlot {
    Scenario(Scenario),
    Search,
}

fn view_scroll_slot(scenario: Scenario, searching: bool) -> ScrollSlot {
    if searching {
        ScrollSlot::Search
    } else {
        ScrollSlot::Scenario(scenario)
    }
}

/// Apply an instantly-persisted setting and remember the exact delta so the
/// footer can offer a single-step undo without touching unsaved draft edits.
fn with_undo(model: &mut GlosynApp, change: impl Fn(&mut Settings)) {
    let before = model.settings.clone();
    model.apply_instant_setting(|s| change(s));
    if model.settings != before {
        let after = model.settings.clone();
        LAST_INSTANT_CHANGE.with(|slot| *slot.borrow_mut() = Some((before, after)));
    }
}

fn undo_last_instant_available(settings: &Settings) -> bool {
    LAST_INSTANT_CHANGE.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|(before, after)| before != after && after == settings)
    })
}

fn undo_last_instant(model: &mut GlosynApp) {
    let pending = LAST_INSTANT_CHANGE.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.as_ref() {
            Some((before, after)) if *after == model.settings => {
                Some((before.clone(), after.clone()))
            }
            Some(_) => {
                *slot = None;
                None
            }
            None => None,
        }
    });
    let Some((before, after)) = pending else {
        return;
    };
    let previous = model.settings.clone();
    model.apply_instant_setting(|s| s.restore_instant_delta(&before, &after));
    if model.settings != previous {
        LAST_INSTANT_CHANGE.with(|slot| *slot.borrow_mut() = None);
    }
}

fn clear_translation_cache(model: &mut GlosynApp) {
    match model.clear_translation_cache() {
        Ok(()) => model.notify("已清除翻译缓存".into(), false),
        Err(err) => model.notify(format!("内存缓存已清除，磁盘缓存清除失败：{err}"), true),
    }
}

fn latency_for(service: Service) -> Option<Duration> {
    TEST_LAST_LATENCY.with(|latency| latency.borrow().get(&service).copied())
}

#[derive(Clone)]
struct ServiceDrag {
    service: String,
    label: String,
    enabled: bool,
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

fn reorder_service(model: &mut GlosynApp, service: &str, insertion: usize) {
    if service_reorder_stays_on_draft(model, Some(service)) {
        if let Some(ui) = &mut model.settings_ui {
            ui.draft.services.move_service(service, insertion);
            model.request_ui_refresh();
        }
    } else {
        with_undo(model, |settings| {
            settings.services.move_service(service, insertion)
        });
    }
}

fn service_drop_targets(model: &Entity<GlosynApp>, index: usize, enabled: bool) -> Div {
    let half = |after: bool| {
        let model = model.clone();
        div()
            .flex_1()
            .drag_over::<ServiceDrag>(move |s, drag, _, cx| {
                if drag.enabled != enabled {
                    return s;
                }
                (if after {
                    s.border_b_2()
                } else {
                    s.border_t_2()
                })
                .border_color(cx.theme().primary)
            })
            .on_drop(move |drag: &ServiceDrag, _, cx| {
                if drag.enabled == enabled {
                    model.update(cx, |state, _| {
                        reorder_service(state, &drag.service, index + usize::from(after))
                    });
                }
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
                    command("discard", "放弃草稿")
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

    fn current_general_scenario(&self) -> Scenario {
        if self.settings_scenario.is_general_scenario() {
            self.settings_scenario
        } else {
            Scenario::Appearance
        }
    }

    fn set_general_scenario(&mut self, scenario: Scenario) {
        if scenario.is_general_scenario() {
            self.settings_scenario = scenario;
        }
    }

    fn select_scenario(&mut self, scenario: Scenario, window: &mut Window, cx: &mut Context<Self>) {
        self.set_general_scenario(scenario);
        self.model.update(cx, |model, _| {
            if let Some(settings) = &mut model.settings_ui {
                settings.tab = scenario.tab();
                settings.recording = None;
            }
        });
        self.clear_search(window, cx);
        self.control_focus(scenario.label().into(), cx)
            .focus(window, cx);
    }

    fn target_row(
        &self,
        row: Div,
        target: SettingsTarget,
        ui: &SettingsUi,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = format!("setting-{target:?}");
        let focus = self.control_focus(id.clone(), cx);
        let mut row = row.id(id).track_focus(&focus).tab_stop(false);
        if ui.target == Some(target) {
            let slot = ScrollSlot::Scenario(self.current_general_scenario());
            let anchor = ScrollAnchor::for_handle(self.settings_scroll[&slot].clone());
            anchor.scroll_to(window, cx);
            row = row.anchor_scroll(Some(anchor));
            if target == SettingsTarget::AnkiEndpoint {
                self.fields["anki-endpoint"]
                    .0
                    .focus_handle(cx)
                    .focus(window, cx);
            } else {
                focus.focus(window, cx);
            }
        }
        div().child(row.when(focus.contains_focused(window, cx), |row| {
            row.rounded(px(6.)).bg(cx.theme().accent)
        }))
    }

    #[cfg(test)]
    pub(crate) fn glossary_controls(&self) -> (Entity<TextareaState>, ScrollHandle) {
        (
            self.textareas["glossary"].0.clone(),
            self.settings_scroll
                .get(&ScrollSlot::Scenario(Scenario::Developer))
                .cloned()
                .unwrap_or_default(),
        )
    }

    #[cfg(test)]
    pub(crate) fn settings_scroll_handle(&self, tab: SettingsTab) -> ScrollHandle {
        let scenario = Scenario::from_tab(tab, self.current_general_scenario());
        let slot = ScrollSlot::Scenario(scenario);
        self.settings_scroll.get(&slot).cloned().unwrap_or_default()
    }

    fn scroll_handle_for(&mut self, slot: ScrollSlot) -> ScrollHandle {
        self.settings_scroll.entry(slot).or_default().clone()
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
        let search = self.scroll_handle_for(ScrollSlot::Search);
        search.set_offset(point(px(0.), px(0.)));
        self.model.update(cx, |m, _| m.request_ui_refresh());
        cx.notify();
    }

    pub(super) fn focus_settings_search_from_shortcut(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (in_settings, recording) = {
            let model = self.model.read(cx);
            (
                self.mode == Mode::Settings && model.mode == Mode::Settings,
                model
                    .settings_ui
                    .as_ref()
                    .is_some_and(|s| s.recording.is_some()),
            )
        };
        let key = &event.keystroke;
        let menu_open = event
            .context_stack
            .iter()
            .any(|context| context.contains("PopupMenu"));
        let blocked = !in_settings
            || self.cheatsheet.is_some()
            || recording
            || menu_open
            || window.has_active_dialog(cx);
        if !settings_search_shortcut(key, false, blocked) {
            return false;
        }
        let composing_ime = self.fields.values().any(|(editor, _, _)| {
            editor.focus_handle(cx).is_focused(window) && composing(editor, window, cx)
        }) || self.textareas.values().any(|(editor, _)| {
            editor.focus_handle(cx).is_focused(window) && composing(editor, window, cx)
        }) || self.composer.as_ref().is_some_and(|editor| {
            editor.focus_handle(cx).is_focused(window) && composing(editor, window, cx)
        }) || self.replacement_editor.as_ref().is_some_and(|editor| {
            editor.input.focus_handle(cx).is_focused(window) && composing(&editor.input, window, cx)
        });
        if composing_ime {
            return false;
        }
        let typing = self
            .fields
            .values()
            .any(|(editor, _, _)| editor.focus_handle(cx).is_focused(window))
            || self
                .textareas
                .values()
                .any(|(editor, _)| editor.focus_handle(cx).is_focused(window))
            || self
                .composer
                .as_ref()
                .is_some_and(|editor| editor.focus_handle(cx).is_focused(window))
            || self
                .replacement_editor
                .as_ref()
                .is_some_and(|editor| editor.input.focus_handle(cx).is_focused(window))
            || event
                .context_stack
                .iter()
                .any(|context| context.contains("Input"));
        if !settings_search_shortcut(key, typing, blocked) {
            return false;
        }
        let Some((editor, _, _)) = self.fields.get("settings-search") else {
            return false;
        };
        editor.focus_handle(cx).focus(window, cx);
        true
    }

    fn search_empty_state(&self, query: &str, cx: &mut Context<Self>) -> Div {
        page().child(
            v_flex()
                .w_full()
                .items_center()
                .gap_2()
                .py(px(42.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .max_w_full()
                        .truncate()
                        .child(format!("没有匹配「{}」的设置", query.trim())),
                )
                .child(
                    row().gap_2().pt_1().child(
                        command("search-empty-clear", "清除")
                            .primary()
                            .accessibility_label("清除设置搜索")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.clear_search(window, cx)),
                            ),
                    ),
                ),
        )
    }

    fn search_results(
        &mut self,
        s: &SettingsUi,
        window: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
        scroll: &ScrollHandle,
    ) -> Div {
        let mut body = v_flex().py(px(4.)).gap(px(2.));
        let mut total = 0usize;
        for scenario in Scenario::SIDEBAR {
            let (content, shown) = self.scenario_content(scenario, s, window, cx, query, scroll);
            if shown == 0 {
                continue;
            }
            total += shown;
            body = body.child(
                v_flex()
                    .child(
                        row()
                            .items_center()
                            .gap_2()
                            .px(px(24.))
                            .pt(px(10.))
                            .pb(px(2.))
                            .child(
                                Icon::empty()
                                    .path(format!("icons/{}.svg", scenario.icon()))
                                    .small(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(scenario.label()),
                            ),
                    )
                    .child(content),
            );
        }
        if total == 0 {
            return self.search_empty_state(query, cx);
        }
        body
    }

    fn scenario_content(
        &mut self,
        scenario: Scenario,
        s: &SettingsUi,
        window: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
        scroll: &ScrollHandle,
    ) -> (Div, usize) {
        match scenario {
            Scenario::Appearance => self.appearance_scenario(s, window, cx, query),
            Scenario::SelectionReplace => self.selection_scenario(s, window, cx, query),
            Scenario::Engines => self.services(s, window, cx, query, scroll),
            Scenario::CaptureOcr => self.capture_scenario(s, window, cx, query),
            Scenario::Developer => self.developer_scenario(s, window, cx, query),
            Scenario::Data => self.data_scenario(s, window, cx, query),
            Scenario::Hotkeys => self.hotkeys(s, cx, query),
            Scenario::About => self.about(s, window, cx, query),
        }
    }

    pub(super) fn settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let model = self.model.clone();
        let Some(s) = model.read(cx).settings_ui.clone() else {
            return div();
        };
        if let Some(target) = s.target {
            match target {
                SettingsTarget::LanguagePair => self.set_general_scenario(Scenario::Appearance),
                SettingsTarget::Vocabulary
                | SettingsTarget::Anki
                | SettingsTarget::AnkiEndpoint => {
                    self.set_general_scenario(Scenario::Data);
                }
                SettingsTarget::Service(_) | SettingsTarget::Hotkeys => {}
            }
            model.update(cx, |app, _| {
                if let Some(ui) = &mut app.settings_ui {
                    ui.target = None;
                }
            });
            self.clear_search(window, cx);
        }
        let scale = model.read(cx).active_ui_scale();
        let narrow = window.viewport_size().width < px(610. * scale);
        let tight = window.viewport_size().width < px(405. * scale);
        let search_width = if tight {
            96.
        } else if narrow {
            150.
        } else {
            268.
        };
        let general_scenario = self.current_general_scenario();
        let active_scenario = Scenario::from_tab(s.tab, general_scenario);
        let search_value = self
            .fields
            .get("settings-search")
            .map(|(editor, _, _)| editor.read(cx).value().to_string())
            .unwrap_or_default();
        let query = search_value.trim().to_owned();
        let searching = !query.is_empty();
        let scroll_slot = view_scroll_slot(active_scenario, searching);
        let scroll = self.scroll_handle_for(scroll_slot);
        let mut tabs = v_flex()
            .id("settings-sidebar")
            .role(Role::TabList)
            .aria_label("设置分类")
            .aria_orientation(Orientation::Vertical)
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
        for (index, scenario) in Scenario::SIDEBAR.into_iter().enumerate() {
            if scenario == Scenario::Hotkeys {
                tabs = tabs.child(div().flex_1().window_control_area(WindowControlArea::Drag));
            }
            let active = scenario == active_scenario;
            let label = scenario.label();
            let focus = self.control_focus(label.into(), cx).tab_stop(true);
            let ring = cx.theme().ring;
            tabs = tabs.child(
                row()
                    .id(label)
                    .role(Role::Tab)
                    .aria_label(label)
                    .aria_selected(active)
                    .track_focus(&focus)
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(move |style| style.border_color(ring))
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
                    .child(
                        Icon::empty()
                            .path(format!("icons/{}.svg", scenario.icon()))
                            .small(),
                    )
                    .when(!narrow, |r| r.child(label).child(div().flex_1()))
                    .when(narrow, |r| {
                        r.justify_center()
                            .gap_1()
                            .tooltip(move |w, cx| Tooltip::new(label).build(w, cx))
                    })
                    .when(!narrow && scenario == Scenario::Engines, |r| {
                        r.child(
                            div()
                                .mr_1()
                                .px_1()
                                .rounded(px(4.))
                                .bg(cx.theme().secondary)
                                .text_xs()
                                .font_family("Consolas")
                                .child(s.draft.services.enabled.len().to_string()),
                        )
                    })
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers != Modifiers::default() {
                            return;
                        }
                        let count = Scenario::SIDEBAR.len();
                        let next = match event.keystroke.key.as_str() {
                            "up" => (index + count - 1) % count,
                            "down" => (index + 1) % count,
                            "home" => 0,
                            "end" => count - 1,
                            _ => return,
                        };
                        this.select_scenario(Scenario::SIDEBAR[next], window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_scenario(scenario, window, cx);
                    })),
            );
        }
        tabs = tabs.when(!narrow, |tabs| {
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
        let search_input = self.field(
            "settings-search".into(),
            search_value.clone(),
            FieldKind::Text("搜索设置"),
            window,
            cx,
            |_, _| {},
        );
        let heading = if searching {
            "搜索设置"
        } else {
            active_scenario.label()
        };
        let body = if searching {
            self.search_results(&s, window, cx, &query, &scroll)
        } else {
            self.scenario_content(active_scenario, &s, window, cx, "", &scroll)
                .0
        };
        let changed = s.has_unsaved_changes();
        let undo_ready = undo_last_instant_available(&model.read(cx).settings);
        let message = model.read(cx).notice.as_ref();
        let status = v_flex()
            .min_w_0()
            .gap_1()
            .when(changed, |status| status.child(draft_label("待保存", true)))
            .when(
                !changed && s.manual_save && s.saved_at.is_some() && message.is_none(),
                |status| status.child(row().child(style::dot(cx.theme().success)).child("已保存")),
            )
            .when_some(s.error.as_ref(), |status, error| {
                status.child(div().text_color(cx.theme().danger).child(error.clone()))
            })
            .when_some(
                message.filter(|message| s.error.as_ref() != Some(&message.text)),
                |status, message| status.child(notice(message, cx)),
            );
        let footer_button = |id, label| command(id, label).flex_shrink_0().h(rems(2.15)).px_3();
        let actions = row()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .max_w_full()
            .when(undo_ready, |r| {
                r.child(
                    footer_button("undo-last-change", "撤销上次即时更改")
                        .on_click(action(&model, undo_last_instant)),
                )
            })
            .child(footer_button("cancel", "关闭").on_click(action(&model, GlosynApp::close_panel)))
            .when(changed, |r| {
                r.child(
                    footer_button("save", "保存更改")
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
                        .pl(px(if narrow { 14. } else { 24. }))
                        .pr_3()
                        .flex_shrink_0()
                        .gap(px(if tight { 2. } else { 4. }))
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
                                        .text_size(px(if tight { 13.5 } else { 16.5 } * scale))
                                        .child(heading),
                                ),
                        )
                        .child(
                            row()
                                .gap_1()
                                .w(px(search_width))
                                .mr_1()
                                .child(
                                    div()
                                        .id("settings-search-hint")
                                        .flex_1()
                                        .min_w_0()
                                        .tooltip(|window, cx| {
                                            Tooltip::new("搜索所有设置  Ctrl+K 或 /")
                                                .build(window, cx)
                                        })
                                        .child(search_input),
                                )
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
                                .id(format!("settings-scroll-{scroll_slot:?}"))
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .child(body),
                        )
                        .vertical_scrollbar(&scroll),
                )
                .when_some(model.read(cx).copy_notice.as_ref(), |body, message| {
                    body.child(div().px_4().py_1().child(notice(message, cx)))
                })
                .children(
                    self.clipboard_recovery_controls(cx)
                        .map(|controls| controls.px_4().py_2()),
                )
                .child(footer),
        )
    }

    fn appearance_scenario(
        &mut self,
        s: &SettingsUi,
        window: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> (Div, usize) {
        let m = self.model.clone();
        let d = &s.draft;
        let mut body = page();
        let mut shown = 0usize;
        let theme = segments(
            "theme",
            &[
                ("夜读", Some(true)),
                ("浅色", Some(false)),
                ("跟随系统", None),
            ],
            d.dark_mode,
            &m,
            |s, v| s.dark_mode = v,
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
            |s, v| s.backdrop_style = v,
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
        let onboarding_row = setting(
            "新手引导",
            row()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if d.onboarding_dismissed {
                            "已隐藏"
                        } else {
                            "显示中"
                        }),
                )
                .when(
                    d.onboarding_dismissed || d.ocr_hint_dismissed || d.naming_hint_dismissed,
                    |r| {
                        r.child(
                            command("show-onboarding", "重新显示新手引导")
                                .ghost()
                                .on_click(action(&m, |m| {
                                    with_undo(m, |settings| {
                                        settings.onboarding_dismissed = false;
                                        settings.ocr_hint_dismissed = false;
                                        settings.naming_hint_dismissed = false;
                                    })
                                })),
                        )
                    },
                ),
        );
        let mut startup_rows = Vec::new();
        if search_hit(query, "appearance.open_at_login") {
            let control = segments(
                "login-mode",
                &[
                    ("关闭", LoginMode::Off),
                    ("静默驻留托盘", LoginMode::Tray),
                    ("打开翻译面板", LoginMode::Panel),
                ],
                d.login_mode,
                &m,
                |settings, mode| settings.login_mode = mode,
                cx,
            );
            let mut login = v_flex().child(setting("登录 Windows 后", control));
            if let Some(issue) = &m.read(cx).autostart_error {
                let repair = if d.login_mode == LoginMode::Off {
                    "移除启动项"
                } else {
                    "修复"
                };
                login = login.child(
                    row()
                        .pb_2()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .flex_1()
                                .min_w(rems(8.))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(issue.clone()),
                        )
                        .child(
                            command("repair-login", repair)
                                .on_click(action(&m, GlosynApp::repair_autostart)),
                        ),
                );
            } else if d.login_mode != LoginMode::Off {
                match &s.startup_disabled {
                    Ok(true) => {
                        login = login.child(setting(
                            "Windows 已禁用登录启动",
                            command("windows-startup", "打开系统设置")
                                .on_click(|_, _, cx| cx.open_url("ms-settings:startupapps")),
                        ))
                    }
                    Err(error) => {
                        login = login.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(error.clone()),
                        )
                    }
                    Ok(false) => {}
                }
            }
            startup_rows.push(login);
        }
        if !startup_rows.is_empty() {
            shown += startup_rows.len();
            body = body.child(group("启动", startup_rows, cx));
        }
        let mut appearance_rows = Vec::new();
        if search_hit(query, "appearance.theme") {
            appearance_rows.push(setting("外观主题", theme));
        }
        if search_hit(query, "appearance.scale") {
            let scale = segments(
                "scale",
                UI_SCALE_PRESETS,
                d.ui_scale,
                &m,
                |settings, value| settings.ui_scale = value,
                cx,
            );
            appearance_rows.push(setting(&ui_scale_label(d.ui_scale), scale));
        }
        if search_hit(query, "appearance.backdrop") {
            appearance_rows.push(material_row);
        }
        if search_hit(query, "appearance.onboarding") {
            appearance_rows.push(onboarding_row);
        }
        if !appearance_rows.is_empty() {
            shown += appearance_rows.len();
            body = body.child(group("界面与外观", appearance_rows, cx));
        }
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
                    move |m, value| with_undo(m, |s| set(s, value)),
                ))
        };
        let mut popup_rows = Vec::new();
        if search_hit(query, "appearance.language") {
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
                            .pb_1()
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
                            with_undo(m, |s| {
                                s.language_pair =
                                    Some(languages::LanguagePair::suggested(&s.target_language));
                            });
                        })),
                    ))
            };
            popup_rows.push(self.target_row(
                direction,
                SettingsTarget::LanguagePair,
                s,
                window,
                cx,
            ));
        }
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
            |s, v| s.dict_sense_limit = v,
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
            |s, v| s.auto_translate_ms = v,
            cx,
        );
        if search_hit(query, "appearance.senses") {
            popup_rows.push(setting("词典默认显示义项数", senses));
        }
        if search_hit(query, "appearance.auto_translate") {
            popup_rows.push(setting("停止输入后自动翻译", delay));
        }
        if search_hit(query, "appearance.merge_dictionary") {
            popup_rows.push(instant_toggle(
                &m,
                "合并离线与在线词典为精编卡",
                d.merge_dictionary_cards,
                |s, v| s.merge_dictionary_cards = v,
            ));
        }
        if search_hit(query, "appearance.online_pronunciation") {
            popup_rows.push(instant_toggle(
                &m,
                "有道在线发音",
                d.online_pronunciation,
                |s, v| s.online_pronunciation = v,
            ));
        }
        if search_hit(query, "appearance.minimal") {
            popup_rows.push(instant_toggle(
                &m,
                "划词翻译默认使用极简浮窗",
                d.minimal_translation,
                |s, v| s.minimal_translation = v,
            ));
        }
        if search_hit(query, "appearance.auto_hide") {
            popup_rows.push(instant_toggle(
                &m,
                "失焦后自动收起浮窗",
                d.bubble.auto_hide,
                |s, v| s.bubble.auto_hide = v,
            ));
        }
        if search_hit(query, "appearance.collapse_thinking") {
            popup_rows.push(instant_toggle(
                &m,
                "折叠大模型思考过程",
                d.collapse_llm_thinking,
                |s, v| s.collapse_llm_thinking = v,
            ));
        }
        if !popup_rows.is_empty() {
            shown += popup_rows.len();
            body = body.child(group("浮窗与交互", popup_rows, cx));
        }
        (body, shown)
    }

    fn selection_scenario(
        &mut self,
        s: &SettingsUi,
        window: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> (Div, usize) {
        let m = self.model.clone();
        let d = &s.draft;
        let mut body = page();
        let mut shown = 0usize;
        if search_hit(query, "selection.toolbar") {
            shown += 1;
            body = body.child(group("划词工具栏", toolbar_rows(&m, d, cx), cx));
        }
        let mut selection_rows = Vec::new();
        if search_hit(query, "selection.pin_follow") {
            selection_rows.push(instant_toggle(
                &m,
                "固定窗口时自动跟随划词",
                d.pin_follow_selection,
                |settings, value| settings.pin_follow_selection = value,
            ));
        }
        if search_hit(query, "selection.fullscreen_dnd") {
            selection_rows.push(instant_toggle(
                &m,
                "全屏勿扰模式",
                d.fullscreen_dnd,
                |settings, value| settings.fullscreen_dnd = value,
            ));
        }
        if search_hit(query, "selection.excluded") {
            let excluded = self.field(
                "excluded".into(),
                d.hotkeys.excluded_apps.clone(),
                FieldKind::Text("Code.exe, WindowsTerminal.exe, devenv.exe"),
                window,
                cx,
                |model, value| {
                    if let Some(ui) = &mut model.settings_ui {
                        ui.draft.hotkeys.excluded_apps = value;
                    }
                },
            );
            selection_rows.push(
                v_flex()
                    .py_2()
                    .gap_1()
                    .child(draft_label(
                        "划词免打扰应用名单",
                        d.hotkeys.excluded_apps != m.read(cx).settings.hotkeys.excluded_apps,
                    ))
                    .child(excluded),
            );
        }
        if !selection_rows.is_empty() {
            shown += selection_rows.len();
            body = body.child(group("自动划词", selection_rows, cx));
        }
        if search_hit(query, "selection.direct_replacement") {
            shown += 1;
            body = body.child(group(
                "划词与替换",
                [instant_toggle(
                    &m,
                    "方向明确且可验证选区时直接替换",
                    d.direct_replacement,
                    |s, v| s.direct_replacement = v,
                )],
                cx,
            ));
        }
        // Source-text preprocessors applied before sending requests to translators
        // (translation results automatically render Markdown in the UI):
        // - auto_split: splits camelCase / snake_case / kebab-case identifiers into natural words.
        // - strip_markdown: removes source Markdown syntax markers while preserving prose and code.
        // - strip_code_comments: strips `//`, `/* */`, and leading `#` comment delimiters while keeping text & URLs.
        // - flatten_newlines: merges intra-paragraph hard line wraps while keeping blank-line paragraphs.
        let mut preprocess_rows = Vec::new();
        if search_hit(query, "selection.preprocess_identifier") {
            preprocess_rows.push(instant_toggle(
                &m,
                "自动拆分代码标识符",
                d.identifier.auto_split,
                |s, v| s.identifier.auto_split = v,
            ));
        }
        if search_hit(query, "selection.preprocess_markdown") {
            preprocess_rows.push(instant_toggle(
                &m,
                "清理原文 Markdown 标记",
                d.identifier.strip_markdown,
                |s, v| s.identifier.strip_markdown = v,
            ));
        }
        if search_hit(query, "selection.preprocess_comments") {
            preprocess_rows.push(instant_toggle(
                &m,
                "剥离代码注释符号",
                d.identifier.strip_code_comments,
                |s, v| s.identifier.strip_code_comments = v,
            ));
        }
        if search_hit(query, "selection.preprocess_newlines") {
            preprocess_rows.push(instant_toggle(
                &m,
                "合并多余断行",
                d.identifier.flatten_newlines,
                |s, v| s.identifier.flatten_newlines = v,
            ));
        }
        if !preprocess_rows.is_empty() {
            shown += preprocess_rows.len();
            body = body.child(group("原文预处理", preprocess_rows, cx));
        }
        (body, shown)
    }

    fn capture_scenario(
        &mut self,
        s: &SettingsUi,
        _w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> (Div, usize) {
        let m = self.model.clone();
        let d = &s.draft;
        let mut rows = Vec::new();
        if search_hit(query, "capture.minimal") {
            rows.push(setting(
                "截图翻译使用极简浮窗",
                instant_switch(
                    &m,
                    "capture-minimal",
                    "截图翻译使用极简浮窗（Ctrl 框选仅取字）",
                    d.screenshot_minimal(),
                    |settings, enabled| settings.ocr_minimal = Some(enabled),
                )
                .tooltip("按住 Ctrl 框选，仅提取文字"),
            ));
        }
        if search_hit(query, "capture.overlay") {
            rows.push(setting(
                "自动显示原位叠字",
                instant_switch(
                    &m,
                    "capture-overlay",
                    "截图翻译后自动显示原位叠字（Alt+O 切换）",
                    d.snip_overlay_default,
                    |settings, enabled| settings.snip_overlay_default = enabled,
                )
                .tooltip("截图翻译后按 Alt+O 切换文本与叠字"),
            ));
        }
        if search_hit(query, "capture.language") {
            let language = m.read(cx).ocr_language_display();
            rows.push(setting(
                "截图识别语言",
                div()
                    .w(px(176.))
                    .bg(cx.theme().secondary)
                    .rounded(px(6.))
                    .child(choice(
                        command("ocr-lang", language.clone())
                            .accessibility_label(format!("截图识别语言：{language}")),
                        s.ocr_languages.clone(),
                        d.ocr_language.clone(),
                        &m,
                        |m, value| with_undo(m, |s| s.ocr_language = value.into()),
                    )),
            ));
        }
        let shown = rows.len();
        let body = if rows.is_empty() {
            page()
        } else {
            page().child(group("截图与 OCR", rows, cx))
        };
        (body, shown)
    }

    fn developer_scenario(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> (Div, usize) {
        let m = self.model.clone();
        let d = &s.draft;
        let mut body = page();
        let mut shown = 0usize;
        if search_hit(query, "developer.naming") {
            let mut styles = row().flex_wrap();
            for style in naming::styles() {
                styles = styles.child(
                    command(style, naming::label(style))
                        .selected(d.copy_formats.iter().any(|s| s == style))
                        .on_click(action(&m, move |m| {
                            with_undo(m, |s| toggle_name(&mut s.copy_formats, style));
                        })),
                );
            }
            shown += 1;
            body = body.child(group("开发者标识符转换", [styles.py_2()], cx));
        }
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
                    with_undo(m, |s| s.llm_profile = v.into());
                }
            },
        );
        let mut term_rows = Vec::new();
        if search_hit(query, "developer.style") {
            term_rows.push(draft_setting(
                "默认翻译风格",
                d.llm_profile != m.read(cx).settings.llm_profile,
                profile,
            ));
        }
        if search_hit(query, "developer.custom_styles") {
            term_rows.push(self.custom_styles_editor(d, w, cx));
        }
        if search_hit(query, "developer.glossary") {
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
            term_rows.push(
                v_flex()
                    .py_2()
                    .gap_1()
                    .child(draft_label(
                        "自定义术语表",
                        d.glossary != m.read(cx).settings.glossary,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("每行一条：source = target，或仅填原文保留不译"),
                    )
                    .child(glossary),
            );
        }
        if !term_rows.is_empty() {
            shown += term_rows.len();
            body = body.child(group("翻译风格与术语表", term_rows, cx));
        }
        if search_hit(query, "developer.scene") {
            shown += 1;
            let scene_rules_section = self.scene_rules_group(d, &style_choices, w, cx);
            body = body.child(scene_rules_section);
        }
        (body, shown)
    }

    fn data_scenario(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> (Div, usize) {
        let m = self.model.clone();
        let d = &s.draft;
        let mut body = page();
        let mut shown = 0usize;
        let mut learning_rows = Vec::new();
        let history_enabled = m.read(cx).settings.history_enabled;
        if search_hit(query, "data.history") {
            let history = &m.read(cx).history;
            let history_row = row()
                .min_h(px(48.))
                .flex_wrap()
                .child(draft_label(
                    "保存本地查询历史",
                    history_enabled != d.history_enabled,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "记录 {} · 收藏 {}",
                            history.entries.len(),
                            history.starred_count()
                        )),
                )
                .child(div().flex_1())
                .when(history.unstarred_count() > 0, |row| {
                    row.child(
                        self.history_purge_button(
                            command("clear-unstarred", "清空未收藏")
                                .tooltip("清除未收藏历史及翻译缓存"),
                            cx,
                        ),
                    )
                })
                .child(switch(
                    &m,
                    "history-enabled",
                    "保存本地查询历史",
                    d.history_enabled,
                    |d, v| d.history_enabled = v,
                ));
            learning_rows.push(
                v_flex()
                    .child(history_row)
                    .when(history_enabled, |body| {
                        body.child(
                            div()
                                .pb_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(if d.history_enabled {
                                    "关闭并保存后会清除内存和磁盘翻译缓存，保留历史和收藏。"
                                } else {
                                    "保存后清除内存和磁盘翻译缓存。重新开启仅恢复记录功能。"
                                }),
                        )
                    })
                    .children(self.history_purge_status(cx)),
            );
        }
        if search_hit(query, "data.disk_cache") {
            let can_persist = history_enabled && d.history_enabled;
            let cache_switch = instant_switch(
                &m,
                "disk-cache-enabled",
                "将翻译缓存保存到磁盘",
                can_persist && d.disk_cache_enabled,
                |settings, enabled| settings.disk_cache_enabled = enabled,
            )
            .disabled(!can_persist);
            let clear = self.cleanup_button(
                command("clear-disk-cache", "清除翻译缓存")
                    .ghost()
                    .disabled(m.read(cx).local_only()),
                "清除翻译缓存？",
                "清除内存和磁盘中的翻译缓存，保留全部历史、收藏和复习进度。".into(),
                "清除翻译缓存".into(),
                clear_translation_cache,
            );
            learning_rows.push(
                v_flex()
                    .child(setting(
                        "将翻译缓存保存到磁盘",
                        row().gap_2().child(clear).child(cache_switch),
                    ))
                    .when(!can_persist || d.disk_cache_enabled, |body| {
                        body.child(
                            div()
                                .pb_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(if !can_persist {
                                    "需先开启并保存本地查询历史。"
                                } else {
                                    "关闭会清除内存和磁盘翻译缓存。撤销只恢复开关。"
                                }),
                        )
                    }),
            );
        }
        if search_hit(query, "data.context_vocab") {
            learning_rows.push(self.target_row(
                v_flex()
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
                    ),
                SettingsTarget::Vocabulary, s, w, cx,
            ));
        }
        if search_hit(query, "data.anki") {
            let mut anki_section = v_flex()
                .child(self.target_row(instant_toggle(
                    &m,
                    "接入本地 Anki（AnkiConnect）",
                    d.anki.enabled,
                    |s, v| s.anki.enabled = v,
                ), SettingsTarget::Anki, s, w, cx))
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
                let endpoint_row = self.target_row(
                    row()
                        .gap_2()
                        .child(div().w(px(76.)).text_xs().child(draft_label(
                            "接口地址",
                            d.anki.endpoint != m.read(cx).settings.anki.endpoint,
                        )))
                        .child(div().flex_1().child(endpoint_input)),
                    SettingsTarget::AnkiEndpoint,
                    s,
                    w,
                    cx,
                );
                let app = m.read(cx);
                let anki_testing = app.anki_testing;
                let connection = app
                    .anki_connection
                    .as_ref()
                    .filter(|info| info.endpoint == d.anki.effective_endpoint());
                let anki_status = if app.anki_connection.is_none() || connection.is_some() {
                    app.anki_status.clone()
                } else {
                    None
                };
                let anki_decks = connection.map_or(&[][..], |info| info.decks.as_slice());
                let anki_models = connection.map_or(&[][..], |info| info.models.as_slice());
                let verified_fields = connection
                    .filter(|info| {
                        info.model == d.anki.effective_model() && !info.field_names.is_empty()
                    })
                    .map(|info| info.field_names.as_slice());
                anki_section = anki_section.child(
                    v_flex()
                        .gap_2()
                        .p_2()
                        .mb_2()
                        .rounded(px(8.))
                        .bg(cx.theme().muted)
                        .child(endpoint_row)
                        .child(
                            row()
                                .gap_2()
                                .child(div().w(px(76.)).text_xs().child(draft_label(
                                    "牌组 / 模板",
                                    d.anki.deck != app.settings.anki.deck
                                        || d.anki.model != app.settings.anki.model,
                                )))
                                .child(div().flex_1().child(deck_input))
                                .child(div().flex_1().child(model_input)),
                        )
                        .child(
                            row()
                                .gap_2()
                                .child(div().w(px(76.)).text_xs().child(draft_label(
                                    "卡片标签",
                                    d.anki.tags != app.settings.anki.tags,
                                )))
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
                let sample = crate::history::HistoryEntry {
                    source: "example".into(),
                    translation: "示例".into(),
                    phonetic: "ɪɡˈzɑːmpəl".into(),
                    context_sentence: "This is an example sentence.".into(),
                    ..Default::default()
                };
                let preview_fields = crate::anki::preview_field_mapping(
                    d.anki.effective_model(),
                    verified_fields,
                    &sample,
                    d.context_vocab_enabled,
                );
                let tags_label = crate::anki::effective_tags(&d.anki.tags).join(", ");
                let mut preview = v_flex()
                    .gap_1()
                    .p_2()
                    .mb_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap_2()
                            .text_xs()
                            .child(div().text_color(cx.theme().muted_foreground).child(
                                if verified_fields.is_some() {
                                    "字段预览 · 已读取模板"
                                } else {
                                    "示例字段 · 测试连接后读取模板"
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(sample.source.clone()),
                            ),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .gap_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("牌组 {}", d.anki.effective_deck()))
                            .child(format!("模板 {}", d.anki.effective_model()))
                            .child(format!("标签 {tags_label} + 词头、语言和字段标识")),
                    );
                for (name, value) in preview_fields {
                    preview = preview.child(
                        row()
                            .items_start()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .w(px(76.))
                                    .truncate()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(name),
                            )
                            .child(div().flex_1().min_w_0().child(if value.trim().is_empty() {
                                "（空）".to_owned()
                            } else {
                                value
                            })),
                    );
                }
                anki_section = anki_section.child(preview);
            }
            learning_rows.push(anki_section);
        }
        if !learning_rows.is_empty() {
            shown += learning_rows.len();
            body = body.child(group("学习与数据", learning_rows, cx));
        }
        let mut data_rows = Vec::new();
        if search_hit(query, "data.storage_data") {
            data_rows.push(self.storage_row(s, false, cx));
        }
        if search_hit(query, "data.storage_dictionary") {
            data_rows.push(self.storage_row(s, true, cx));
        }
        if !data_rows.is_empty() {
            shown += data_rows.len();
            body = body.child(group("存储路径", data_rows, cx));
        }
        (body, shown)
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
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(draft_label(
                            "自定义快捷风格",
                            d.custom_styles != m.read(cx).settings.custom_styles,
                        ))
                        .child(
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
                                    m.request_ui_refresh();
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
                                            m.request_ui_refresh();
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
                                        m.request_ui_refresh();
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
                                                m.request_ui_refresh();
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
        group(
            draft_label(
                "应用场景与偏好",
                d.app_scene_rules != m.read(cx).settings.app_scene_rules,
            ),
            rows,
            cx,
        )
    }

    fn storage_row(&self, s: &SettingsUi, dictionary: bool, cx: &App) -> Div {
        let paths = s.storage_draft.normalized();
        let current = if dictionary {
            s.original_storage.effective_dictionary_dir()
        } else {
            s.original_storage.effective_data_dir()
        };
        let (label, pending, customized) = if dictionary {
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
        let changed = current != pending
            || (dictionary && paths.dictionary_dir != s.original_storage.dictionary_dir);
        let path = pending.display().to_string();
        let detail = |caption: &'static str, path: &std::path::Path| {
            let value = path.display().to_string();
            v_flex()
                .min_w_0()
                .flex_1()
                .gap_1()
                .when(!caption.is_empty(), |column| {
                    column.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(caption),
                    )
                })
                .child(
                    div()
                        .id(format!("{label}-{caption}"))
                        .text_sm()
                        .truncate()
                        .child(value.clone())
                        .tooltip(move |window, cx| {
                            Tooltip::new(value.clone())
                                .max_w(px(480.))
                                .whitespace_normal()
                                .build(window, cx)
                        }),
                )
        };
        let preview = if changed {
            row()
                .w_full()
                .child(detail("当前", &current))
                .child("→")
                .child(detail(
                    if dictionary && !customized {
                        "保存后 · 跟随配置"
                    } else {
                        "保存后"
                    },
                    &pending,
                ))
        } else if dictionary && !customized {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("跟随配置目录")
        } else {
            detail("", &current)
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
                r.child(self.copy_label_button(
                    format!("copy-{label}"),
                    if changed { "复制新路径" } else { "复制" },
                    move |model, button| model.copy_text(&path, Some(button)),
                    cx,
                ))
            })
            .child(
                command(format!("open-{label}"), "打开当前")
                    .on_click(move |_, _, _| platform::open_dir(&current)),
            )
            .child(
                command(format!("choose-{label}"), "选择目录…").on_click(action(
                    &self.model,
                    move |m| {
                        let Some(path) =
                            platform::pick_folder(platform::main_window(), Some(&pending), label)
                        else {
                            return;
                        };
                        let Some(s) = &mut m.settings_ui else { return };
                        if dictionary {
                            s.storage_draft.dictionary_dir = path.display().to_string();
                            return;
                        }
                        s.storage_draft.data_dir = path.display().to_string();
                        match config::load_from(&path.join("settings.json")) {
                            Ok(existing) => {
                                s.error = None;
                                if let Some(mut settings) = existing {
                                    s.tests.clear();
                                    s.model_lists.clear();
                                    settings.language_pair.clone_from(&s.draft.language_pair);
                                    settings.context_vocab_enabled = s.draft.context_vocab_enabled;
                                    settings.anki.clone_from(&s.draft.anki);
                                    if !s.creds.is_empty()
                                        || !s.cleared.is_empty()
                                        || !s.removed_services.is_empty()
                                    {
                                        settings.services.clone_from(&s.draft.services);
                                    }
                                    let original = s.original().clone();
                                    s.draft.restore_instant_delta(&settings, &original);
                                    m.dark =
                                        s.draft.dark_mode.unwrap_or_else(platform::is_dark_mode);
                                    m.window_revision += 1;
                                }
                            }
                            Err(err) => s.error = Some(err),
                        }
                    },
                )),
            );
        v_flex()
            .py_2()
            .gap_2()
            .child(
                row()
                    .flex_wrap()
                    .child(draft_label(label, changed))
                    .child(controls.ml_auto()),
            )
            .child(preview)
    }

    fn services(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
        scroll: &ScrollHandle,
    ) -> (Div, usize) {
        let model = self.model.clone();
        let list = &s.draft.services;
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
        let compact = w.viewport_size().width < px(690. * model.read(cx).active_ui_scale());
        let menu_model = model.clone();
        let searching = !query.trim().is_empty();
        let mut body = page().gap_2();
        let mut shown = 0usize;
        let network_matches = !searching || search_hit(query, "engines.network");
        if network_matches {
            if searching {
                shown += 1;
            }
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(network),
            );
        }
        if search_hit(query, "engines.hedged") {
            shown += 1;
            let label = "等待过久时同时请求备用引擎";
            body = body.child(group(
                "翻译策略",
                [row().min_h(px(48.)).gap_2()
                    .child(v_flex().flex_1().min_w_0()
                        .child(label)
                        .child(div()
                            .text_size(rems(13. / 14.))
                            .text_color(cx.theme().muted_foreground)
                            .child("极简默认依次尝试。开启后，900 ms 无首字会再发原文，可能额外计费。")))
                    .child(instant_switch(
                        &model,
                        label,
                        label,
                        s.draft.hedged_minimal_enabled,
                        |settings, enabled| settings.hedged_minimal_enabled = enabled,
                    ))],
                cx,
            ));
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
                                        move |app| {
                                            add_preset(app, name, base_url, preset_model, fetch)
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
                                    with_undo(m, |s| {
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
        let generic_enabled = searching && search_hit(query, "engines.enabled");
        let generic_available = searching && search_hit(query, "engines.available");
        let mut enabled_cards: Vec<AnyElement> = Vec::new();
        let mut available_cards: Vec<AnyElement> = Vec::new();
        let mut group_positions = [0usize; 2];
        for name in &list.order {
            let Some(svc) = list.resolve(name) else {
                continue;
            };
            let missing = missing_service_field(s, svc);
            let needs_config = missing.is_some();
            let changed = service_draft_changed(s, &model.read(cx).settings, svc);
            let status = match svc {
                _ if needs_config => "待配置",
                Service::Custom(_) => "OpenAI 兼容",
                Service::Dictionary => "本地离线",
                _ if svc.required_keys().is_empty() => "免密钥",
                _ => "已配置",
            };
            let label = svc.label(list);
            let on = list.enabled.contains(name);
            let index = group_positions[usize::from(on)];
            group_positions[usize::from(on)] += 1;
            let group_len = if on {
                list.enabled.len()
            } else {
                list.order.len().saturating_sub(list.enabled.len())
            };
            let provider_match = service_matches_query(query, svc, label, status);
            let zone_match = if on {
                generic_enabled
            } else {
                generic_available
            };
            if searching && !provider_match && !zone_match {
                continue;
            }
            shown += 1;
            let id = svc.name();
            let key_up = id.clone();
            let key_down = id.clone();
            let drag = ServiceDrag {
                service: id.clone(),
                label: label.to_owned(),
                enabled: on,
            };
            let drop_target = |card: Stateful<Div>| {
                card.when(dragging, |card| {
                    card.child(service_drop_targets(&model, index, on))
                })
            };
            let local_offline = svc == Service::Dictionary;
            let tone = service_tone(on, local_offline, needs_config);
            let tone_color = service_tone_color(tone, cx);
            let test = s.tests.get(&svc);
            if let Some(test) = test {
                if !test.running && test.ok {
                    let started = TEST_STARTED_AT.with(|starts| starts.borrow_mut().remove(&svc));
                    if let Some(started) = started {
                        TEST_LAST_LATENCY.with(|latency| {
                            latency.borrow_mut().insert(svc, started.elapsed());
                        });
                    }
                } else if !test.running {
                    TEST_STARTED_AT.with(|starts| {
                        starts.borrow_mut().remove(&svc);
                    });
                }
            }
            let health_color = match test {
                Some(t) if !t.running && t.ok => cx.theme().success,
                Some(t) if !t.running => cx.theme().danger,
                _ => tone_color,
            };
            let latency = test
                .filter(|test| !test.running && test.ok)
                .and_then(|_| latency_for(svc));
            let mut card = style::surface(cx)
                .id(format!("service-{id}"))
                .relative()
                .flex()
                .flex_col()
                .px(px(15.))
                .py_1()
                .gap_1();
            if let Service::Custom(uuid) = svc
                && s.removed_services.contains(&uuid)
            {
                let pending = card
                    .child(
                        row()
                            .min_h(px(45.))
                            .child(div().min_w_0().flex_1().truncate().child(label.to_owned()))
                            .child(div().text_color(cx.theme().danger).child("待删除"))
                            .child(
                                command(format!("restore-service-{id}"), "恢复")
                                    .accessibility_label(format!("恢复服务 {label}"))
                                    .on_click(edit(&model, move |ui| {
                                        ui.toggle_service_removal(uuid)
                                    })),
                            ),
                    )
                    .into_any_element();
                if on {
                    enabled_cards.push(pending);
                } else {
                    available_cards.push(pending);
                }
                continue;
            }
            if s.target == Some(SettingsTarget::Service(svc)) {
                let anchor = ScrollAnchor::for_handle(scroll.clone());
                anchor.scroll_to(w, cx);
                card = card.anchor_scroll(Some(anchor));
            }
            let bilibili_badge = (svc == Service::IndexTranslate).then(|| {
                let active = Service::IndexTranslate.model_name(&list.index_translate.model);
                active
                    .strip_prefix("Index-Translate-")
                    .unwrap_or(active)
                    .to_owned()
            });
            let line = row()
                .min_w_0()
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
                .when(on, |line| {
                    let model = model.clone();
                    line.child(
                        Switch::new(format!("enable-{id}"))
                            .accessibility_label(format!("启用{}", svc.label(list)))
                            .checked(true)
                            .on_click(move |_, _, cx| {
                                model.update(cx, |app, _| toggle_engine(app, svc));
                            }),
                    )
                })
                .when(!on, |line| {
                    let label = if needs_config { "配置" } else { "启用" };
                    line.child(
                        command(format!("enable-{id}"), label)
                            .accessibility_label(format!("{label}{}", svc.label(list)))
                            .on_click(action(&model, move |app| toggle_engine(app, svc))),
                    )
                })
                .child(
                    command(format!("expand-{id}"), label.to_owned())
                        .ghost()
                        .min_w_0()
                        .flex_shrink_1()
                        .max_w(relative(if compact { 0.6 } else { 0.35 }))
                        .tooltip(label.to_owned())
                        .on_click(edit(&model, move |s| {
                            s.expanded = if s.expanded == Some(svc) {
                                None
                            } else {
                                Some(svc)
                            }
                        })),
                );
            let details = row()
                .min_w_0()
                .flex_wrap()
                .child(
                    row()
                        .flex_shrink_0()
                        .gap_1()
                        .child(style::dot(health_color))
                        .when(changed, |status| status.child(draft_dot()))
                        .when(needs_config && on, |row| {
                            row.child(
                                command(format!("configure-{id}"), "配置")
                                    .accessibility_label(format!("配置{}", svc.label(list)))
                                    .on_click(edit(&model, move |ui| {
                                        ui.locate(SettingsTarget::Service(svc))
                                    })),
                            )
                        })
                        .when(!needs_config || (compact && !on), |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(cx.theme().secondary)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(status),
                            )
                        }),
                )
                .when_some(latency, |line, elapsed| {
                    line.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} ms", elapsed.as_millis().max(1))),
                    )
                })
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
                .when_some(test, |line, test| {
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
                });
            let controls = row()
                .flex_shrink_0()
                .gap_0()
                .child(
                    tool(format!("up-{id}"), "arrow-up", "上移")
                        .disabled(index == 0)
                        .on_click(action(&model, move |m| {
                            reorder_service(m, &key_up, index.saturating_sub(1));
                        })),
                )
                .child(
                    tool(format!("down-{id}"), "arrow-down", "下移")
                        .disabled(index + 1 >= group_len)
                        .on_click(action(&model, move |m| {
                            reorder_service(m, &key_down, index + 2);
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
            let details = details.child(controls);
            card = if compact {
                card.child(line).child(details.pb_1())
            } else {
                card.child(line.child(details.flex_1()))
            };
            if s.expanded != Some(svc) {
                let target = drop_target(card).into_any_element();
                if on {
                    enabled_cards.push(target);
                } else {
                    available_cards.push(target);
                }
                continue;
            }
            let saved = &s.original().services;
            let saved_custom = saved
                .custom
                .iter()
                .find(|item| Service::Custom(item.id) == svc);
            if let Service::Custom(uuid) = svc
                && let Some(custom) = list.custom.iter().find(|c| c.id == uuid)
            {
                card = card.child(self.service_field(
                    &id,
                    (
                        "名称",
                        "名称",
                        saved_custom.map(|item| &item.name) != Some(&custom.name),
                    ),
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
                    (
                        "接口地址",
                        "接口地址",
                        match svc {
                            Service::OpenAI => saved.openai.base_url != api.base_url,
                            _ => saved_custom.is_none_or(|item| item.api.base_url != api.base_url),
                        },
                    ),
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
            let model_name = service_model(list, svc);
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
                                with_undo(m, |s| {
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
                        service_model(saved, svc) != Some(value),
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
                if s.cleared.contains(&key) {
                    self.fields.remove(&format!("secret-{key}"));
                    card = card.child(
                        row()
                            .flex_wrap()
                            .child(draft_label(key_label(&key), true))
                            .child(div().flex_1())
                            .child(div().text_color(cx.theme().danger).child("待清除"))
                            .child(
                                command(format!("restore-secret-{key}"), "恢复")
                                    .accessibility_label(format!("恢复凭据 {}", key_label(&key)))
                                    .on_click(edit(&model, move |ui| {
                                        ui.toggle_secret_clear(svc, &key)
                                    })),
                            ),
                    );
                    continue;
                }
                let visible = s.visible_secrets.contains(&key);
                let field_key = key.clone();
                let show = key.clone();
                let clear = key.clone();
                let value = s.creds.get(&key).cloned().unwrap_or_default();
                let can_clear = s.configured.contains(&key) || !value.trim().is_empty();
                let hint = if s.configured.contains(&key) {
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
                            s.creds.insert(field_key.clone(), v);
                        }
                    },
                );
                card = card
                    .child(draft_label(
                        key_label(&key),
                        s.creds
                            .get(&key)
                            .is_some_and(|value| !value.trim().is_empty()),
                    ))
                    .child(
                        row()
                            .child(div().flex_1().child(input))
                            .child(
                                tool(
                                    format!("eye-{key}"),
                                    "eye",
                                    if visible {
                                        "隐藏凭据"
                                    } else {
                                        "显示凭据"
                                    },
                                )
                                .toggled(visible)
                                .on_click(edit(&model, move |s| {
                                    if !s.visible_secrets.remove(&show) {
                                        s.visible_secrets.insert(show.clone());
                                    }
                                })),
                            )
                            .child(
                                tool(format!("clear-{key}"), "x", "清除凭据")
                                    .disabled(!can_clear)
                                    .on_click(edit(&model, move |ui| {
                                        ui.toggle_secret_clear(svc, &clear)
                                    })),
                            ),
                    );
            }
            let running = test.is_some_and(|t| t.running);
            let test_model = model.clone();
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
                .on_click(move |_, _, cx| {
                    TEST_STARTED_AT.with(|starts| {
                        starts.borrow_mut().insert(svc, Instant::now());
                    });
                    test_model.update(cx, |m, _| m.test_service(svc));
                }),
            );
            if let Service::Custom(uuid) = svc {
                actions = actions.child(
                    command(format!("remove-{id}"), "删除服务")
                        .on_click(edit(&model, move |ui| ui.toggle_service_removal(uuid))),
                );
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
            if s.target == Some(SettingsTarget::Service(svc))
                && let Some(key) = missing.as_ref()
                && let Some((input, _, _)) = self.fields.get(key)
            {
                input.focus_handle(cx).focus(w, cx);
            }
            let target = drop_target(card.pb_2()).into_any_element();
            if on {
                enabled_cards.push(target);
            } else {
                available_cards.push(target);
            }
        }
        let mut preset_cards: Vec<AnyElement> = Vec::new();
        for &(menu_label, name, base_url, preset_model, fetch) in CUSTOM_SERVICE_PRESETS {
            let already = list
                .custom
                .iter()
                .any(|custom| custom.name.trim().eq_ignore_ascii_case(name));
            if already {
                continue;
            }
            let catalog_id = preset_catalog_id(name);
            if searching && !search_hit(query, catalog_id) && !generic_available {
                continue;
            }
            shown += 1;
            let badge = if fetch && !preset_model.is_empty() {
                "添加"
            } else {
                "配置"
            };
            let endpoint = if base_url.is_empty() {
                "接口地址待填写".to_owned()
            } else {
                base_url.to_owned()
            };
            let model_text = if preset_model.is_empty() {
                "模型待填写".to_owned()
            } else {
                preset_model.to_owned()
            };
            let card = style::surface(cx)
                .id(format!("preset-{catalog_id}"))
                .flex()
                .items_center()
                .gap_3()
                .px(px(15.))
                .py(px(10.))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::MEDIUM).child(menu_label))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{endpoint} · {model_text}")),
                        ),
                )
                .child(
                    command(format!("preset-add-{catalog_id}"), badge)
                        .on_click(action(&model, move |app| {
                            add_preset(app, name, base_url, preset_model, fetch)
                        })),
                );
            preset_cards.push(card.into_any_element());
        }
        if !enabled_cards.is_empty() || !searching {
            let count = enabled_cards.len();
            body = body.child(zone_heading(
                "已启用",
                if list.order != model.read(cx).settings.services.order {
                    "顺序待保存"
                } else {
                    ""
                },
                count,
                cx,
            ));
            if enabled_cards.is_empty() {
                body = body.child(
                    div()
                        .py_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("尚未启用任何引擎，从下方可用引擎库接入。"),
                );
            }
            for card in enabled_cards {
                body = body.child(card);
            }
        }
        if !available_cards.is_empty() || !preset_cards.is_empty() {
            let count = available_cards.len() + preset_cards.len();
            body = body.child(zone_heading("可用引擎库", "", count, cx));
            for card in available_cards.into_iter().chain(preset_cards) {
                body = body.child(card);
            }
        }
        if searching && shown == 0 {
            return (page(), 0);
        }
        (body, shown)
    }

    fn service_field(
        &mut self,
        id: &str,
        (label, hint, changed): (&'static str, &'static str, bool),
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
            .child(div().w(px(90.)).child(draft_label(label, changed)))
            .child(div().flex_1().child(input))
    }

    fn hotkeys(&mut self, s: &SettingsUi, cx: &mut Context<Self>, query: &str) -> (Div, usize) {
        let m = self.model.clone();
        let hk = &s.draft.hotkeys;
        let searching = !query.trim().is_empty();
        let issues = crate::app::hotkey_issues(hk);
        let binding = |id: &'static str, label: &'static str| {
            let changed = shortcut_differs(hk, &m.read(cx).settings.hotkeys, id);
            let controls = row()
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
                ));
            v_flex()
                .child(
                    row()
                        .min_h(px(48.))
                        .flex_wrap()
                        .justify_between()
                        .child(draft_label(label, changed))
                        .child(controls),
                )
                .when_some(issues.get(id), |row, issue| {
                    row.child(
                        div()
                            .pb_2()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(issue.clone()),
                    )
                })
        };
        let heading = |scope: &'static str, entries: &[(&'static str, &'static str)]| {
            let ids: Vec<_> = entries.iter().map(|&(id, _)| id).collect();
            let defaults = config::HotkeySettings::default();
            let changed = ids.iter().any(|id| shortcut_differs(hk, &defaults, id));
            row()
                .child(format!("{scope}快捷键"))
                .child(div().flex_1())
                .when(!searching, |row| {
                    row.child(
                        command(format!("reset-{scope}"), format!("重置{scope}快捷键"))
                            .disabled(!changed)
                            .on_click(edit(&m, move |ui| reset_shortcut_group(ui, &ids))),
                    )
                })
        };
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
        let input_matches = search_hit(query, "hotkeys.input");
        let mut body = page();
        let mut shown = 0usize;
        if !global.is_empty() {
            shown += 1;
            body = body.child(group(
                heading("全局", &global),
                global.iter().map(|&(id, label)| binding(id, label)),
                cx,
            ));
        }
        if !panel.is_empty() {
            shown += 1;
            body = body.child(group(
                heading("浮窗", &panel),
                panel.iter().map(|&(id, label)| binding(id, label)),
                cx,
            ));
        }
        if input_matches {
            shown += 1;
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
                ],
                cx,
            ));
        }
        if searching && shown == 0 {
            return (page(), 0);
        }
        (body, shown)
    }

    fn diagnostics_group(&self, searching: bool, cx: &Context<Self>) -> Div {
        let model = &self.model;
        let app = model.read(cx);
        let expanded = self.diagnostics_advanced || searching || app.probe_countdown.is_some();
        let mut rows = vec![
            row()
                .flex_wrap()
                .py_2()
                .child(self.copy_label_button(
                    "copy-diag-summary".into(),
                    "复制摘要",
                    GlosynApp::copy_diagnostics_summary,
                    cx,
                ))
                .child(
                    command("export-diag", "导出诊断报告")
                        .on_click(action(model, GlosynApp::export_diagnostics_report)),
                )
                .child(div().flex_1())
                .when(!searching, |row| {
                    row.child(
                        command(
                            "diag-advanced",
                            if expanded {
                                "收起日志与采样"
                            } else {
                                "日志与采样"
                            },
                        )
                        .ghost()
                        .aria_expanded(expanded)
                        .disabled(app.probe_countdown.is_some())
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.diagnostics_advanced = !panel.diagnostics_advanced;
                            cx.notify();
                        })),
                    )
                }),
        ];
        if expanded {
            rows.push(instant_toggle(
                model,
                "持续写入诊断日志",
                app.settings.diagnostics_logging,
                |settings, value| settings.diagnostics_logging = value,
            ));
            let label = match app.probe_countdown {
                Some(0) => "采样中…".into(),
                Some(seconds) => format!("{seconds} 秒后采样"),
                None => "3 秒后采样".into(),
            };
            rows.push(setting(
                "应用兼容性",
                command("probe-window", label)
                    .disabled(app.probe_countdown.is_some())
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.diagnostics_advanced = true;
                        panel.model.update(cx, |app, _| app.start_window_probe());
                        cx.notify();
                    })),
            ));
        }
        if app.probe_countdown.is_some_and(|seconds| seconds > 0) {
            rows.push(div().py_2().text_sm().child("请切换到目标应用并选中文字"));
        }
        if let Some(result) = &app.probe_status {
            let (message, color) = match result {
                Ok(summary) => (summary, cx.theme().muted_foreground),
                Err(error) => (error, cx.theme().danger),
            };
            rows.push(
                div()
                    .py_2()
                    .text_sm()
                    .text_color(color)
                    .child(message.clone()),
            );
        }
        group("故障排查与诊断", rows, cx)
    }

    fn about(
        &mut self,
        s: &SettingsUi,
        w: &mut Window,
        cx: &mut Context<Self>,
        query: &str,
    ) -> (Div, usize) {
        let m = self.model.clone();
        let u = &s.draft.update;
        let compact = w.viewport_size().width < px(510. * m.read(cx).active_ui_scale());
        let build = format!(
            "v{} ({})",
            updater::current_version(),
            env!("GLOSYN_GIT_HASH")
        );
        let platform = format!("Windows {}  /  MIT License", std::env::consts::ARCH);
        let version = format!("{build}  /  {platform}");
        let brand = v_flex()
            .items_center()
            .gap_1()
            .child(style::logo(m.read(cx).dark, 50.))
            .child(title("Glosyn").text_size(rems(1.46)))
            .child(
                self.copy_label_button(
                    "version".into(),
                    if compact { build } else { version.clone() },
                    move |model, button| model.copy_text(&version, Some(button)),
                    cx,
                )
                .tooltip("复制版本信息"),
            )
            .when(compact, |brand| {
                brand.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(platform),
                )
            });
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
                    with_undo(m, |s| s.update.mirror = v.into());
                } else if let Some(s) = &mut m.settings_ui {
                    s.draft.update.mirror = v.into();
                }
            },
        );
        let advanced = self.update_advanced || !query.is_empty();
        let mut rows = Vec::new();
        if query.is_empty() {
            rows.push(
                row().py_1().child(
                    command(
                        "update-advanced",
                        if advanced {
                            "收起高级选项"
                        } else {
                            "高级选项 · 预览版与镜像"
                        },
                    )
                    .ghost()
                    .aria_expanded(advanced)
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.update_advanced = !panel.update_advanced;
                        cx.notify();
                    })),
                ),
            );
        }
        if advanced {
            rows.push(instant_toggle(
                &m,
                "接收预览版更新",
                u.include_prerelease,
                |settings, enabled| settings.update.include_prerelease = enabled,
            ));
            rows.push(draft_setting(
                "下载加速镜像",
                u.mirror != m.read(cx).settings.update.mirror,
                mirror,
            ));
        }
        if advanced && preset.is_none() {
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
        rows.push(setting(
            "更新方式",
            segments(
                "update-policy",
                &[
                    ("手动检查", UpdatePolicy::Manual),
                    ("有新版时提醒", UpdatePolicy::Notify),
                    ("后台下载，退出时安装", UpdatePolicy::InstallOnExit),
                ],
                u.policy(),
                &m,
                |settings, policy| settings.update.set_policy(policy),
                cx,
            ),
        ));
        let app = m.read(cx);
        let state = app.update_state.clone();
        let mut actions = row().flex_wrap();
        let has_download = state
            .available_info()
            .is_some_and(|info| info.asset_url.is_some());
        if !app.local_only() && state.can_auto_check() && (!has_download || advanced) {
            let label = if has_download {
                "重新检查"
            } else if matches!(state, UpdateState::Failed { .. }) {
                "重试检查"
            } else {
                "检查更新"
            };
            actions = actions
                .child(command("check", label).on_click(action(&m, GlosynApp::check_updates)));
        }
        let status = match &state {
            _ if m.read(cx).local_only() => updater::session::LOCAL_UPDATE_PAUSED.into(),
            UpdateState::Idle => format!("当前版本 v{}", updater::current_version()),
            UpdateState::Checking => "正在检查…".into(),
            UpdateState::UpToDate { checked_at } => {
                let minutes = checked_at.elapsed().unwrap_or_default().as_secs() / 60;
                match minutes {
                    0 => "已是最新版本（刚刚检查）".into(),
                    _ => format!("已是最新版本（{minutes} 分钟前检查）"),
                }
            }
            UpdateState::Skipped { tag } => format!("已跳过 {tag}"),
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
                } else if app.settings.update.auto_installs(&info.tag) {
                    format!(
                        "新版本 {} 已就绪（从托盘退出时安装，也可立即重启更新）",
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
                        .disabled(m.read(cx).local_only())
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
                        m.read(cx).local_only(),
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
                card = card.child(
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
                        .child(
                            self.copy_label_button(
                                "copy-release-sha".into(),
                                "复制校验值",
                                move |model, button| model.copy_text(&full_hash, Some(button)),
                                cx,
                            )
                            .ghost(),
                        ),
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
                        .disabled(m.read(cx).local_only())
                        .on_click(action(&m, GlosynApp::retry_install_update)),
                );
            }
            if info.asset_url.is_some()
                && !state.is_busy()
                && (!has_staged_retry || advanced)
                && !matches!(state, UpdateState::ReadyToRestart { .. })
            {
                let label = if has_staged_retry {
                    "重新下载"
                } else if matches!(state, UpdateState::Failed { .. }) {
                    "重试下载"
                } else {
                    "下载更新"
                };
                actions = actions.child(
                    command("download", label)
                        .disabled(m.read(cx).local_only())
                        .on_click(action(&m, move |m| m.start_update_download(&info.tag))),
                );
            }
            if matches!(state, UpdateState::Downloading { .. }) {
                actions = actions.child(
                    command("cancel-download", "取消下载")
                        .on_click(action(&m, |m| m.cancel_update_download())),
                );
            }
            if !state.is_busy() && (matches!(state, UpdateState::Available(_)) || advanced) {
                actions = actions.child(
                    command("skip", "跳过该版本")
                        .ghost()
                        .disabled(m.read(cx).local_only())
                        .on_click(action(&m, move |m| m.skip_update_version(&tag))),
                );
            }
        }
        if matches!(state, UpdateState::ReadyToRestart { .. }) {
            actions = actions.child(
                command("restart", "重启更新")
                    .primary()
                    .disabled(m.read(cx).local_only())
                    .on_click(action(&m, |m| m.apply_ready_update(false))),
            );
        }
        let mut status_row = v_flex().gap_1().child(
            setting(&status, actions)
                .id("update-status")
                .role(Role::Status)
                .aria_label(status),
        );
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

        let searching = !query.trim().is_empty();
        let show_brand = search_hit(query, "about.brand");
        let show_update = search_hit(query, "about.update");
        let show_diag = search_hit(query, "about.diagnostics");
        let mut body = page();
        let mut shown = 0usize;
        if show_brand {
            shown += 1;
            body = body.child(brand).child(
                row()
                    .flex_wrap()
                    .child(
                        command("whats-new", "查看本版更新内容")
                            .on_click(action(&m, GlosynApp::open_whats_new)),
                    )
                    .when(
                        m.read(cx)
                            .whats_new
                            .as_ref()
                            .is_some_and(|note| note.deferred_banner),
                        |row| {
                            row.child(
                                command("dismiss-whats-new", "标为已读")
                                    .ghost()
                                    .on_click(action(&m, GlosynApp::dismiss_whats_new_banner)),
                            )
                        },
                    ),
            );
        }
        if show_update {
            shown += 1;
            body = body.child(group("版本更新", rows, cx));
        }
        if show_diag {
            shown += 1;
            body = body.child(self.diagnostics_group(searching, cx));
        }
        if show_brand {
            body = body.child(
                row()
                    .flex_wrap()
                    .child(
                        command("project", "GitHub 项目")
                            .disabled(m.read(cx).local_only())
                            .ghost()
                            .on_click(|_, _, cx| cx.open_url(env!("CARGO_PKG_REPOSITORY"))),
                    )
                    .child(
                        command("release-page", "Releases 版本发布页")
                            .disabled(m.read(cx).local_only())
                            .ghost()
                            .on_click(|_, _, cx| cx.open_url(updater::RELEASES_PAGE_URL)),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("GPUI Kit · {}", env!("GLOSYN_RUSTC_VER"))),
                    ),
            );
        }
        if searching && shown == 0 {
            return (page(), 0);
        }
        (body, shown)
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
        GLOBAL_HOTKEY_SEARCH, SETTING_CATALOG, Scenario, ScrollSlot, ServiceTone, catalog_entry,
        catalog_scenarios, hotkey_binding_matches, matches_setting_query, scenario_entry_matches,
        search_catalog, search_hit, service_matches_query, service_tone, view_scroll_slot,
    };
    use crate::{app::SettingsTab, config, translate::Service};
    use gpui_kit::{ScrollHandle, point, px};
    use std::collections::{HashMap, HashSet};

    #[test]
    fn immediate_undo_and_path_copy_leave_secret_and_glossary_drafts_until_save() {
        let Some(mut clipboard) = crate::selection::isolated_clipboard() else {
            return;
        };
        let mut app = crate::app::GlosynApp::for_test();
        app.open_settings();
        let original = app.settings.dark_mode;
        super::with_undo(&mut app, |state| state.dark_mode = Some(true));
        let ui = app.settings_ui.as_mut().unwrap();
        assert!(!ui.has_unsaved_changes());
        ui.creds
            .insert(crate::keys::OPENAI_KEY.into(), "test-credential".into());
        ui.draft.glossary = "desk = 书桌".into();
        super::undo_last_instant(&mut app);
        assert_eq!(app.settings.dark_mode, original);
        assert!(app.copy_text("sample-path", Some("copy-path")));
        assert_eq!(clipboard.get_text().unwrap(), "sample-path");
        let ui = app.settings_ui.as_ref().unwrap();
        assert!(ui.has_unsaved_changes());
        assert_eq!(ui.creds[crate::keys::OPENAI_KEY], "test-credential");
        assert_eq!(ui.draft.glossary, "desk = 书桌");
        assert!(app.settings.glossary.is_empty());
        app.save_settings();
        assert_eq!(config::load().unwrap().glossary, "desk = 书桌");
        assert!(!app.settings_ui.as_ref().unwrap().has_unsaved_changes());
    }

    #[test]
    fn resetting_global_shortcuts_only_updates_its_draft_group() {
        let mut app = crate::app::GlosynApp::for_test();
        app.settings.hotkeys.set_enabled(config::HK_OCR, false);
        app.settings.hotkeys.panel = "Ctrl+Alt+Shift+F6".into();
        let saved = app.settings.hotkeys.clone();
        app.open_settings();
        let ui = app.settings_ui.as_mut().unwrap();
        ui.draft.hotkeys.app.pin = "Ctrl+Alt+M".into();
        ui.draft.hotkeys.set_enabled(config::HK_APP_HISTORY, false);
        let global: Vec<_> = crate::app::GLOBAL_SHORTCUTS
            .iter()
            .map(|&(id, _, _)| id)
            .collect();
        super::reset_shortcut_group(ui, &global);
        assert!(ui.draft.hotkeys.is_enabled(config::HK_OCR));
        assert_eq!(
            ui.draft.hotkeys.panel,
            config::HotkeySettings::default().panel
        );
        assert_eq!(ui.draft.hotkeys.app.pin, "Ctrl+Alt+M");
        assert!(!ui.draft.hotkeys.is_enabled(config::HK_APP_HISTORY));
        assert!(ui.has_unsaved_changes());
        assert_eq!(app.settings.hotkeys, saved);
        app.close_settings();
        assert_eq!(app.settings.hotkeys, saved);
        assert!(!config::settings_path().exists());
    }

    #[test]
    fn engine_missing_fields_and_keyless_enable_follow_the_active_configuration() {
        use super::{SettingsTarget, missing_service_field, toggle_engine};
        let mut app = crate::app::GlosynApp::for_test();
        app.open_settings();
        toggle_engine(&mut app, Service::Google);
        assert!(app.settings.service_enabled("google"));
        assert!(!app.settings_ui.as_ref().unwrap().has_unsaved_changes());
        assert!(config::load().unwrap().service_enabled("google"));
        toggle_engine(&mut app, Service::Baidu);
        let ui = app.settings_ui.as_mut().unwrap();
        assert_eq!(ui.target, Some(SettingsTarget::Service(Service::Baidu)));
        assert_eq!(
            missing_service_field(ui, Service::Baidu).as_deref(),
            Some("secret-baidu-appid")
        );
        assert!(!ui.draft.service_enabled("baidu"));
        ui.creds
            .insert(crate::keys::BAIDU_APPID.into(), "sample".into());
        assert_eq!(
            missing_service_field(ui, Service::Baidu).as_deref(),
            Some("secret-baidu-key")
        );
        ui.creds
            .insert(crate::keys::BAIDU_KEY.into(), "test-only".into());
        toggle_engine(&mut app, Service::Baidu);
        assert!(!app.settings.service_enabled("baidu"));
        assert!(
            app.settings_ui
                .as_ref()
                .unwrap()
                .draft
                .service_enabled("baidu")
        );
        app.save_settings();
        assert!(app.settings.service_enabled("baidu"));
        assert!(!app.settings_ui.as_ref().unwrap().has_unsaved_changes());
    }

    #[test]
    fn engine_toggle_undo_keeps_new_service_draft_without_reenabling_the_engine() {
        let mut app = crate::app::GlosynApp::for_test();
        app.open_settings();
        super::add_preset(&mut app, "Example", "http://localhost:1/v1", "demo", false);
        let draft = app.settings_ui.as_ref().unwrap().draft.clone();
        for service in [Service::Google, Service::Dictionary] {
            let id = service.name();
            let saved = app.settings.service_enabled(&id);
            super::toggle_engine(&mut app, service);
            assert_ne!(app.settings.service_enabled(&id), saved);
            super::undo_last_instant(&mut app);
            assert_eq!(app.settings.service_enabled(&id), saved);
            let ui = app.settings_ui.as_ref().unwrap();
            assert_eq!(ui.draft.services.enabled, draft.services.enabled);
            assert_eq!(ui.draft.services.custom, draft.services.custom);
        }
        app.save_settings();
        assert_eq!(app.settings.services.enabled, draft.services.enabled);
    }

    #[test]
    fn engine_reorder_tracks_unsaved_services_and_preserves_unrelated_drafts_on_undo() {
        use super::{reorder_service, service_reorder_stays_on_draft, undo_last_instant};
        let mut app = crate::app::GlosynApp::for_test();
        app.open_settings();
        let initial = app.settings.services.order.clone();
        reorder_service(&mut app, "dictionary", 0);
        assert_eq!(
            app.settings.services.active().next(),
            Some(Service::Dictionary)
        );
        assert_eq!(
            app.settings.services.order,
            config::load().unwrap().services.order
        );
        app.settings_ui.as_mut().unwrap().draft.glossary = "one = 一".into();
        undo_last_instant(&mut app);
        assert_eq!(app.settings.services.order, initial);
        let ui = app.settings_ui.as_mut().unwrap();
        assert_eq!(ui.draft.glossary, "one = 一");
        let service =
            ui.draft
                .services
                .add_custom_preset("Example", "http://localhost:1/v1", "example");
        assert!(service_reorder_stays_on_draft(&app, Some(&service.name())));
        reorder_service(&mut app, &service.name(), 0);
        assert_eq!(app.settings.services.order, initial);
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(ui.draft.services.active().next(), Some(service));
        assert!(ui.has_unsaved_changes());
        app.save_settings();
        assert_eq!(app.settings.services.active().next(), Some(service));
        assert_eq!(
            config::load().unwrap().services.order,
            app.settings.services.order
        );
        assert!(!service_reorder_stays_on_draft(&app, None));
    }

    #[test]
    fn engine_model_edit_invalidates_the_previous_test_without_saving() {
        let mut app = crate::app::GlosynApp::for_test();
        app.open_settings();
        super::add_preset(&mut app, "Example", "", "", false);
        let ui = app.settings_ui.as_mut().unwrap();
        let service = ui.expanded.unwrap();
        assert_eq!(
            super::missing_service_field(ui, service),
            Some(format!("{}-接口地址", service.name()))
        );
        ui.draft.services.custom[0].api.base_url = "http://localhost:1/v1".into();
        assert_eq!(
            super::missing_service_field(ui, service),
            Some(format!("{}-模型", service.name()))
        );
        ui.tests.insert(
            service,
            super::TestState {
                request_id: 1,
                running: false,
                ok: true,
                message: "连接成功".into(),
            },
        );
        super::set_service_model(ui, service, "other");
        assert!(ui.tests.is_empty() && ui.has_unsaved_changes());
        assert!(app.settings.services.custom.is_empty());
    }

    #[test]
    fn scale_presets_match_their_labels_and_show_existing_custom_values() {
        for &(label, scale) in super::UI_SCALE_PRESETS {
            assert_eq!(label, format!("{:.0}%", scale * 100.));
            assert_eq!(super::ui_scale_label(scale), "界面字号缩放");
        }
        assert_eq!(super::ui_scale_label(1.22), "界面字号缩放（当前 122%）");
        assert_eq!(super::ui_scale_label(0.92), "界面字号缩放（当前 92%）");
    }

    #[test]
    #[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
    fn isolated_settings_update_status_distinguishes_skips_failures_and_success() {
        use crate::desktop::{draw_hidden_panel, run_hidden_panel};
        use crate::updater::UpdateState;
        run_hidden_panel(
            |app| app.open_settings_about(),
            |model, _, handle, cx| {
                for width in [420., 860.] {
                    for (state, status, button) in [
                        (
                            UpdateState::Skipped {
                                tag: "v99.0.0".into(),
                            },
                            "已跳过 v99.0.0",
                            "检查更新",
                        ),
                        (
                            UpdateState::Failed {
                                message: "暂时无法连接更新服务".into(),
                                info: None,
                                staged: None,
                            },
                            "暂时无法连接更新服务",
                            "重试检查",
                        ),
                        (
                            UpdateState::UpToDate {
                                checked_at: std::time::SystemTime::now(),
                            },
                            "已是最新版本",
                            "检查更新",
                        ),
                    ] {
                        model.update(cx, |app, cx| {
                            app.update_state = state;
                            cx.notify();
                        });
                        let tree = draw_hidden_panel(handle, width, 620., cx);
                        assert!(tree.contains(status), "missing {status} at {width}");
                        assert!(tree.contains(button), "missing {button} at {width}");
                        assert_eq!(tree.contains("已是最新版本"), status == "已是最新版本");
                    }
                }
            },
        );
    }

    #[test]
    #[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
    fn isolated_settings_sidebar_exposes_every_page_and_accepts_keyboard_navigation() {
        use crate::desktop::{draw_hidden_panel, press_hidden_key, run_hidden_panel};
        run_hidden_panel(
            |app| app.open_settings(),
            |model, panel, handle, cx| {
                for width in [420., 860.] {
                    let tree = draw_hidden_panel(handle, width, 530., cx);
                    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
                    let nodes = tree["nodes"].as_object().unwrap();
                    for page in Scenario::SIDEBAR {
                        assert!(
                            nodes.values().any(|node| {
                                node["aria"]["role"] == "Tab"
                                    && node["aria"]["label"] == page.label()
                            }),
                            "missing sidebar page: {page:?}"
                        );
                    }
                    handle
                        .update(cx, |_, window, app| {
                            for _ in 0..32 {
                                press_hidden_key("tab", window, app);
                                let tree: serde_json::Value =
                                    serde_json::from_str(&window.debug_a11y_tree_json().unwrap())
                                        .unwrap();
                                let focus = tree["gpui_focus"].as_str().unwrap_or_default();
                                if tree["nodes"][focus]["aria"]["label"] == "翻译引擎" {
                                    press_hidden_key("enter", window, app);
                                    assert!(
                                        model.read(app).settings_ui.as_ref().unwrap().tab
                                            == SettingsTab::Services
                                    );
                                    press_hidden_key("down", window, app);
                                    return;
                                }
                            }
                            panic!("Tab never reached engine settings");
                        })
                        .unwrap();
                    let tree = draw_hidden_panel(handle, width, 530., cx);
                    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
                    let focus = tree["gpui_focus"].as_str().unwrap();
                    assert_eq!(tree["nodes"][focus]["aria"]["label"], "截图与 OCR");
                    assert_eq!(tree["nodes"][focus]["aria"]["selected"], true);
                    assert_eq!(panel.read(cx).settings_scenario, Scenario::CaptureOcr);
                    assert!(
                        model.read(cx).settings_ui.as_ref().unwrap().tab == SettingsTab::General
                    );
                }
            },
        );
    }

    #[test]
    fn settings_sidebar_groups_six_scenarios_and_bottom_entries() {
        let labels: Vec<_> = Scenario::SCENARIOS.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec![
                "外观与浮窗",
                "划词与替换",
                "翻译引擎",
                "截图与 OCR",
                "开发者与进阶",
                "学习与数据",
            ]
        );
        assert_eq!(Scenario::SIDEBAR.len(), 8);
        assert_eq!(Scenario::SIDEBAR[6], Scenario::Hotkeys);
        assert_eq!(Scenario::SIDEBAR[7], Scenario::About);
        assert_eq!(Scenario::Hotkeys.label(), "快捷键");
        assert_eq!(Scenario::About.label(), "关于与诊断");
    }

    #[test]
    fn scenario_tab_mapping_keeps_general_subscenario() {
        assert_eq!(
            Scenario::from_tab(SettingsTab::General, Scenario::Developer),
            Scenario::Developer
        );
        assert_eq!(
            Scenario::from_tab(SettingsTab::General, Scenario::Engines),
            Scenario::Appearance
        );
        assert_eq!(
            Scenario::from_tab(SettingsTab::Services, Scenario::Developer),
            Scenario::Engines
        );
        assert_eq!(
            Scenario::from_tab(SettingsTab::Hotkeys, Scenario::Appearance),
            Scenario::Hotkeys
        );
        assert_eq!(
            Scenario::from_tab(SettingsTab::About, Scenario::Appearance),
            Scenario::About
        );
        assert_eq!(Scenario::Engines.tab(), SettingsTab::Services);
        assert!(Scenario::Data.is_general_scenario());
        assert!(!Scenario::Engines.is_general_scenario());
    }

    #[test]
    fn cross_page_search_uses_its_own_scroll_slot_not_the_services_handle() {
        // Regression: searching from a General sub-scenario renders Engines results too;
        // the search view must use its own scroll slot instead of another scenario's handle.
        let search = view_scroll_slot(Scenario::Appearance, true);
        assert_eq!(search, ScrollSlot::Search);
        for scenario in Scenario::SIDEBAR {
            let scenario_slot = view_scroll_slot(scenario, false);
            assert_eq!(scenario_slot, ScrollSlot::Scenario(scenario));
            assert_ne!(scenario_slot, search);
            assert_ne!(view_scroll_slot(scenario, true), scenario_slot);
        }
        let mut scrolls: HashMap<ScrollSlot, ScrollHandle> = HashMap::new();
        let search_handle = scrolls.entry(search).or_default().clone();
        search_handle.set_offset(point(px(0.), px(-96.)));
        assert_eq!(scrolls.entry(search).or_default().offset().y, px(-96.));
        for scenario in Scenario::SIDEBAR {
            let handle = scrolls.entry(ScrollSlot::Scenario(scenario)).or_default();
            assert_eq!(
                handle.offset().y,
                px(0.),
                "{scenario:?} must not share the search scroll offset"
            );
        }
    }

    #[test]
    fn setting_catalog_is_unique_and_covers_all_scenarios() {
        let mut ids = HashSet::new();
        for entry in SETTING_CATALOG {
            assert!(
                ids.insert(entry.id),
                "duplicate setting catalog id: {}",
                entry.id
            );
            assert!(!entry.label.is_empty());
            assert!(!entry.haystack.is_empty());
            assert!(search_hit("", entry.id));
        }
        for scenario in Scenario::SIDEBAR {
            assert!(
                SETTING_CATALOG
                    .iter()
                    .any(|entry| entry.scenario == scenario),
                "scenario {} has no searchable entries",
                scenario.label()
            );
        }
        assert!(catalog_entry("data.storage_data").is_some());
        for id in [
            "appearance.collapse_thinking",
            "engines.hedged",
            "data.disk_cache",
        ] {
            assert!(
                catalog_entry(id).is_some(),
                "working setting {id} must be searchable in the catalog"
            );
        }
    }

    #[test]
    fn wave_b1_switches_are_searchable_and_toggleable() {
        for (query, id) in [
            ("缓存", "data.disk_cache"),
            ("磁盘", "data.disk_cache"),
            ("落盘", "data.disk_cache"),
            ("译文落盘", "data.disk_cache"),
            ("持久化", "data.disk_cache"),
            ("cache", "data.disk_cache"),
            ("disk", "data.disk_cache"),
            ("清空", "data.disk_cache"),
            ("对冲", "engines.hedged"),
            ("竞速", "engines.hedged"),
            ("hedge", "engines.hedged"),
            ("hedged", "engines.hedged"),
            ("思考", "appearance.collapse_thinking"),
            ("折叠", "appearance.collapse_thinking"),
            ("thinking", "appearance.collapse_thinking"),
            ("collapse", "appearance.collapse_thinking"),
        ] {
            assert!(search_hit(query, id), "{query:?} should match {id}");
            let entry = catalog_entry(id).unwrap();
            assert!(
                catalog_scenarios(query).contains(&entry.scenario),
                "{query:?} should surface {:?}",
                entry.scenario
            );
        }
        for id in [
            "appearance.collapse_thinking",
            "engines.hedged",
            "data.disk_cache",
        ] {
            assert!(!search_hit("不存在关键词", id));
        }

        let mut settings = config::Settings::default();
        assert!(settings.disk_cache_active());
        settings.disk_cache_enabled = false;
        settings.hedged_minimal_enabled = false;
        settings.collapse_llm_thinking = false;
        assert!(!settings.disk_cache_active());
        settings.disk_cache_enabled = true;
        assert!(settings.disk_cache_active());
        settings.history_enabled = false;
        assert!(!settings.disk_cache_active());
        settings.history_enabled = true;
        assert!(settings.disk_cache_active());
    }

    #[test]
    fn cross_page_search_matches_scenarios_across_languages_and_synonyms() {
        assert_eq!(search_catalog("").len(), SETTING_CATALOG.len());
        assert!(catalog_scenarios("OCR").contains(&Scenario::CaptureOcr));
        assert!(catalog_scenarios("截图").contains(&Scenario::CaptureOcr));
        assert_eq!(catalog_scenarios("Mica"), vec![Scenario::Appearance]);
        assert_eq!(catalog_scenarios("亚克力"), vec![Scenario::Appearance]);
        let llm = catalog_scenarios("LLM");
        assert!(llm.contains(&Scenario::Developer));
        assert!(llm.contains(&Scenario::Engines));
        assert!(catalog_scenarios("Anki").contains(&Scenario::Data));
        for query in ["Anki", "AnkiConnect", "制卡"] {
            assert_eq!(
                search_catalog(query)
                    .iter()
                    .map(|item| item.id)
                    .collect::<Vec<_>>(),
                ["data.anki"]
            );
            assert!(!service_matches_query(
                query,
                Service::Dictionary,
                "离线词典",
                "本地离线"
            ));
        }
        assert!(catalog_scenarios("生词本").contains(&Scenario::Data));
        assert_eq!(catalog_scenarios("camel"), vec![Scenario::Developer]);
        assert!(catalog_scenarios("原地替换").contains(&Scenario::SelectionReplace));
        for query in ["微图标", "工具栏", "I-Beam", "排除应用", "跟随划词"] {
            assert_eq!(
                catalog_scenarios(query),
                [Scenario::SelectionReplace],
                "{query}"
            );
        }
        assert_eq!(
            Scenario::from_tab(SettingsTab::Selection, Scenario::Appearance),
            Scenario::SelectionReplace
        );
        assert!(catalog_scenarios("markdown").contains(&Scenario::SelectionReplace));
        let capture = catalog_scenarios("截图");
        assert!(capture.contains(&Scenario::CaptureOcr));
        assert!(search_hit("原位 叠字", "capture.overlay"));
        assert!(search_hit("overlay", "capture.overlay"));
        assert!(catalog_scenarios("术语表").contains(&Scenario::Developer));
        assert!(catalog_scenarios("代理").contains(&Scenario::Engines));
        assert!(catalog_scenarios("诊断").contains(&Scenario::About));
        assert!(catalog_scenarios("快捷键").contains(&Scenario::Hotkeys));
        assert!(catalog_scenarios("不存在关键词").is_empty());
        assert_eq!(catalog_scenarios("深色 mica"), vec![Scenario::Appearance]);
        assert!(search_hit("深色 mica", "appearance.backdrop"));
        assert!(catalog_scenarios("母语").contains(&Scenario::Appearance));
        assert!(scenario_entry_matches("Anki", Scenario::Data));
        assert!(!scenario_entry_matches("Anki", Scenario::Appearance));
        assert!(matches_setting_query("代理", "网络 系统代理"));
    }

    #[test]
    fn engines_health_latency_and_library_are_searchable() {
        for (query, id) in [
            ("健康", "engines.enabled"),
            ("延迟", "engines.enabled"),
            ("一键接入", "engines.available"),
            ("引擎库", "engines.available"),
        ] {
            assert!(search_hit(query, id), "{query:?} should match {id}");
        }
        assert!(!search_hit("不存在关键词", "engines.available"));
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
