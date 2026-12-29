use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::atomic_file;
use crate::naming;

pub const DEFAULT_ORDER: &[&str] = &[
    "index-translate",
    "google",
    "siliconflow",
    "zhipu",
    "baidu",
    "volcengine",
    "deepl",
    "openai",
    "tencent",
    "youdao",
    "youdaoweb",
    "azure",
    "dictionary",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ServiceSettings {
    pub enabled: Vec<String>,
    pub order: Vec<String>,
    pub index_translate: ModelSettings,
    pub openai: OpenAISettings,
    pub siliconflow: ModelSettings,
    pub zhipu: ModelSettings,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom: Vec<CustomService>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomService {
    pub id: Uuid,
    pub name: String,
    #[serde(flatten)]
    pub api: OpenAISettings,
}

pub const MAX_CUSTOM_STYLES: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomLlmStyle {
    pub id: Uuid,
    pub name: String,
    pub short_label: String,
    pub prompt: String,
}

impl CustomLlmStyle {
    pub fn code(&self) -> String {
        format!("custom:{}", self.id)
    }
}

impl Default for CustomLlmStyle {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            name: String::new(),
            short_label: String::new(),
            prompt: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplacementPolicy {
    #[default]
    Auto,
    AlwaysPreview,
    CopyOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgeAction {
    Translate,
    Polish,
    Replace,
    Speak,
    Lookup,
    Copy,
    #[serde(skip)]
    Customize,
}

impl BadgeAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Translate => "翻译",
            Self::Polish => "润色",
            Self::Replace => "替换",
            Self::Speak => "朗读",
            Self::Lookup => "仅查词",
            Self::Copy => "复制纯文本",
            Self::Customize => "自定义",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Lookup => "查词",
            Self::Copy => "复制",
            _ => self.label(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolbarItem {
    pub action: BadgeAction,
    pub visible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SelectionToolbar {
    pub micro_icon: bool,
    pub items: Vec<ToolbarItem>,
}

impl Default for SelectionToolbar {
    fn default() -> Self {
        use BadgeAction::*;
        let items = [Translate, Polish, Replace, Speak, Lookup, Copy]
            .into_iter()
            .map(|action| ToolbarItem {
                action,
                visible: matches!(action, Translate | Polish | Replace),
            })
            .collect();
        Self {
            micro_icon: false,
            items,
        }
    }
}

impl SelectionToolbar {
    fn normalize(&mut self) {
        let mut items = Vec::new();
        for item in self.items.iter().chain(&Self::default().items) {
            if item.action != BadgeAction::Customize
                && !items
                    .iter()
                    .any(|seen: &ToolbarItem| seen.action == item.action)
            {
                items.push(*item);
            }
        }
        self.items = items;
    }

    pub fn actions(
        &self,
        writable: bool,
        polish: bool,
        capacity: usize,
    ) -> (Vec<BadgeAction>, Vec<BadgeAction>) {
        let mut quick = Vec::new();
        let mut menu = Vec::new();
        for item in &self.items {
            if (item.action == BadgeAction::Replace && !writable)
                || (item.action == BadgeAction::Polish && !polish)
            {
                continue;
            }
            if !self.micro_icon && item.visible && quick.len() < capacity {
                quick.push(item.action);
            } else {
                menu.push(item.action);
            }
        }
        menu.push(BadgeAction::Customize);
        (quick, menu)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSceneRule {
    pub id: Uuid,
    pub app_pattern: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub llm_profile: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_language: String,
    #[serde(default)]
    pub strip_code_comments: Option<bool>,
    #[serde(default)]
    pub flatten_newlines: Option<bool>,
    #[serde(default)]
    pub replacement_policy: ReplacementPolicy,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for AppSceneRule {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            app_pattern: String::new(),
            label: String::new(),
            llm_profile: String::new(),
            target_language: String::new(),
            strip_code_comments: None,
            flatten_newlines: None,
            replacement_policy: ReplacementPolicy::Auto,
            enabled: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenAISettings {
    #[serde(rename = "baseURL")]
    pub base_url: String,
    pub model: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelSettings {
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IdentifierSettings {
    pub auto_split: bool,
    pub strip_code_comments: bool,
    pub flatten_newlines: bool,
    pub strip_markdown: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppHotkeySettings {
    pub submit_with_ctrl_enter: bool,
    #[serde(rename = "quickCopyNumbers", skip_serializing)]
    legacy_quick_copy: Option<bool>,
    pub pin: String,
    pub history: String,
    pub copy_primary: String,
    pub copy_numbered: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HotkeySettings {
    pub panel: String,
    pub ocr: String,
    pub selection: String,
    #[serde(default)]
    pub replace: String,
    pub minimal_translation: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
    pub double_ctrl: bool,
    pub selection_badge: bool,
    pub selection_badge_ibeam: bool,
    pub excluded_apps: String,
    pub app: AppHotkeySettings,
}

pub const UPDATE_MIRROR_AUTO: &str = "auto";
pub const INDEX_TRANSLATE_MODEL: &str = "Index-Translate-9B";
pub const INDEX_TRANSLATE_MODELS: &[(&str, &str)] = &[
    ("Index-Translate-2B", "2B · 极速"),
    ("Index-Translate-9B", "9B · 均衡"),
    ("Index-Translate-35B-A3B", "35B-A3B · 高质"),
];
pub const OPENAI_MODEL: &str = "gpt-4o-mini";
pub const SILICONFLOW_MODEL: &str = "tencent/Hunyuan-MT-7B";
pub const ZHIPU_MODEL: &str = "glm-4.7-flash";
pub const UPDATE_MIRROR_DIRECT: &str = "direct";
pub const UPDATE_MIRROR_PRESETS: &[(&str, &str)] = &[
    (UPDATE_MIRROR_AUTO, "自动优选（国内自动加速）"),
    ("https://cdn.gh-proxy.org/", "gh-proxy CDN"),
    ("https://hk.gh-proxy.org/", "gh-proxy 香港"),
    ("https://gh-proxy.com/", "gh-proxy 主站"),
    ("https://ghfast.top/", "ghfast"),
    (UPDATE_MIRROR_DIRECT, "GitHub 直连（不使用镜像）"),
];

fn default_update_mirror() -> String {
    UPDATE_MIRROR_AUTO.to_owned()
}

fn default_true() -> bool {
    true
}

/// Preset OCR language tags. Empty code means the Windows user-profile language.
/// Track A can replace the list body with `ocr::available_languages()`.
pub const OCR_LANGUAGE_PRESETS: &[(&str, &str)] = &[
    ("", "自动"),
    ("zh-Hans", "简体中文"),
    ("zh-Hant", "繁体中文"),
    ("en-US", "English"),
    ("ja", "日本語"),
    ("ko", "한국어"),
];

pub fn ocr_language_label(code: &str) -> String {
    let code = code.trim();
    OCR_LANGUAGE_PRESETS
        .iter()
        .find(|(preset, _)| *preset == code)
        .map(|(_, label)| (*label).to_owned())
        .unwrap_or_else(|| {
            if code.is_empty() {
                "自动".to_owned()
            } else {
                code.to_owned()
            }
        })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateSettings {
    pub auto_check: bool,
    pub auto_update: bool,
    pub include_prerelease: bool,
    #[serde(default = "default_update_mirror")]
    pub mirror: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub skipped_version: String,
    /// Last release notes the user dismissed. Empty on configs written before v0.4.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_seen_version: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdatePolicy {
    Manual,
    Notify,
    InstallOnExit,
}

impl UpdateSettings {
    pub fn policy(&self) -> UpdatePolicy {
        if !self.auto_check {
            UpdatePolicy::Manual
        } else if self.auto_update {
            UpdatePolicy::InstallOnExit
        } else {
            UpdatePolicy::Notify
        }
    }

    pub fn set_policy(&mut self, policy: UpdatePolicy) {
        self.auto_check = policy != UpdatePolicy::Manual;
        self.auto_update = policy == UpdatePolicy::InstallOnExit;
    }

    pub fn auto_installs(&self, tag: &str) -> bool {
        self.policy() == UpdatePolicy::InstallOnExit && self.skipped_version != tag
    }
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_check: false,
            auto_update: false,
            include_prerelease: false,
            mirror: default_update_mirror(),
            skipped_version: String::new(),
            last_seen_version: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BubbleSettings {
    pub auto_hide: bool,
}

pub const DEFAULT_DICT_SENSE_LIMIT: usize = 3;
pub const DEFAULT_ANKI_ENDPOINT: &str = "http://127.0.0.1:8765";
pub const DEFAULT_ANKI_DECK: &str = "Glosyn";
pub const DEFAULT_ANKI_MODEL: &str = "Basic";
pub const DEFAULT_ANKI_TAGS: &str = "glosyn";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnkiSettings {
    pub enabled: bool,
    pub endpoint: String,
    pub deck: String,
    pub model: String,
    pub tags: String,
}

impl Default for AnkiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: DEFAULT_ANKI_ENDPOINT.into(),
            deck: DEFAULT_ANKI_DECK.into(),
            model: DEFAULT_ANKI_MODEL.into(),
            tags: DEFAULT_ANKI_TAGS.into(),
        }
    }
}

impl AnkiSettings {
    pub fn effective_endpoint(&self) -> &str {
        let trimmed = self.endpoint.trim();
        if trimmed.is_empty() {
            DEFAULT_ANKI_ENDPOINT
        } else {
            trimmed
        }
    }

    pub fn effective_deck(&self) -> &str {
        let trimmed = self.deck.trim();
        if trimmed.is_empty() {
            DEFAULT_ANKI_DECK
        } else {
            trimmed
        }
    }

    pub fn effective_model(&self) -> &str {
        let trimmed = self.model.trim();
        if trimmed.is_empty() {
            DEFAULT_ANKI_MODEL
        } else {
            trimmed
        }
    }
}
pub const DEFAULT_BUBBLE_WIDTH: f32 = 480.0;
pub const MIN_BUBBLE_WIDTH: f32 = 400.0;
pub const MAX_BUBBLE_WIDTH: f32 = 820.0;

pub fn clamp_ui_scale(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.85, 1.35)
    } else {
        1.0
    }
}

pub fn default_bubble_width() -> f32 {
    DEFAULT_BUBBLE_WIDTH
}

pub fn clamp_bubble_width(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_BUBBLE_WIDTH, MAX_BUBBLE_WIDTH)
    } else {
        DEFAULT_BUBBLE_WIDTH
    }
}

fn default_dict_sense_limit() -> usize {
    DEFAULT_DICT_SENSE_LIMIT
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackdropStyle {
    #[default]
    Solid,
    Mica,
    Acrylic,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "LoginFlags", into = "LoginFlags")]
pub enum LoginMode {
    #[default]
    Off,
    Tray,
    Panel,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LoginFlags {
    open_at_login: bool,
    open_panel_at_login: bool,
}

impl From<LoginFlags> for LoginMode {
    fn from(flags: LoginFlags) -> Self {
        if !flags.open_at_login {
            Self::Off
        } else if flags.open_panel_at_login {
            Self::Panel
        } else {
            Self::Tray
        }
    }
}

impl From<LoginMode> for LoginFlags {
    fn from(mode: LoginMode) -> Self {
        Self {
            open_at_login: mode != LoginMode::Off,
            open_panel_at_login: mode == LoginMode::Panel,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub services: ServiceSettings,
    pub target_language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_pair: Option<crate::languages::LanguagePair>,
    pub identifier: IdentifierSettings,
    pub copy_formats: Vec<String>,
    pub hotkeys: HotkeySettings,
    pub selection_toolbar: SelectionToolbar,
    pub update: UpdateSettings,
    pub bubble: BubbleSettings,
    pub minimal_translation: bool,
    /// Screenshot OCR mode. `None` inherits `minimal_translation` so existing
    /// configs keep their current behavior.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr_minimal: Option<bool>,
    #[serde(default)]
    pub snip_overlay_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dark_mode: Option<bool>,
    #[serde(flatten)]
    pub login_mode: LoginMode,
    pub history_enabled: bool,
    /// Zero means manual submission only.
    pub auto_translate_ms: u64,
    pub direct_replacement: bool,
    pub online_pronunciation: bool,
    pub llm_profile: String,
    pub glossary: String,
    pub fullscreen_dnd: bool,
    pub diagnostics_logging: bool,
    pub ui_scale: f32,
    /// Logical width of the full translation bubble (`400..=820`).
    #[serde(default = "default_bubble_width")]
    pub bubble_width: f32,
    /// Default number of senses displayed per POS before collapsing (`0` = all).
    #[serde(default = "default_dict_sense_limit")]
    pub dict_sense_limit: usize,
    /// Windows OCR language tag. Empty means automatic (user profile).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ocr_language: String,
    /// While the bubble or minimal window is pinned, new selections translate in place.
    #[serde(default)]
    pub pin_follow_selection: bool,
    /// Reserved for per-foreground-app translation presets. On by default.
    #[serde(default = "default_true")]
    pub app_scene_presets: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_styles: Vec<CustomLlmStyle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_scene_rules: Vec<AppSceneRule>,
    /// Native window surface material (`solid`, `mica`, or `acrylic`).
    #[serde(default)]
    pub backdrop_style: BackdropStyle,
    /// Merge offline ECDICT and online Youdao dictionary cards into one progressive card.
    #[serde(default = "default_true")]
    pub merge_dictionary_cards: bool,
    /// Dismiss the empty-state quick onboarding cards once the user has tried or closed them.
    #[serde(default)]
    pub onboarding_dismissed: bool,
    #[serde(default)]
    pub ocr_hint_dismissed: bool,
    #[serde(default)]
    pub naming_hint_dismissed: bool,
    /// Optional context-aware vocabulary features (context sentences, FSRS flashcards, frequent lookup prompts).
    #[serde(default)]
    pub context_vocab_enabled: bool,
    /// Optional local AnkiConnect sync settings.
    #[serde(default)]
    pub anki: AnkiSettings,
    /// Persist translated results to the local cache file; effective only while
    /// `history_enabled` is on.
    #[serde(default = "default_true")]
    pub disk_cache_enabled: bool,
    /// In minimal mode, run a hedged backup request when no token arrives in 900 ms.
    #[serde(default)]
    pub hedged_minimal_enabled: bool,
    /// Collapse `<think>` reasoning blocks in LLM translation output.
    #[serde(default = "default_true")]
    pub collapse_llm_thinking: bool,
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self {
            enabled: vec!["index-translate".into(), "dictionary".into()],
            order: DEFAULT_ORDER.iter().map(|s| s.to_string()).collect(),
            index_translate: ModelSettings {
                model: INDEX_TRANSLATE_MODEL.into(),
            },
            openai: OpenAISettings::builtin(),
            siliconflow: ModelSettings {
                model: SILICONFLOW_MODEL.into(),
            },
            zhipu: ModelSettings {
                model: ZHIPU_MODEL.into(),
            },
            custom: Vec::new(),
        }
    }
}

impl ServiceSettings {
    #[cfg(test)]
    pub fn add_custom(&mut self) -> crate::translate::Service {
        self.add_custom_preset("自定义服务", "", "")
    }

    /// Add an OpenAI-compatible custom service with the given preset fields.
    pub fn add_custom_preset(
        &mut self,
        name: &str,
        base_url: &str,
        model: &str,
    ) -> crate::translate::Service {
        let id = Uuid::new_v4();
        let service = crate::translate::Service::Custom(id);
        self.custom.push(CustomService {
            id,
            name: name.into(),
            api: OpenAISettings {
                base_url: base_url.into(),
                model: model.into(),
            },
        });
        self.order.push(service.name());
        self.enabled.push(service.name());
        service
    }

    pub fn remove_custom(&mut self, id: Uuid) {
        let name = crate::translate::Service::Custom(id).name();
        self.custom.retain(|s| s.id != id);
        self.order.retain(|s| s != &name);
        self.enabled.retain(|s| s != &name);
    }

    pub fn resolve(&self, name: &str) -> Option<crate::translate::Service> {
        let service = crate::translate::Service::from_name(name)?;
        if let crate::translate::Service::Custom(id) = service
            && !self.custom.iter().any(|s| s.id == id)
        {
            return None;
        }
        Some(service)
    }

    pub fn active(&self) -> impl Iterator<Item = crate::translate::Service> + '_ {
        self.order
            .iter()
            .filter(|id| self.enabled.contains(id))
            .filter_map(|id| self.resolve(id))
    }

    pub fn move_service(&mut self, name: &str, group_insertion: usize) {
        let enabled = self.enabled.iter().any(|id| id == name);
        let slots: Vec<_> = self
            .order
            .iter()
            .enumerate()
            .filter(|(_, id)| self.enabled.contains(id) == enabled)
            .map(|(index, _)| index)
            .collect();
        let Some(from) = slots.iter().position(|&index| self.order[index] == name) else {
            return;
        };
        let insertion = group_insertion.min(slots.len());
        if from < insertion {
            for adjacent in slots[from..insertion].windows(2) {
                self.order.swap(adjacent[0], adjacent[1]);
            }
        } else {
            for adjacent in slots[insertion..=from].windows(2).rev() {
                self.order.swap(adjacent[0], adjacent[1]);
            }
        }
    }

    pub fn validate_models(&self) -> Result<(), (crate::translate::Service, String)> {
        use crate::translate::Service;
        self.openai
            .endpoint()
            .map_err(|err| (Service::OpenAI, err))?;
        for custom in &self.custom {
            let service = Service::Custom(custom.id);
            if custom.name.trim().is_empty() {
                return Err((service, "请填写服务名称。".into()));
            }
            if custom.api.model.trim().is_empty() {
                return Err((service, "请填写模型名称。".into()));
            }
            custom.api.endpoint().map_err(|err| (service, err))?;
        }
        Ok(())
    }
}

impl OpenAISettings {
    fn builtin() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            model: OPENAI_MODEL.into(),
        }
    }
    pub fn endpoint(&self) -> Result<reqwest::Url, String> {
        self.resource_url("chat/completions")
    }

    pub fn models_endpoint(&self) -> Result<reqwest::Url, String> {
        self.resource_url("models")
    }

    fn resource_url(&self, resource: &str) -> Result<reqwest::Url, String> {
        let mut url = reqwest::Url::parse(self.base_url.trim())
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .ok_or("请填写有效的 HTTP 或 HTTPS 接口地址。")?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err("接口地址不能包含登录信息或 URL 片段。".into());
        }
        if url.query_pairs().any(|(name, _)| {
            let name = name.to_ascii_lowercase().replace(['-', '_', '.'], "");
            matches!(name.as_str(), "key" | "auth" | "sig" | "pwd")
                || [
                    "apikey",
                    "accesskey",
                    "subscriptionkey",
                    "token",
                    "password",
                    "secret",
                    "credential",
                    "signature",
                    "authorization",
                ]
                .iter()
                .any(|s| name.contains(s))
        }) {
            return Err("请从接口地址中移除凭据，并在 API Key 栏填写密钥。".into());
        }
        let path = url.path().trim_end_matches('/');
        let base = path.strip_suffix("/chat/completions").unwrap_or(path);
        url.set_path(&format!("{base}/{resource}"));
        Ok(url)
    }
}

impl Default for IdentifierSettings {
    fn default() -> Self {
        Self {
            auto_split: true,
            strip_code_comments: false,
            flatten_newlines: false,
            strip_markdown: false,
        }
    }
}

pub const HK_PANEL: &str = "panel";
pub const HK_SELECTION: &str = "selection";
pub const HK_REPLACE: &str = "replace";
pub const HK_OCR: &str = "ocr";
pub const HK_MINIMAL: &str = "minimal";
pub const HK_APP_PIN: &str = "app.pin";
pub const HK_APP_HISTORY: &str = "app.history";
pub const HK_APP_COPY_PRIMARY: &str = "app.copyPrimary";
pub const HK_APP_COPY_NUMBERED: &str = "app.copyNumbered";

pub const PANEL_SHORTCUTS: &[(&str, &str)] = &[
    (HK_APP_COPY_PRIMARY, "复制首选译文"),
    (HK_APP_COPY_NUMBERED, "按序号复制译文"),
    (HK_APP_PIN, "固定浮窗"),
    (HK_APP_HISTORY, "打开历史与生词本"),
];

pub const KNOWN_HOTKEY_IDS: &[&str] = &[
    HK_PANEL,
    HK_SELECTION,
    HK_REPLACE,
    HK_OCR,
    HK_MINIMAL,
    HK_APP_PIN,
    HK_APP_HISTORY,
    HK_APP_COPY_PRIMARY,
    HK_APP_COPY_NUMBERED,
];

impl Default for AppHotkeySettings {
    fn default() -> Self {
        Self {
            submit_with_ctrl_enter: false,
            legacy_quick_copy: None,
            pin: "Ctrl+P".into(),
            history: "Ctrl+H".into(),
            copy_primary: "Ctrl+Shift+C".into(),
            copy_numbered: "Ctrl+1".into(),
        }
    }
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            panel: "Ctrl+Alt+A".into(),
            ocr: "Ctrl+Alt+S".into(),
            selection: "Ctrl+Alt+D".into(),
            replace: "Ctrl+Alt+R".into(),
            minimal_translation: "Ctrl+Alt+F".into(),
            disabled: Vec::new(),
            double_ctrl: true,
            selection_badge: false,
            selection_badge_ibeam: true,
            excluded_apps: String::new(),
            app: AppHotkeySettings::default(),
        }
    }
}

impl HotkeySettings {
    pub fn is_enabled(&self, id: &str) -> bool {
        !self.disabled.iter().any(|d| d == id)
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        if enabled {
            self.disabled.retain(|d| d != id);
        } else if !self.disabled.iter().any(|d| d == id) {
            self.disabled.push(id.to_owned());
        }
    }

    pub fn raw_combo(&self, id: &str) -> &str {
        match id {
            HK_PANEL => &self.panel,
            HK_SELECTION => &self.selection,
            HK_REPLACE => &self.replace,
            HK_OCR => &self.ocr,
            HK_MINIMAL => &self.minimal_translation,
            HK_APP_PIN => &self.app.pin,
            HK_APP_HISTORY => &self.app.history,
            HK_APP_COPY_PRIMARY => &self.app.copy_primary,
            HK_APP_COPY_NUMBERED => &self.app.copy_numbered,
            _ => "",
        }
    }

    pub fn raw_combo_mut(&mut self, id: &str) -> Option<&mut String> {
        Some(match id {
            HK_PANEL => &mut self.panel,
            HK_SELECTION => &mut self.selection,
            HK_REPLACE => &mut self.replace,
            HK_OCR => &mut self.ocr,
            HK_MINIMAL => &mut self.minimal_translation,
            HK_APP_PIN => &mut self.app.pin,
            HK_APP_HISTORY => &mut self.app.history,
            HK_APP_COPY_PRIMARY => &mut self.app.copy_primary,
            HK_APP_COPY_NUMBERED => &mut self.app.copy_numbered,
            _ => return None,
        })
    }

    /// Returns the active combo if enabled and non-empty.
    pub fn active_combo(&self, id: &str) -> Option<&str> {
        if !self.is_enabled(id) {
            return None;
        }
        let s = self.raw_combo(id).trim();
        (!s.is_empty()).then_some(s)
    }

    pub fn numbered_copy(&self, number: usize) -> Option<String> {
        let prefix = self
            .active_combo(HK_APP_COPY_NUMBERED)?
            .strip_suffix("+1")?;
        (1..=9)
            .contains(&number)
            .then(|| format!("{prefix}+{number}"))
    }
}

impl Default for BubbleSettings {
    fn default() -> Self {
        Self { auto_hide: true }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            services: ServiceSettings::default(),
            target_language: "zh-HANS".into(),
            language_pair: None,
            identifier: IdentifierSettings::default(),
            copy_formats: naming::styles().iter().map(|s| s.to_string()).collect(),
            hotkeys: HotkeySettings::default(),
            selection_toolbar: SelectionToolbar::default(),
            update: UpdateSettings::default(),
            bubble: BubbleSettings::default(),
            minimal_translation: false,
            ocr_minimal: None,
            snip_overlay_default: false,
            dark_mode: None,
            login_mode: LoginMode::Off,
            history_enabled: true,
            auto_translate_ms: 650,
            direct_replacement: false,
            online_pronunciation: false,
            llm_profile: "standard".into(),
            glossary: String::new(),
            fullscreen_dnd: true,
            diagnostics_logging: false,
            ui_scale: 1.0,
            bubble_width: default_bubble_width(),
            dict_sense_limit: DEFAULT_DICT_SENSE_LIMIT,
            ocr_language: String::new(),
            pin_follow_selection: false,
            app_scene_presets: true,
            custom_styles: Vec::new(),
            app_scene_rules: Vec::new(),
            backdrop_style: BackdropStyle::default(),
            merge_dictionary_cards: true,
            onboarding_dismissed: false,
            ocr_hint_dismissed: false,
            naming_hint_dismissed: false,
            context_vocab_enabled: false,
            anki: AnkiSettings::default(),
            disk_cache_enabled: true,
            hedged_minimal_enabled: false,
            collapse_llm_thinking: true,
        }
    }
}

/// Bootstrap pointer persisted in `%APPDATA%\glosyn\bootstrap.json` so local
/// configuration (`settings.json`, `history.json`, `vocabulary.md`) and
/// dictionary files can be relocated to any user-chosen folder.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct StoragePaths {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub data_dir: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dictionary_dir: String,
}

impl StoragePaths {
    pub fn normalized(&self) -> Self {
        let default_data = default_data_dir();
        let raw_data = self.data_dir.trim();
        let data_dir = if raw_data.is_empty() || same_win_path(Path::new(raw_data), &default_data) {
            String::new()
        } else {
            raw_data.to_owned()
        };
        let effective_data = if data_dir.is_empty() {
            default_data
        } else {
            PathBuf::from(&data_dir)
        };
        let raw_dict = self.dictionary_dir.trim();
        let dictionary_dir =
            if raw_dict.is_empty() || same_win_path(Path::new(raw_dict), &effective_data) {
                String::new()
            } else {
                raw_dict.to_owned()
            };
        Self {
            data_dir,
            dictionary_dir,
        }
    }

    pub fn effective_data_dir(&self) -> PathBuf {
        let trimmed = self.data_dir.trim();
        if trimmed.is_empty() {
            default_data_dir()
        } else {
            PathBuf::from(trimmed)
        }
    }

    pub fn effective_dictionary_dir(&self) -> PathBuf {
        let trimmed = self.dictionary_dir.trim();
        if trimmed.is_empty() {
            self.effective_data_dir()
        } else {
            PathBuf::from(trimmed)
        }
    }
}

fn same_win_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| -> String {
        p.to_string_lossy()
            .trim()
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    };
    norm(a) == norm(b)
}

#[cfg(test)]
thread_local! {
    static TEST_DATA_DIR: std::cell::OnceCell<tempfile::TempDir> = const { std::cell::OnceCell::new() };
}

#[cfg(test)]
pub(crate) fn isolate_data_dir() {
    TEST_DATA_DIR.with(|dir| {
        dir.get_or_init(|| tempfile::tempdir().unwrap());
    });
}

pub fn default_data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = TEST_DATA_DIR.with(|dir| dir.get().map(|d| d.path().to_owned())) {
        return path;
    }
    dirs::data_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("glosyn")
}

pub fn bootstrap_path() -> PathBuf {
    default_data_dir().join("bootstrap.json")
}

fn read_optional_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| format!("无法解析 {}：{e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("无法读取 {}：{e}", path.display())),
    }
}

