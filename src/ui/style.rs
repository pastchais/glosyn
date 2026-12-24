use crate::translate::Service;
use gpui_kit::{
    component::{ActiveTheme, Theme, ThemeMode, scroll::ScrollbarMode},
    *,
};
use std::borrow::Cow;
use std::sync::OnceLock;

gpui_kit::assets::icon_assets!(
    PanelIcons,
    [
        Minimize2,
        Maximize2,
        Pin,
        X,
        ArrowLeftRight,
        SlidersHorizontal,
        Star,
        Volume2,
        RotateCw,
        ListX,
        ListRestart,
        GripVertical,
        Square,
        Copy,
        Eye,
        Trash,
        Download,
        ExternalLink,
        ArrowUp,
        ArrowDown,
        ChevronDown,
        ChevronRight,
        Keyboard,
        Info,
        LayoutGrid,
        Settings,
        Clock,
        BookOpen,
        Clipboard,
        Crop
    ]
);

pub(crate) struct Assets;
const FILLED_ICONS: [(&str, &[u8]); 2] = [
    (
        "icons/pin-filled.svg",
        include_bytes!("../../assets/icons/pin-filled.svg"),
    ),
    (
        "icons/star-filled.svg",
        include_bytes!("../../assets/icons/star-filled.svg"),
    ),
];
impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = FILLED_ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(bytes) = PanelIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }
    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(PanelIcons.list(path)?);
        paths.extend(
            FILLED_ICONS
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::from(*name)),
        );
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

pub(crate) fn install(dark: bool, scale: f32, cx: &mut App) {
    cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
    static HAS_VARIABLE_TEXT: OnceLock<bool> = OnceLock::new();
    let has_variable_text = *HAS_VARIABLE_TEXT.get_or_init(|| {
        cx.text_system()
            .all_font_names()
            .iter()
            .any(|f| f == "Segoe UI Variable Text")
    });
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    Theme::update(cx, |t| {
        let color = |d, l| Hsla::from(rgb(if dark { d } else { l }));
        let overlay = |d, l| Hsla::from(rgba(if dark { d } else { l }));
        t.font_family = if has_variable_text {
            "Segoe UI Variable Text"
        } else {
            "Segoe UI"
        }
        .into();
        t.mono_font_family = "Consolas".into();
        // Kit sizes its small button labels at 0.875 rem (12.25 px at 100%).
        t.font_size = px(14. * scale);
        t.radius = px(6.);
        t.radius_lg = px(8.);
        t.focus_ring = true;
        t.scrollbar_mode = ScrollbarMode::Always;
        let c = &mut t.colors;
        c.background = color(0x131417, 0xf0efec);
        c.sidebar = color(0x0e0f12, 0xebe9e4);
        c.popover = color(0x1b1d22, 0xffffff);
        c.foreground = color(0xf2f3f6, 0x18181b);
        c.muted_foreground = color(0x9398a6, 0x57534e);
        c.sidebar_foreground = c.foreground;
        c.popover_foreground = c.foreground;
        c.primary = color(0x4c9aff, 0x2563eb);
        c.primary_hover = color(0x66a9ff, 0x1d55d8);
        c.primary_active = color(0x3689f5, 0x194bbf);
        c.primary_foreground = color(0x0d0e11, 0xffffff);
        c.accent = overlay(0x4c9aff24, 0x2563eb1a);
        c.accent_foreground = color(0x7cb5ff, 0x1d4ed8);
        c.sidebar_accent = c.accent;
        c.sidebar_accent_foreground = c.accent_foreground;
        c.border = overlay(0xffffff16, 0x1c191718);
        c.sidebar_border = c.border;
        c.input = c.border;
        c.ring = overlay(0x4c9aff5c, 0x2563eb4e);
        c.selection = c.ring;
        c.secondary = overlay(0xffffff12, 0x18181b10);
        c.secondary_foreground = c.muted_foreground;
        c.secondary_hover = overlay(0xffffff1c, 0x18181b19);
        c.secondary_active = c.accent;
        c.button = c.secondary;
        c.button_hover = c.secondary_hover;
        c.button_active = c.accent;
        c.button_foreground = c.foreground;
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.muted = color(0x0d0e11, 0xeceae4);
        c.switch = overlay(0xffffff28, 0x18181b28);
        c.list_active = c.accent;
        c.list_hover = c.secondary_hover;
        c.danger = color(0xf87171, 0xdc2626);
        c.success = color(0x34d399, 0x059669);
    });
}

pub(super) fn logo(dark: bool, sz: f32) -> Img {
    use std::sync::{Arc, OnceLock};
    static DARK: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static LIGHT: OnceLock<Arc<RenderImage>> = OnceLock::new();
    let (cache, bytes): (_, &[u8]) = if dark {
        (&DARK, include_bytes!("../../assets/icon.png"))
    } else {
        (&LIGHT, include_bytes!("../../assets/icon-light.png"))
    };
    let image = cache.get_or_init(|| {
        super::snip::display_image(
            &image::load_from_memory(bytes)
                .expect("bundled Glosyn icon")
                .into_rgba8(),
        )
    });
    img(image.clone()).size(px(sz)).flex_shrink_0()
}
pub(super) fn surface(cx: &App) -> Div {
    div()
        .bg(cx.theme().popover)
        .border_1()
        .border_color(cx.theme().border)
        .rounded(px(8.))
}
pub(super) fn dot(color: Hsla) -> Div {
    div().size(px(7.)).flex_shrink_0().rounded_full().bg(color)
}
pub(super) fn service_color(service: Service) -> Hsla {
    rgb(match service {
        Service::IndexTranslate => 0xfb7299,
        Service::YoudaoWeb | Service::Youdao => 0xef4444,
        Service::Dictionary => 0xf59e0b,
        Service::SavedResult => 0x808080,
        Service::OpenAI | Service::Custom(_) => 0x10b981,
        Service::DeepL => 0x6366f1,
        Service::Google => 0x3b82f6,
        Service::SiliconFlow => 0x8b5cf6,
        Service::Zhipu => 0x06b6d4,
        Service::Baidu => 0x2563eb,
        Service::Volcengine => 0xec4899,
        Service::Tencent => 0x0ea5e9,
        Service::Azure => 0x0284c7,
    })
    .into()
}