fn with_active_paths<T>(access: impl FnOnce(&RwLock<StoragePaths>) -> T) -> T {
    #[cfg(test)]
    if TEST_DATA_DIR.with(|dir| dir.get().is_some()) {
        thread_local! {
            static TEST_PATHS: RwLock<StoragePaths> = RwLock::new(StoragePaths::default());
        }
        return TEST_PATHS.with(access);
    }
    static ACTIVE: OnceLock<RwLock<StoragePaths>> = OnceLock::new();
    access(ACTIVE.get_or_init(|| RwLock::new(StoragePaths::default())))
}

pub fn storage_paths() -> StoragePaths {
    with_active_paths(|slot| slot.read().unwrap_or_else(|e| e.into_inner()).clone())
}

fn set_storage_paths(paths: StoragePaths) {
    with_active_paths(|slot| *slot.write().unwrap_or_else(|e| e.into_inner()) = paths);
}

pub fn data_dir() -> PathBuf {
    storage_paths().effective_data_dir()
}

pub fn dictionary_dir() -> PathBuf {
    storage_paths().effective_dictionary_dir()
}

pub const TRANSLATION_CACHE_FILE: &str = "translate-cache.bin";

pub fn translation_cache_path() -> PathBuf {
    data_dir().join(TRANSLATION_CACHE_FILE)
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

/// Verify that `dir` can be created and written to before committing path changes.
pub fn ensure_writable_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("无法创建目录 {}: {e}", dir.display()))?;
    tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("目录无写入权限 {}: {e}", dir.display()))?;
    Ok(())
}

#[derive(Default)]
struct FileChanges(Vec<(PathBuf, Option<Vec<u8>>)>);

impl FileChanges {
    fn backup(&mut self, path: &Path) -> Result<(), String> {
        let original = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("无法备份 {}：{e}", path.display())),
        };
        self.0.push((path.to_owned(), original));
        Ok(())
    }

    fn rollback(self, mut error: String) -> String {
        for (path, original) in self.0.into_iter().rev() {
            let result = match original {
                Some(bytes) => atomic_file::write_bytes(&path, &bytes, "restore", "原文件"),
                None => match fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(err.to_string()),
                },
            };
            if let Err(err) = result {
                error.push_str(&format!("；还原 {} 失败：{err}", path.display()));
            }
        }
        error
    }
}

fn migrate_storage_files(
    old: &StoragePaths,
    new: &StoragePaths,
    changes: &mut FileChanges,
) -> Result<(), String> {
    migrate_files(
        &old.effective_data_dir(),
        &new.effective_data_dir(),
        &["vocabulary.md", "vocabulary-anki.tsv"],
        changes,
    )?;
    migrate_files(
        &old.effective_dictionary_dir(),
        &new.effective_dictionary_dir(),
        &[
            "custom_dict.csv",
            "custom_dict.tsv",
            "dictionary.csv",
            "ecdict.csv",
            "ecdict.csv.gz",
        ],
        changes,
    )
}

fn migrate_files(
    old_dir: &Path,
    new_dir: &Path,
    names: &[&str],
    changes: &mut FileChanges,
) -> Result<(), String> {
    if same_win_path(old_dir, new_dir) {
        return Ok(());
    }
    fs::create_dir_all(new_dir).map_err(|e| format!("创建目标目录失败: {e}"))?;
    for file_name in names {
        let src = old_dir.join(file_name);
        let dst = new_dir.join(file_name);
        let mut source = match fs::File::open(&src) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("读取 {} 失败: {e}", src.display())),
        };
        if dst.is_file() {
            continue;
        }
        let mut copy = || -> std::io::Result<()> {
            let mut temp = tempfile::NamedTempFile::new_in(new_dir)?;
            std::io::copy(&mut source, &mut temp)?;
            temp.as_file().sync_all()?;
            match temp.persist_noclobber(&dst) {
                Ok(_) => {
                    changes.0.push((dst.clone(), None));
                    Ok(())
                }
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists && dst.is_file() => {
                    Ok(())
                }
                Err(e) => Err(e.error),
            }
        };
        copy().map_err(|e| format!("迁移 {} 到 {} 失败: {e}", src.display(), dst.display()))?;
    }
    Ok(())
}

pub fn save_migrated_settings(
    old: &StoragePaths,
    new: &StoragePaths,
    settings: &Settings,
    history: &crate::history::HistoryStore,
) -> Result<Option<crate::history::HistoryStore>, String> {
    if !same_win_path(&old.effective_data_dir(), &new.effective_data_dir()) {
        load_from(&new.effective_data_dir().join("settings.json"))?;
    }
    let migrated = persist_migration(old, new, settings, history, &bootstrap_path())?;
    set_storage_paths(new.clone());
    Ok(migrated)
}

fn persist_migration(
    old: &StoragePaths,
    new: &StoragePaths,
    settings: &Settings,
    history: &crate::history::HistoryStore,
    bootstrap: &Path,
) -> Result<Option<crate::history::HistoryStore>, String> {
    let old_dir = old.effective_data_dir();
    let new_dir = new.effective_data_dir();
    ensure_writable_dir(&new_dir)?;
    ensure_writable_dir(&new.effective_dictionary_dir())?;
    let history_path = new_dir.join("history.json");
    let mut migrated = None;
    if !same_win_path(&old_dir, &new_dir) {
        let mut merged = crate::history::HistoryStore::try_load_from(&history_path)?;
        merged.merge_missing_from(&history.snapshot(&old_dir.join("history.json"))?);
        migrated = Some(merged);
    }
    let mut changes = FileChanges::default();
    let result = (|| {
        migrate_storage_files(old, new, &mut changes)?;
        if let Some(merged) = &migrated {
            changes.backup(&history_path)?;
            changes.backup(&crate::history::wal_path_for(&history_path))?;
            merged.save_to(&history_path)?;
        }
        let settings_path = new_dir.join("settings.json");
        changes.backup(&settings_path)?;
        save_to(settings, &settings_path)?;
        let json = serde_json::to_string_pretty(new).map_err(|e| e.to_string())?;
        atomic_file::write_text(bootstrap, &json, "bootstrap", "路径引导配置")
    })();
    result.map_err(|err| changes.rollback(err))?;
    Ok(migrated)
}

#[cfg_attr(not(test), allow(dead_code))] // Startup uses load_with_existed to detect a fresh install.
pub fn load() -> Result<Settings, String> {
    Ok(load_with_existed()?.0)
}

/// Load settings and report whether `settings.json` already existed.
/// The flag is captured before a missing default file is created.
pub fn load_with_existed() -> Result<(Settings, bool), String> {
    let paths = read_optional_json::<StoragePaths>(&bootstrap_path())?
        .unwrap_or_default()
        .normalized();
    let path = paths.effective_data_dir().join("settings.json");
    let existed = path.is_file();
    let settings = match load_from(&path)? {
        Some(settings) => settings,
        None if paths.data_dir.is_empty() => {
            let settings = Settings {
                language_pair: Some(crate::languages::LanguagePair::suggested("")),
                minimal_translation: true,
                ocr_minimal: Some(false),
                ..Settings::default()
            };
            save_to(&settings, &path)?;
            settings
        }
        None => {
            return Err(format!(
                "找不到已配置的数据文件 {}，请检查数据目录。",
                path.display()
            ));
        }
    };
    set_storage_paths(paths);
    Ok((settings, existed))
}

pub fn load_from(path: &Path) -> Result<Option<Settings>, String> {
    let mut settings = read_optional_json::<Settings>(path)?;
    if let Some(settings) = &mut settings {
        // Existing shortcuts own their chords when upgrading a file without a replacement key.
        if settings.hotkeys.replace.is_empty() {
            let combo = HotkeySettings::default().replace;
            if KNOWN_HOTKEY_IDS.iter().any(|id| {
                settings
                    .hotkeys
                    .active_combo(id)
                    .is_some_and(|key| crate::app::same_shortcut(key, &combo))
            }) {
                settings.hotkeys.set_enabled(HK_REPLACE, false);
            }
            settings.hotkeys.replace = combo;
        }
        settings.normalize();
        if let Some(pair) = &settings.language_pair {
            pair.validate()?;
        }
    }
    Ok(settings)
}

pub fn save(settings: &Settings) -> Result<(), String> {
    save_to(settings, &settings_path())
}

pub fn save_login_change(settings: &Settings) -> Result<(), String> {
    let path = settings_path();
    let mut changes = FileChanges::default();
    changes.backup(&path)?;
    save_to(settings, &path)?;
    match read_optional_json::<Settings>(&path) {
        Ok(Some(saved)) if saved.login_mode == settings.login_mode => Ok(()),
        Ok(_) => Err(changes.rollback("登录启动偏好写入后校验失败。".into())),
        Err(error) => Err(changes.rollback(error)),
    }
}

pub fn save_to(settings: &Settings, path: &Path) -> Result<(), String> {
    if let Some(pair) = &settings.language_pair {
        pair.validate()?;
    }
    settings
        .services
        .validate_models()
        .map_err(|(service, err)| format!("{} · {err}", service.label(&settings.services)))?;
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    atomic_file::write_text(path, &text, "settings", "配置")
}

impl Settings {
    pub fn reading_language(&self) -> &str {
        self.language_pair
            .as_ref()
            .map_or(&self.target_language, |p| &p.native)
    }

    pub fn translation_target(&self, detected: &str, requested: &str) -> String {
        if let Some(pair) = &self.language_pair
            && (requested.is_empty() || requested == "auto")
        {
            return pair.target(detected).into();
        }
        crate::languages::resolve_target(detected, requested, &self.target_language)
    }

    /// Whether OCR opens the compact translation window.
    pub fn screenshot_minimal(&self) -> bool {
        self.ocr_minimal.unwrap_or(self.minimal_translation)
    }

    /// Disk cache is only effective while local history is enabled.
    pub fn disk_cache_active(&self) -> bool {
        self.history_enabled && self.disk_cache_enabled
    }

    pub fn normalize(&mut self) {
        self.update.set_policy(self.update.policy());
        if self.auto_translate_ms != 0 {
            self.auto_translate_ms = self.auto_translate_ms.clamp(100, 5_000);
        }
        let mut known: Vec<String> = DEFAULT_ORDER.iter().map(|s| s.to_string()).collect();
        let mut ids = std::collections::HashSet::new();
        self.services.custom.retain(|s| ids.insert(s.id));
        for custom in &mut self.services.custom {
            custom.name = custom.name.trim().to_owned();
            custom.api.base_url = custom.api.base_url.trim().to_owned();
            custom.api.model = custom.api.model.trim().to_owned();
            known.push(crate::translate::Service::Custom(custom.id).name());
        }
        self.services
            .enabled
            .retain(|s| known.iter().any(|k| k == s));
        dedupe(&mut self.services.enabled);
        self.services.order.retain(|s| known.iter().any(|k| k == s));
        dedupe(&mut self.services.order);
        for service in &self.services.enabled {
            if !self.services.order.contains(service) {
                self.services.order.push(service.clone());
            }
        }
        for service in &known {
            if !self.services.order.contains(service) {
                self.services.order.push(service.clone());
            }
        }

        self.services.openai.base_url = self.services.openai.base_url.trim().to_string();
        if self.services.openai.base_url.is_empty() {
            self.services.openai.base_url = OpenAISettings::builtin().base_url;
        }
        self.services.index_translate.model =
            self.services.index_translate.model.trim().to_string();
        self.services.openai.model = self.services.openai.model.trim().to_string();
        self.services.siliconflow.model = self.services.siliconflow.model.trim().to_string();
        self.services.zhipu.model = self.services.zhipu.model.trim().to_string();
        self.anki.endpoint = self.anki.endpoint.trim().to_string();
        self.anki.deck = self.anki.deck.trim().to_string();
        self.anki.model = self.anki.model.trim().to_string();
        self.anki.tags = self.anki.tags.trim().to_string();

        let valid_langs = crate::languages::list();
        if self.target_language != "auto" && !valid_langs.iter().any(|l| l == &self.target_language)
        {
            self.target_language = "zh-HANS".into();
        }

        let valid_styles = naming::styles();
        self.copy_formats
            .retain(|s| valid_styles.iter().any(|v| v == s));
        dedupe(&mut self.copy_formats);
        self.copy_formats.sort_by_key(|s| {
            valid_styles
                .iter()
                .position(|v| v == s)
                .unwrap_or(usize::MAX)
        });

        if self.hotkeys.app.legacy_quick_copy.take() == Some(false) {
            self.hotkeys.set_enabled(HK_APP_COPY_NUMBERED, false);
        }
        let defaults = HotkeySettings::default();
        for id in KNOWN_HOTKEY_IDS {
            if let Some(slot) = self.hotkeys.raw_combo_mut(id) {
                *slot = slot.trim().to_string();
                if slot.is_empty() {
                    *slot = defaults.raw_combo(id).to_owned();
                    self.hotkeys.set_enabled(id, false);
                }
            }
        }
        self.hotkeys
            .disabled
            .retain(|id| KNOWN_HOTKEY_IDS.contains(&id.as_str()));
        dedupe(&mut self.hotkeys.disabled);
        self.hotkeys.excluded_apps = self.hotkeys.excluded_apps.trim().to_string();
        self.selection_toolbar.normalize();
        self.update.skipped_version = self.update.skipped_version.trim().to_string();
        self.update.last_seen_version = self.update.last_seen_version.trim().to_string();
        self.ocr_language = self.ocr_language.trim().to_string();

        self.llm_profile = self.llm_profile.trim().to_owned();
        self.custom_styles.truncate(MAX_CUSTOM_STYLES);
        for style in &mut self.custom_styles {
            style.name = style.name.trim().to_owned();
            style.short_label = style.short_label.trim().to_owned();
            style.prompt = style.prompt.trim().chars().take(1_500).collect();
            if style.short_label.is_empty() {
                style.short_label = style.name.chars().take(4).collect();
            }
        }
        let custom_style_codes: std::collections::HashSet<_> = self
            .custom_styles
            .iter()
            .map(CustomLlmStyle::code)
            .collect();
        let valid_profile = |code: &str| {
            ["standard", "technical", "academic", "natural", "explain"].contains(&code)
                || custom_style_codes.contains(code)
        };
        if !valid_profile(&self.llm_profile) {
            self.llm_profile = "standard".into();
        }
        for rule in &mut self.app_scene_rules {
            rule.app_pattern = rule.app_pattern.trim().to_owned();
            rule.label = rule.label.trim().to_owned();
            rule.llm_profile = rule.llm_profile.trim().to_owned();
            if !rule.llm_profile.is_empty() && !valid_profile(&rule.llm_profile) {
                rule.llm_profile.clear();
            }
            rule.target_language = rule.target_language.trim().to_owned();
            if !rule.target_language.is_empty() {
                rule.target_language =
                    crate::languages::canonical(&rule.target_language).to_owned();
            }
        }
        if !self.ui_scale.is_finite() || !(0.85..=1.35).contains(&self.ui_scale) {
            self.ui_scale = 1.0;
        }
        self.bubble_width = clamp_bubble_width(self.bubble_width);
        if self.dict_sense_limit > 10 {
            self.dict_sense_limit = 10;
        }
    }

    pub fn service_enabled(&self, name: &str) -> bool {
        self.services.enabled.iter().any(|s| s == name)
    }

    /// Revert only the fields changed between `before` and `after` when they
    /// still hold the `after` value. Draft-only edits in untouched fields (or
    /// nested entries such as unsaved custom services) are preserved.
    pub fn restore_instant_delta(&mut self, before: &Settings, after: &Settings) {
        fn revert<T: PartialEq + Clone>(target: &mut T, before: &T, after: &T) {
            if before != after && target == after {
                *target = before.clone();
            }
        }
        if before.services.enabled != after.services.enabled {
            self.services
                .enabled
                .retain(|id| before.service_enabled(id) || !after.service_enabled(id));
            for (index, id) in before.services.enabled.iter().enumerate() {
                if !after.service_enabled(id)
                    && !self.service_enabled(id)
                    && self.services.resolve(id).is_some()
                {
                    let insertion = index.min(self.services.enabled.len());
                    self.services.enabled.insert(insertion, id.clone());
                }
            }
        }
        revert(
            &mut self.services.order,
            &before.services.order,
            &after.services.order,
        );
        revert(
            &mut self.services.index_translate,
            &before.services.index_translate,
            &after.services.index_translate,
        );
        revert(
            &mut self.services.openai,
            &before.services.openai,
            &after.services.openai,
        );
        revert(
            &mut self.services.siliconflow,
            &before.services.siliconflow,
            &after.services.siliconflow,
        );
        revert(
            &mut self.services.zhipu,
            &before.services.zhipu,
            &after.services.zhipu,
        );
        revert(
            &mut self.services.custom,
            &before.services.custom,
            &after.services.custom,
        );
        revert(
            &mut self.target_language,
            &before.target_language,
            &after.target_language,
        );
        revert(
            &mut self.language_pair,
            &before.language_pair,
            &after.language_pair,
        );
        revert(
            &mut self.identifier.auto_split,
            &before.identifier.auto_split,
            &after.identifier.auto_split,
        );
        revert(
            &mut self.identifier.strip_code_comments,
            &before.identifier.strip_code_comments,
            &after.identifier.strip_code_comments,
        );
        revert(
            &mut self.identifier.flatten_newlines,
            &before.identifier.flatten_newlines,
            &after.identifier.flatten_newlines,
        );
        revert(
            &mut self.identifier.strip_markdown,
            &before.identifier.strip_markdown,
            &after.identifier.strip_markdown,
        );
        revert(
            &mut self.copy_formats,
            &before.copy_formats,
            &after.copy_formats,
        );
        revert(
            &mut self.selection_toolbar,
            &before.selection_toolbar,
            &after.selection_toolbar,
        );
        revert(
            &mut self.hotkeys.panel,
            &before.hotkeys.panel,
            &after.hotkeys.panel,
        );
        revert(
            &mut self.hotkeys.ocr,
            &before.hotkeys.ocr,
            &after.hotkeys.ocr,
        );
        revert(
            &mut self.hotkeys.selection,
            &before.hotkeys.selection,
            &after.hotkeys.selection,
        );
        revert(
            &mut self.hotkeys.replace,
            &before.hotkeys.replace,
            &after.hotkeys.replace,
        );
        revert(
            &mut self.hotkeys.minimal_translation,
            &before.hotkeys.minimal_translation,
            &after.hotkeys.minimal_translation,
        );
        revert(
            &mut self.hotkeys.disabled,
            &before.hotkeys.disabled,
            &after.hotkeys.disabled,
        );
        revert(
            &mut self.hotkeys.double_ctrl,
            &before.hotkeys.double_ctrl,
            &after.hotkeys.double_ctrl,
        );
        revert(
            &mut self.hotkeys.selection_badge,
            &before.hotkeys.selection_badge,
            &after.hotkeys.selection_badge,
        );
        revert(
            &mut self.hotkeys.selection_badge_ibeam,
            &before.hotkeys.selection_badge_ibeam,
            &after.hotkeys.selection_badge_ibeam,
        );
        revert(
            &mut self.hotkeys.excluded_apps,
            &before.hotkeys.excluded_apps,
            &after.hotkeys.excluded_apps,
        );
        revert(
            &mut self.hotkeys.app.submit_with_ctrl_enter,
            &before.hotkeys.app.submit_with_ctrl_enter,
            &after.hotkeys.app.submit_with_ctrl_enter,
        );
        revert(
            &mut self.hotkeys.app.legacy_quick_copy,
            &before.hotkeys.app.legacy_quick_copy,
            &after.hotkeys.app.legacy_quick_copy,
        );
        revert(
            &mut self.hotkeys.app.pin,
            &before.hotkeys.app.pin,
            &after.hotkeys.app.pin,
        );
        revert(
            &mut self.hotkeys.app.history,
            &before.hotkeys.app.history,
            &after.hotkeys.app.history,
        );
        revert(
            &mut self.hotkeys.app.copy_primary,
            &before.hotkeys.app.copy_primary,
            &after.hotkeys.app.copy_primary,
        );
        revert(
            &mut self.hotkeys.app.copy_numbered,
            &before.hotkeys.app.copy_numbered,
            &after.hotkeys.app.copy_numbered,
        );
        revert(
            &mut self.update.auto_check,
            &before.update.auto_check,
            &after.update.auto_check,
        );
        revert(
            &mut self.update.auto_update,
            &before.update.auto_update,
            &after.update.auto_update,
        );
        revert(
            &mut self.update.include_prerelease,
            &before.update.include_prerelease,
            &after.update.include_prerelease,
        );
        revert(
            &mut self.update.mirror,
            &before.update.mirror,
            &after.update.mirror,
        );
        revert(
            &mut self.update.skipped_version,
            &before.update.skipped_version,
            &after.update.skipped_version,
        );
        revert(
            &mut self.update.last_seen_version,
            &before.update.last_seen_version,
            &after.update.last_seen_version,
        );
        revert(
            &mut self.bubble.auto_hide,
            &before.bubble.auto_hide,
            &after.bubble.auto_hide,
        );
        revert(
            &mut self.minimal_translation,
            &before.minimal_translation,
            &after.minimal_translation,
        );
        revert(
            &mut self.ocr_minimal,
            &before.ocr_minimal,
            &after.ocr_minimal,
        );
        revert(
            &mut self.snip_overlay_default,
            &before.snip_overlay_default,
            &after.snip_overlay_default,
        );
        revert(&mut self.dark_mode, &before.dark_mode, &after.dark_mode);
        revert(&mut self.login_mode, &before.login_mode, &after.login_mode);
        revert(
            &mut self.history_enabled,
            &before.history_enabled,
            &after.history_enabled,
        );
        revert(
            &mut self.auto_translate_ms,
            &before.auto_translate_ms,
            &after.auto_translate_ms,
        );
        revert(
            &mut self.direct_replacement,
            &before.direct_replacement,
            &after.direct_replacement,
        );
        revert(
            &mut self.online_pronunciation,
            &before.online_pronunciation,
            &after.online_pronunciation,
        );
        revert(
            &mut self.llm_profile,
            &before.llm_profile,
            &after.llm_profile,
        );
        revert(&mut self.glossary, &before.glossary, &after.glossary);
        revert(
            &mut self.fullscreen_dnd,
            &before.fullscreen_dnd,
            &after.fullscreen_dnd,
        );
        revert(
            &mut self.diagnostics_logging,
            &before.diagnostics_logging,
            &after.diagnostics_logging,
        );
        revert(&mut self.ui_scale, &before.ui_scale, &after.ui_scale);
        revert(
            &mut self.bubble_width,
            &before.bubble_width,
            &after.bubble_width,
        );
        revert(
            &mut self.dict_sense_limit,
            &before.dict_sense_limit,
            &after.dict_sense_limit,
        );
        revert(
            &mut self.ocr_language,
            &before.ocr_language,
            &after.ocr_language,
        );
        revert(
            &mut self.pin_follow_selection,
            &before.pin_follow_selection,
            &after.pin_follow_selection,
        );
        revert(
            &mut self.app_scene_presets,
            &before.app_scene_presets,
            &after.app_scene_presets,
        );
        revert(
            &mut self.custom_styles,
            &before.custom_styles,
            &after.custom_styles,
        );
        revert(
            &mut self.app_scene_rules,
            &before.app_scene_rules,
            &after.app_scene_rules,
        );
        revert(
            &mut self.backdrop_style,
            &before.backdrop_style,
            &after.backdrop_style,
        );
        revert(
            &mut self.merge_dictionary_cards,
            &before.merge_dictionary_cards,
            &after.merge_dictionary_cards,
        );
        revert(
            &mut self.onboarding_dismissed,
            &before.onboarding_dismissed,
            &after.onboarding_dismissed,
        );
        revert(
            &mut self.ocr_hint_dismissed,
            &before.ocr_hint_dismissed,
            &after.ocr_hint_dismissed,
        );
        revert(
            &mut self.naming_hint_dismissed,
            &before.naming_hint_dismissed,
            &after.naming_hint_dismissed,
        );
        revert(
            &mut self.context_vocab_enabled,
            &before.context_vocab_enabled,
            &after.context_vocab_enabled,
        );
        revert(
            &mut self.anki.enabled,
            &before.anki.enabled,
            &after.anki.enabled,
        );
        revert(
            &mut self.anki.endpoint,
            &before.anki.endpoint,
            &after.anki.endpoint,
        );
        revert(&mut self.anki.deck, &before.anki.deck, &after.anki.deck);
        revert(&mut self.anki.model, &before.anki.model, &after.anki.model);
        revert(&mut self.anki.tags, &before.anki.tags, &after.anki.tags);
        revert(
            &mut self.disk_cache_enabled,
            &before.disk_cache_enabled,
            &after.disk_cache_enabled,
        );
        revert(
            &mut self.hedged_minimal_enabled,
            &before.hedged_minimal_enabled,
            &after.hedged_minimal_enabled,
        );
        revert(
            &mut self.collapse_llm_thinking,
            &before.collapse_llm_thinking,
            &after.collapse_llm_thinking,
        );
    }
}

fn dedupe(items: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|item| seen.insert(item.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::Service;

    #[test]
    fn locked_or_malformed_settings_are_preserved_and_missing_is_distinct() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(load_from(&path).unwrap().is_none());
        let offline = br#"{"historyEnabled":false,"services":{"enabled":["dictionary"]}}"#;
        fs::write(&path, offline).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(load_from(&path).is_err());
        drop(lock);
        let restored = load_from(&path).unwrap().unwrap();
        assert!(!restored.history_enabled && !restored.service_enabled("index-translate"));
        assert!(!restored.online_pronunciation);
        fs::write(&path, b"broken JSON").unwrap();
        assert!(load_from(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), b"broken JSON");
    }

    #[test]
    fn failed_bootstrap_rolls_back_destination_settings_history_and_copied_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| StoragePaths {
            data_dir: dir.path().join(name).display().to_string(),
            dictionary_dir: String::new(),
        };
        let old = path("old");
        let new = path("new");
        let source = old.effective_data_dir();
        let target = new.effective_data_dir();
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("vocabulary.md"), "personal notes").unwrap();
        fs::write(target.join("settings.json"), "original settings").unwrap();
        fs::write(target.join("history.json"), "{\"entries\":[]}").unwrap();
        let journal = target.join("history.json.wal");
        let incomplete =
            r#"{"op":"put","entry":{"source":"pending","translation":"保留增量","starred":true}}"#;
        fs::write(&journal, incomplete).unwrap();
        let blocked = dir.path().join("bootstrap.json");
        fs::create_dir(&blocked).unwrap();
        let migrate = || {
            persist_migration(
                &old,
                &new,
                &Settings::default(),
                &crate::history::HistoryStore::default(),
                &blocked,
            )
        };
        assert!(migrate().is_err_and(|error| error.contains("历史增量日志")));
        assert_eq!(fs::read_to_string(&journal).unwrap(), incomplete);
        assert!(!target.join("vocabulary.md").exists());
        let pending = crate::history::HistoryEntry {
            source: "pending".into(),
            translation: "保留增量".into(),
            starred: true,
            ..Default::default()
        };
        let record = serde_json::json!({"op":"put", "entry": pending}).to_string();
        fs::write(&journal, &record).unwrap();
        assert!(migrate().is_err_and(|error| error.contains("路径引导配置")));
        assert_eq!(
            fs::read_to_string(target.join("settings.json")).unwrap(),
            "original settings"
        );
        assert_eq!(
            fs::read_to_string(target.join("history.json")).unwrap(),
            "{\"entries\":[]}"
        );
        assert_eq!(fs::read_to_string(&journal).unwrap(), record);
        let restored =
            crate::history::HistoryStore::try_load_from(&target.join("history.json")).unwrap();
        assert!(restored.is_starred("pending", "zh-HANS"));
        assert!(!target.join("vocabulary.md").exists());
    }

    #[test]
    fn model_urls_with_credentials_are_never_written_to_settings() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("settings.json");
        let mut s = Settings::default();
        s.services.openai.base_url = "https://example.org/v1?api-version=2025-01-01".into();
        save_to(&s, &file).unwrap();
        let before = fs::read(&file).unwrap();
        for parameter in [
            "key",
            "api%5Fkey",
            "access_token",
            "x-amz-signature",
            "Ocp-Apim-Subscription-Key",
        ] {
            s.services.openai.base_url = format!("https://example.org/v1?{parameter}=example");
            assert!(save_to(&s, &file).is_err());
        }
        s.services.openai = OpenAISettings::builtin();
        s.services.add_custom();
        s.services.custom[0].api = OpenAISettings {
            base_url: "https://user:example@example.org/v1".into(),
            model: "sample".into(),
        };
        assert!(save_to(&s, &file).is_err());
        assert_eq!(fs::read(&file).unwrap(), before);
    }

    #[test]
    fn login_modes_keep_legacy_boolean_and_undo_restores_preference() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.login_mode, LoginMode::Off);
        for (legacy, mode) in [(false, LoginMode::Off), (true, LoginMode::Tray)] {
            let original: Settings = serde_json::from_value(serde_json::json!({
                "openAtLogin": legacy,
                "otherFuturePreference": true
            }))
            .unwrap();
            assert_eq!(original.login_mode, mode);
            let mut edited = original.clone();
            edited.login_mode = LoginMode::Panel;
            settings = edited.clone();
            settings.glossary = "draft".into();
            settings.restore_instant_delta(&original, &edited);
            assert_eq!(settings.login_mode, mode);
            assert_eq!(settings.glossary, "draft");
        }
        for mode in [LoginMode::Off, LoginMode::Tray, LoginMode::Panel] {
            settings.login_mode = mode;
            let json = serde_json::to_value(&settings).unwrap();
            assert_eq!(json["openAtLogin"], mode != LoginMode::Off);
            let restored: Settings = serde_json::from_value(json).unwrap();
            assert_eq!(restored.login_mode, mode);
        }
    }

    #[test]
    fn update_policy_round_trips_legacy_preferences() {
        for (check, download, policy) in [
            (false, false, UpdatePolicy::Manual),
            (false, true, UpdatePolicy::Manual),
            (true, false, UpdatePolicy::Notify),
            (true, true, UpdatePolicy::InstallOnExit),
        ] {
            let mut settings: UpdateSettings = serde_json::from_value(serde_json::json!({
                "autoCheck": check, "autoUpdate": download
            }))
            .unwrap();
            assert_eq!(settings.policy(), policy);
            settings.set_policy(policy);
            assert_eq!(
                (settings.auto_check, settings.auto_update),
                (check, check && download)
            );
        }
    }

    #[test]
    fn update_opt_out_wins_over_contradictory_legacy_flags() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"update":{"autoCheck":false,"autoUpdate":true}}"#).unwrap();
        settings.normalize();
        assert!(!settings.update.auto_check);
        assert!(!settings.update.auto_update);
    }

    #[test]
    fn automatic_update_checks_require_opt_in() {
        assert!(!Settings::default().update.auto_check);
        assert_eq!(Settings::default().update.mirror, UPDATE_MIRROR_AUTO);
        assert_eq!(
            serde_json::from_str::<Settings>("{}")
                .unwrap()
                .update
                .mirror,
            UPDATE_MIRROR_AUTO
        );
        assert!(
            !serde_json::from_str::<Settings>("{}")
                .unwrap()
                .update
                .auto_check
        );
        assert!(
            serde_json::from_str::<Settings>(r#"{"update":{"autoCheck":true}}"#)
                .unwrap()
                .update
                .auto_check
        );
    }

    #[test]
    fn default_roundtrip() {
        let mut s = Settings::default();
        s.normalize();
        let text = serde_json::to_string(&s).unwrap();
        let mut back: Settings = serde_json::from_str(&text).unwrap();
        back.normalize();
        assert_eq!(back.services.enabled, s.services.enabled);
        assert_eq!(back.services.order, s.services.order);
    }

    #[test]
    fn blank_builtin_models_roundtrip_and_resolve_only_when_used() {
        use crate::translate::Service;
        let mut settings = Settings::default();
        settings.services.index_translate.model.clear();
        settings.services.openai.model.clear();
        settings.services.siliconflow.model.clear();
        settings.services.zhipu.model.clear();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        save_to(&settings, &path).unwrap();
        let services = load_from(&path).unwrap().unwrap().services;
        for (service, raw, expected) in [
            (
                Service::IndexTranslate,
                services.index_translate.model,
                INDEX_TRANSLATE_MODEL,
            ),
            (Service::OpenAI, services.openai.model, OPENAI_MODEL),
            (
                Service::SiliconFlow,
                services.siliconflow.model,
                SILICONFLOW_MODEL,
            ),
            (Service::Zhipu, services.zhipu.model, ZHIPU_MODEL),
        ] {
            assert!(raw.is_empty());
            assert_eq!(service.model_name(&raw), expected);
        }
    }

    #[test]
    fn screenshot_overlay_is_opt_in_persisted_and_undoable() {
        let before: Settings = serde_json::from_str("{}").unwrap();
        assert!(!before.snip_overlay_default);
        let mut after = before.clone();
        after.snip_overlay_default = true;
        let json = serde_json::to_value(&after).unwrap();
        assert_eq!(json["snipOverlayDefault"], true);
        let mut draft: Settings = serde_json::from_value(json).unwrap();
        draft.ocr_language = "fr".into();
        draft.restore_instant_delta(&before, &after);
        assert!(!draft.snip_overlay_default);
        assert_eq!(draft.ocr_language, "fr");
    }

    #[test]
    fn fresh_selections_use_the_compact_window_without_overriding_existing_preferences() {
        isolate_data_dir();
        let (mut settings, existed) = load_with_existed().unwrap();
        assert!(!existed && settings.minimal_translation);
        assert!(!settings.screenshot_minimal());
        settings.minimal_translation = false;
        settings.ocr_minimal = None;
        save(&settings).unwrap();
        let (loaded, existed) = load_with_existed().unwrap();
        assert!(existed && !loaded.minimal_translation);
        assert_eq!(loaded.ocr_minimal, None);
    }

    #[test]
    fn screenshot_minimal_inherits_until_overridden() {
        let mut s = Settings {
            minimal_translation: true,
            ..Default::default()
        };
        assert!(s.screenshot_minimal());
        s.ocr_minimal = Some(false);
        assert!(!s.screenshot_minimal());
    }

    #[test]
    fn service_reorder_moves_only_within_the_visible_group() {
        let mut list = ServiceSettings::default();
        let original = list.order.clone();
        list.move_service("index-translate", 2);
        assert_eq!(list.order[0], "dictionary");
        assert_eq!(list.order.last().unwrap(), "index-translate");
        assert_eq!(list.order[1..12], original[1..12]);
        list.move_service("index-translate", 0);
        assert_eq!(list.order, original);
        list.move_service("google", usize::MAX);
        assert_eq!(list.order[11], "google");
        assert_eq!(list.order[12], "dictionary");
        list.move_service("google", 0);
        assert_eq!(list.order, original);
    }

    #[test]
    fn keeps_only_known_services() {
        let mut s = Settings::default();
        s.services.enabled = vec!["nope".into(), "google".into(), "google".into()];
        s.normalize();
        assert_eq!(s.services.enabled, vec!["google"]);
    }

    #[test]
    fn normalizes_custom_styles_and_scene_rules() {
        let mut settings = Settings::default();
        let style = CustomLlmStyle {
            name: "  First Style  ".into(),
            short_label: "   ".into(),
            prompt: format!(" {} ", "é".repeat(1_501)),
            ..Default::default()
        };
        let style_code = style.code();
        settings.custom_styles = vec![style; MAX_CUSTOM_STYLES + 1];
        settings.llm_profile = style_code.clone();
        settings.app_scene_rules = vec![AppSceneRule {
            app_pattern: "  code; slack  ".into(),
            label: "  Review  ".into(),
            llm_profile: "custom:00000000-0000-0000-0000-000000000000".into(),
            target_language: "zh".into(),
            replacement_policy: ReplacementPolicy::CopyOnly,
            ..Default::default()
        }];
        settings.normalize();

        assert_eq!(settings.custom_styles.len(), MAX_CUSTOM_STYLES);
        assert_eq!(settings.custom_styles[0].name, "First Style");
        assert_eq!(settings.custom_styles[0].short_label, "Firs");
        assert_eq!(settings.custom_styles[0].prompt.chars().count(), 1_500);
        assert_eq!(settings.llm_profile, style_code);
        assert!(settings.app_scene_rules[0].llm_profile.is_empty());
        assert_eq!(settings.app_scene_rules[0].target_language, "zh-HANS");
        assert_eq!(settings.app_scene_rules[0].app_pattern, "code; slack");
        assert_eq!(
            settings.app_scene_rules[0].replacement_policy,
            ReplacementPolicy::CopyOnly
        );
    }

    #[test]
    fn preserves_empty_copy_formats_and_canonical_order() {
        let mut s = Settings::default();
        s.copy_formats.clear();
        s.normalize();
        assert!(s.copy_formats.is_empty());

        s.copy_formats = vec!["kebab".into(), "snake".into(), "lowerCamel".into()];
        s.normalize();
        assert_eq!(s.copy_formats, vec!["lowerCamel", "snake", "kebab"]);
    }

    #[test]
    fn storage_paths_collapse_default_and_migrate_files() {
        let def = default_data_dir();
        let p = StoragePaths {
            data_dir: def.to_string_lossy().to_string(),
            dictionary_dir: def.to_string_lossy().to_string(),
        }
        .normalized();
        assert!(p.data_dir.is_empty());
        assert!(p.dictionary_dir.is_empty());

        let fixture = tempfile::tempdir().unwrap();
        let old_dir = fixture.path().join("data");
        let new_dir = fixture.path().join("new-data");
        fs::create_dir_all(&old_dir).unwrap();
        fs::write(old_dir.join("vocabulary.md"), "# Vocab\n").unwrap();
        let old = StoragePaths {
            data_dir: old_dir.display().to_string(),
            dictionary_dir: String::new(),
        };
        let new = StoragePaths {
            data_dir: new_dir.display().to_string(),
            dictionary_dir: String::new(),
        };
        migrate_storage_files(&old, &new, &mut FileChanges::default()).unwrap();
        assert!(new_dir.join("vocabulary.md").is_file());
    }

    #[test]
    fn migrates_anki_vocabulary_export_with_the_data_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let old_dir = fixture.path().join("old-data");
        let new_dir = fixture.path().join("new-data");
        fs::create_dir_all(&old_dir).unwrap();
        fs::write(old_dir.join("vocabulary-anki.tsv"), "source\ttarget\n").unwrap();
        let old = StoragePaths {
            data_dir: old_dir.display().to_string(),
            dictionary_dir: String::new(),
        };
        let new = StoragePaths {
            data_dir: new_dir.display().to_string(),
            dictionary_dir: String::new(),
        };
        migrate_storage_files(&old, &new, &mut FileChanges::default()).unwrap();
        assert_eq!(
            fs::read_to_string(new_dir.join("vocabulary-anki.tsv")).unwrap(),
            "source\ttarget\n"
        );
    }

    #[test]
    fn moving_only_dictionary_files_keeps_history_private_and_surfaces_copy_errors() {
        let fixture = tempfile::tempdir().unwrap();
        let data = fixture.path().join("data");
        let dict = fixture.path().join("dictionary");
        fs::create_dir(&data).unwrap();
        for name in ["history.json", "vocabulary.md", "custom_dict.csv"] {
            fs::write(data.join(name), name).unwrap();
        }
        let old = StoragePaths {
            data_dir: data.display().to_string(),
            dictionary_dir: String::new(),
        };
        let new = StoragePaths {
            dictionary_dir: dict.display().to_string(),
            ..old.clone()
        };
        fs::create_dir_all(dict.join("custom_dict.csv")).unwrap();
        assert!(
            migrate_storage_files(&old, &new, &mut FileChanges::default())
                .unwrap_err()
                .contains("custom_dict.csv")
        );
        fs::remove_dir(dict.join("custom_dict.csv")).unwrap();
        migrate_storage_files(&old, &new, &mut FileChanges::default()).unwrap();
        assert_eq!(
            fs::read_to_string(dict.join("custom_dict.csv")).unwrap(),
            "custom_dict.csv"
        );
        fs::write(dict.join("custom_dict.csv"), "user overlay").unwrap();
        migrate_storage_files(&old, &new, &mut FileChanges::default()).unwrap();
        assert_eq!(
            fs::read_to_string(dict.join("custom_dict.csv")).unwrap(),
            "user overlay"
        );
        assert!(!dict.join("history.json").exists() && !dict.join("vocabulary.md").exists());
    }

    #[test]
    fn migrates_cleared_bindings_and_legacy_numbered_copy_to_switches() {
        let mut s: Settings = serde_json::from_str(r#"{"hotkeys":{"ocr":"","disabled":["selection","app.star"],"app":{"pin":"","quickCopyNumbers":false,"copyPrimary":"Alt+C"}}}"#).unwrap();
        s.normalize();
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("quickCopyNumbers") && !json.contains("app.star"));
        let mut restored: Settings = serde_json::from_str(&json).unwrap();
        restored.normalize();
        for id in [HK_OCR, HK_APP_PIN, HK_SELECTION, HK_APP_COPY_NUMBERED] {
            assert!(restored.hotkeys.active_combo(id).is_none());
            restored.hotkeys.set_enabled(id, true);
            assert_eq!(
                restored.hotkeys.active_combo(id),
                HotkeySettings::default().active_combo(id)
            );
        }
        assert_eq!(
            restored.hotkeys.active_combo(HK_APP_COPY_PRIMARY),
            Some("Alt+C")
        );
    }

    #[test]
    fn dict_sense_limit_defaults_to_three_and_normalizes_bounds() {
        let defaults = Settings::default();
        assert_eq!(defaults.dict_sense_limit, 3);

        let mut from_legacy: Settings = serde_json::from_str("{}").unwrap();
        from_legacy.normalize();
        assert_eq!(from_legacy.dict_sense_limit, 3);

        let mut unlimited: Settings = serde_json::from_str(r#"{"dictSenseLimit":0}"#).unwrap();
        unlimited.normalize();
        assert_eq!(unlimited.dict_sense_limit, 0);

        let mut huge: Settings = serde_json::from_str(r#"{"dictSenseLimit":99}"#).unwrap();
        huge.normalize();
        assert_eq!(huge.dict_sense_limit, 10);
    }

    #[test]
    fn bubble_width_defaults_clamps_and_deserializes_legacy_configs() {
        assert_eq!(Settings::default().bubble_width, 480.0);
        let mut legacy: Settings = serde_json::from_str("{}").unwrap();
        legacy.normalize();
        assert_eq!(legacy.bubble_width, 480.0);
        let saved: Settings = serde_json::from_str(r#"{"bubbleWidth":620}"#).unwrap();
        assert_eq!(saved.bubble_width, 620.0);

        assert_eq!(clamp_bubble_width(f32::NAN), 480.0);
        assert_eq!(clamp_bubble_width(f32::INFINITY), 480.0);
        assert_eq!(clamp_bubble_width(100.0), 400.0);
        assert_eq!(clamp_bubble_width(9999.0), 820.0);
        assert_eq!(clamp_bubble_width(512.0), 512.0);

        let mut narrow: Settings = serde_json::from_str(r#"{"bubbleWidth":120}"#).unwrap();
        narrow.normalize();
        assert_eq!(narrow.bubble_width, 400.0);
    }

    #[test]
    fn custom_service_presets_create_configured_services() {
        let mut services = ServiceSettings::default();
        let svc =
            services.add_custom_preset("DeepSeek", "https://api.deepseek.com/v1", "deepseek-chat");
        let Service::Custom(id) = svc else {
            panic!("expected custom service");
        };
        let entry = services.custom.iter().find(|c| c.id == id).unwrap();
        assert_eq!(entry.name, "DeepSeek");
        assert_eq!(entry.api.base_url, "https://api.deepseek.com/v1");
        assert_eq!(entry.api.model, "deepseek-chat");
        let name = svc.name();
        assert!(services.enabled.contains(&name));
        assert!(services.order.contains(&name));
        assert_eq!(services.resolve(&name), Some(svc));
        assert!(services.validate_models().is_ok());

        let blank = services.add_custom_preset("自定义 OpenAI 兼容", "", "");
        let Service::Custom(blank_id) = blank else {
            panic!("expected custom service");
        };
        assert!(services.custom.iter().any(|c| c.id == blank_id));
        assert_eq!(services.custom.len(), 2);
    }

    #[test]
    fn toolbar_settings_round_trip_preserves_visibility_order_and_legacy_switches() {
        use BadgeAction::*;
        let mut settings: Settings = serde_json::from_str(
            r#"{"hotkeys":{"selectionBadge":true,"selectionBadgeIbeam":false}}"#,
        )
        .unwrap();
        let original = settings.clone();
        assert_eq!(
            settings.selection_toolbar.actions(true, true, 6),
            (
                vec![Translate, Polish, Replace],
                vec![Speak, Lookup, Copy, Customize]
            )
        );
        let items = &mut settings.selection_toolbar.items;
        items.swap(0, 2);
        items[1].visible = false;
        items[4].visible = true;
        items.push(items[0]);
        items.remove(5);
        settings.normalize();
        let saved: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(saved.hotkeys.selection_badge);
        assert!(!saved.hotkeys.selection_badge_ibeam);
        assert!(!saved.direct_replacement);
        assert_eq!(
            saved.selection_toolbar.actions(true, true, 6),
            (
                vec![Replace, Translate, Lookup],
                vec![Polish, Speak, Copy, Customize]
            )
        );
        assert_eq!(
            saved.selection_toolbar.actions(false, true, 1),
            (
                vec![Translate],
                vec![Polish, Speak, Lookup, Copy, Customize]
            )
        );
        settings.restore_instant_delta(&original, &saved);
        assert_eq!(settings.selection_toolbar, original.selection_toolbar);
    }

    #[test]
    fn legacy_settings_default_ibeam_badge_and_diagnostics_logging() {
        let from_legacy: Settings = serde_json::from_str("{}").unwrap();
        assert!(from_legacy.hotkeys.selection_badge_ibeam);
        assert!(!from_legacy.diagnostics_logging);
    }

    #[test]
    fn legacy_v051_config_upgrades_with_wave2_defaults() {
        // A v0.5.1 settings file never wrote the Wave 2 fields.
        let legacy = r#"{
            "targetLanguage": "ja",
            "historyEnabled": false,
            "glossary": "swapchain = 交换链",
            "uiScale": 1.1,
            "services": { "enabled": ["dictionary"], "order": ["dictionary"] },
            "hotkeys": { "panel": "Alt+Space" }
        }"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, legacy).unwrap();

        let settings = load_from(&path)
            .unwrap()
            .expect("legacy settings file loads");
        assert_eq!(settings.target_language, "ja");
        assert!(!settings.history_enabled);
        assert_eq!(settings.glossary, "swapchain = 交换链");
        assert_eq!(settings.ui_scale, 1.1);
        assert_eq!(settings.hotkeys.panel, "Alt+Space");
        assert!(settings.service_enabled("dictionary"));
        assert_eq!(settings.backdrop_style, BackdropStyle::Solid);
        assert!(settings.merge_dictionary_cards);
        assert!(!settings.onboarding_dismissed);

        save_to(&settings, &path).unwrap();
        let restored = load_from(&path).unwrap().unwrap();
        assert_eq!(restored, settings);
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.contains("\"backdropStyle\": \"solid\""));
        assert!(written.contains("\"mergeDictionaryCards\": true"));
        assert!(written.contains("\"onboardingDismissed\": false"));
        assert!(!settings.context_vocab_enabled);
        assert!(!settings.anki.enabled);
        assert_eq!(settings.anki.effective_endpoint(), DEFAULT_ANKI_ENDPOINT);
        assert_eq!(settings.anki.effective_deck(), DEFAULT_ANKI_DECK);
        assert_eq!(settings.anki.effective_model(), DEFAULT_ANKI_MODEL);
    }

    #[test]
    fn context_vocab_and_anki_settings_roundtrip() {
        let mut settings = Settings::default();
        assert!(!settings.context_vocab_enabled);
        assert!(!settings.anki.enabled);
        settings.context_vocab_enabled = true;
        settings.anki.enabled = true;
        settings.anki.endpoint = "http://localhost:8765".into();
        settings.anki.deck = "English::Glosyn".into();
        settings.anki.model = "Glosyn Card".into();
        settings.anki.tags = "glosyn,reading".into();
        let encoded = serde_json::to_string(&settings).unwrap();
        let restored: Settings = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, settings);
        assert!(restored.context_vocab_enabled);
        assert!(restored.anki.enabled);
        assert_eq!(restored.anki.effective_endpoint(), "http://localhost:8765");
        assert_eq!(restored.anki.effective_deck(), "English::Glosyn");
        assert_eq!(restored.anki.effective_model(), "Glosyn Card");
    }

    #[test]
    fn backdrop_style_roundtrips_all_variants() {
        for (style, wire) in [
            (BackdropStyle::Solid, "\"solid\""),
            (BackdropStyle::Mica, "\"mica\""),
            (BackdropStyle::Acrylic, "\"acrylic\""),
        ] {
            assert_eq!(serde_json::to_string(&style).unwrap(), wire);
            assert_eq!(serde_json::from_str::<BackdropStyle>(wire).unwrap(), style);
        }
        assert_eq!(BackdropStyle::default(), BackdropStyle::Solid);

        let mut settings = Settings::default();
        for style in [
            BackdropStyle::Solid,
            BackdropStyle::Mica,
            BackdropStyle::Acrylic,
        ] {
            settings.backdrop_style = style;
            settings.merge_dictionary_cards = style != BackdropStyle::Mica;
            settings.onboarding_dismissed = style == BackdropStyle::Acrylic;
            let encoded = serde_json::to_string(&settings).unwrap();
            let restored: Settings = serde_json::from_str(&encoded).unwrap();
            assert_eq!(restored, settings);
            assert_eq!(restored.backdrop_style, style);
        }
    }

    #[test]
    fn legacy_settings_without_wave_b1_keys_keep_existing_values_compatible() {
        // A v0.7.x file stays loadable and keeps every existing value intact.
        let legacy = r#"{
            "targetLanguage": "ja",
            "historyEnabled": false,
            "glossary": "swapchain = 交换链",
            "contextVocabEnabled": false,
            "services": { "enabled": ["dictionary"], "order": ["dictionary"] }
        }"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, legacy).unwrap();
        let loaded = load_from(&path).unwrap().unwrap();
        assert_eq!(loaded.target_language, "ja");
        assert!(!loaded.history_enabled);
        assert_eq!(loaded.glossary, "swapchain = 交换链");
        assert!(!loaded.context_vocab_enabled);
        assert!(loaded.disk_cache_enabled);
        assert!(!loaded.hedged_minimal_enabled);
        assert!(loaded.collapse_llm_thinking);
        assert!(!loaded.disk_cache_active());

        save_to(&loaded, &path).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        for key in [
            "\"diskCacheEnabled\": true",
            "\"hedgedMinimalEnabled\": false",
            "\"collapseLlmThinking\": true",
        ] {
            assert!(
                written.contains(key),
                "missing defaulted setting {key}: {written}"
            );
        }
        let reloaded = load_from(&path).unwrap().unwrap();
        assert_eq!(reloaded, loaded);
    }

    #[test]
    fn wave_b1_switches_default_toggle_roundtrip_and_undo() {
        let defaults = Settings::default();
        assert!(defaults.disk_cache_enabled);
        assert!(!defaults.hedged_minimal_enabled);
        assert!(defaults.collapse_llm_thinking);
        assert!(defaults.disk_cache_active());

        let legacy: Settings = serde_json::from_str(r#"{"targetLanguage":"ja"}"#).unwrap();
        assert!(legacy.disk_cache_enabled);
        assert!(!legacy.hedged_minimal_enabled);
        assert!(legacy.collapse_llm_thinking);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut toggled = Settings {
            disk_cache_enabled: false,
            hedged_minimal_enabled: true,
            collapse_llm_thinking: false,
            ..Settings::default()
        };
        save_to(&toggled, &path).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        for key in [
            "\"diskCacheEnabled\": false",
            "\"hedgedMinimalEnabled\": true",
            "\"collapseLlmThinking\": false",
        ] {
            assert!(
                written.contains(key),
                "toggled setting not saved {key}: {written}"
            );
        }
        let restored = load_from(&path).unwrap().unwrap();
        assert!(!restored.disk_cache_enabled);
        assert!(restored.hedged_minimal_enabled);
        assert!(!restored.collapse_llm_thinking);
        assert!(!restored.disk_cache_active());

        toggled.disk_cache_enabled = true;
        assert!(toggled.disk_cache_active());
        toggled.history_enabled = false;
        assert!(toggled.disk_cache_enabled);
        assert!(!toggled.disk_cache_active());
        toggled.history_enabled = true;
        assert!(toggled.disk_cache_active());

        let before = Settings::default();
        let mut after = before.clone();
        after.disk_cache_enabled = false;
        after.hedged_minimal_enabled = true;
        after.collapse_llm_thinking = false;
        let mut current = after.clone();
        current.glossary = "draft untouched".into();
        current.restore_instant_delta(&before, &after);
        assert_eq!(current.disk_cache_enabled, before.disk_cache_enabled);
        assert_eq!(
            current.hedged_minimal_enabled,
            before.hedged_minimal_enabled
        );
        assert_eq!(current.collapse_llm_thinking, before.collapse_llm_thinking);
        assert_eq!(current.glossary, "draft untouched");
    }

    #[test]
    fn translation_cache_path_targets_the_active_data_dir() {
        let path = translation_cache_path();
        assert_eq!(path.file_name().unwrap(), TRANSLATION_CACHE_FILE);
        assert_eq!(path.parent().unwrap(), data_dir());
    }

    #[test]
    fn restore_instant_delta_reverts_only_the_last_instant_fields() {
        let mut before = Settings::default();
        before.normalize();
        let mut after = before.clone();
        after.dark_mode = Some(false);
        after.merge_dictionary_cards = false;
        after.disk_cache_enabled = false;
        after.hedged_minimal_enabled = true;
        after.collapse_llm_thinking = false;
        after.services.enabled.retain(|name| name != "dictionary");
        after.ui_scale = 1.10;

        let mut draft = after.clone();
        draft.glossary = "draft = 草稿".into();
        draft.services.custom.push(CustomService {
            id: Uuid::new_v4(),
            name: "草稿服务".into(),
            api: OpenAISettings {
                base_url: "https://draft.example/v1".into(),
                model: "draft".into(),
            },
        });
        // A field the user edited after the instant change keeps the newer draft value.
        draft.ui_scale = 1.22;

        draft.restore_instant_delta(&before, &after);

        assert_eq!(draft.dark_mode, before.dark_mode);
        assert!(draft.merge_dictionary_cards);
        assert!(draft.disk_cache_enabled);
        assert!(!draft.hedged_minimal_enabled);
        assert!(draft.collapse_llm_thinking);
        assert_eq!(draft.services.enabled, before.services.enabled);
        assert_eq!(draft.ui_scale, 1.22, "manually edited draft field wins");
        assert_eq!(draft.glossary, "draft = 草稿");
        assert_eq!(draft.services.custom.len(), 1);
        assert_eq!(draft.services.custom[0].name, "草稿服务");
    }
}
