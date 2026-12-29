use crate::{config::BackdropStyle, translate::Service};
use gpui_kit::{
    base::input::CursorBlink,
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
        ArrowLeft,
        ChevronUp,
        Ellipsis,
        Pencil,
        SlidersHorizontal,
        Star,
        Volume2,
        RotateCw,
        ListX,
        ListRestart,
        GripVertical,
        Square,
        Copy,
        Image,
        Check,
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

fn backdrop_color(dark: bool, style: BackdropStyle) -> Rgba {
    let mut color = rgb(if dark { 0x24231f } else { 0xf0efec });
    color.a = match style {
        BackdropStyle::Solid => 1.,
        BackdropStyle::Mica => {
            if dark {
                0.42
            } else {
                0.52
            }
        }
        BackdropStyle::Acrylic => {
            if dark {
                0.56
            } else {
                0.62
            }
        }
    };
    color
}

fn sidebar_color(dark: bool, style: BackdropStyle) -> Rgba {
    match style {
        BackdropStyle::Solid => rgb(if dark { 0x1c1b18 } else { 0xebe9e4 }),
        // Painted on top of Root's translucent backdrop (and over popover in segmented
        // tracks), so use a light veil rather than a second opaque layer.
        BackdropStyle::Mica => rgba(if dark { 0x05040238 } else { 0x1c19170c }),
        BackdropStyle::Acrylic => rgba(if dark { 0x0504023c } else { 0x1c19170f }),
    }
}

fn surface_color(dark: bool, style: BackdropStyle) -> Rgba {
    let mut color = rgb(if dark { 0x312f2a } else { 0xffffff });
    color.a = match style {
        BackdropStyle::Solid => 1.,
        BackdropStyle::Mica => {
            if dark {
                0.92
            } else {
                0.88
            }
        }
        BackdropStyle::Acrylic => {
            if dark {
                0.94
            } else {
                0.90
            }
        }
    };
    color
}

fn well_color(dark: bool, style: BackdropStyle) -> Rgba {
    let mut color = rgb(if dark { 0x1e1d1a } else { 0xeceae4 });
    color.a = match style {
        BackdropStyle::Solid => 1.,
        BackdropStyle::Mica => 0.90,
        BackdropStyle::Acrylic => 0.92,
    };
    color
}

fn text_colors(dark: bool) -> (Rgba, Rgba) {
    if dark {
        (rgb(0xf0e9dc), rgb(0xbeb6a8))
    } else {
        (rgb(0x18181b), rgb(0x57534e))
    }
}

fn focus_color(dark: bool) -> Rgba {
    rgb(if dark { 0xabc5e8 } else { 0x1d4ed8 })
}

pub(super) const POS_BADGE_OPACITY: f32 = 0.12;

pub(super) fn pos_ink(pos: &str, dark: bool) -> Rgba {
    let (light, charcoal) = match pos.trim().trim_end_matches('.') {
        "n" | "pl" | "n./v" | "可数" | "不可数" | "可/不可数" => (0x163fba, 0x90caff),
        "v" | "vt" | "vi" | "aux" | "vt./vi" | "vt.&vi" | "vi./vt" | "v./n" | "系动" => {
            (0x005a40, 0x47dfa3)
        }
        "a" | "adj" => (0x794000, 0xffce75),
        "ad" | "adv" => (0x8e2b12, 0xffb095),
        "prep" | "conj" | "pron" | "art" | "num" => (0x573997, 0xe2b1ff),
        "int" | "interj" => (0x792453, 0xffabd6),
        _ => (0x514d48, 0xd8d0c2),
    };
    rgb(if dark { charcoal } else { light })
}

pub(crate) fn install(dark: bool, scale: f32, backdrop_style: BackdropStyle, cx: &mut App) {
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
    let cursor_blink = if cx.reduce_motion() {
        CursorBlink::steady()
    } else {
        CursorBlink::default().with_idle_timeout(std::time::Duration::from_millis(1500))
    };
    Theme::update(cx, |t| {
        t.cursor_blink = cursor_blink;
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
        c.background = backdrop_color(dark, backdrop_style).into();
        c.sidebar = sidebar_color(dark, backdrop_style).into();
        c.popover = surface_color(dark, backdrop_style).into();
        let (foreground, muted) = text_colors(dark);
        c.foreground = foreground.into();
        c.muted_foreground = muted.into();
        c.sidebar_foreground = c.foreground;
        c.popover_foreground = c.foreground;
        c.primary = color(0x9db7dc, 0x2563eb);
        c.primary_hover = focus_color(dark).into();
        c.primary_active = color(0x8faacd, 0x1e40af);
        c.primary_foreground = color(0x19263b, 0xffffff);
        c.accent = overlay(0x9db7dc22, 0x2563eb18);
        c.accent_foreground = focus_color(dark).into();
        c.sidebar_accent = c.accent;
        c.sidebar_accent_foreground = c.accent_foreground;
        c.border = overlay(0xf0e9dc1c, 0x1c191718);
        c.sidebar_border = c.border;
        c.input = c.border;
        c.ring = c.accent_foreground;
        c.selection = overlay(0x9db7dc5c, 0x2563eb4e);
        c.secondary = overlay(0xf0e9dc10, 0x18181b10);
        c.secondary_foreground = c.muted_foreground;
        c.secondary_hover = overlay(0xf0e9dc19, 0x18181b19);
        c.secondary_active = c.accent;
        c.button = c.secondary;
        c.button_hover = c.secondary_hover;
        c.button_active = c.accent;
        c.button_foreground = c.foreground;
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.muted = well_color(dark, backdrop_style).into();
        c.switch = overlay(0xf0e9dc33, 0x18181b28);
        c.list_active = c.accent;
        c.list_hover = c.secondary_hover;
        c.danger = color(0xf87171, 0xb91c1c);
        c.success = color(0x34d399, 0x056847);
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
pub(super) fn paper(cx: &App) -> Div {
    div().bg(cx.theme().popover).rounded(px(8.))
}
pub(super) fn surface(cx: &App) -> Div {
    paper(cx).border_1().border_color(cx.theme().border)
}
pub(super) fn kbd(label: impl Into<SharedString>, cx: &App) -> Div {
    let label = label.into();
    div()
        .flex_shrink_0()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(rems(0.8))
        .text_color(cx.theme().muted_foreground)
        .bg(cx.theme().secondary)
        .border_1()
        .border_color(cx.theme().border)
        .rounded(px(4.))
        .px_1()
        .py(px(1.))
        .child(label)
}
pub(super) fn skeleton(width: f32, height: f32, cx: &App) -> Div {
    div()
        .w(px(width))
        .h(px(height))
        .rounded(px(4.))
        .bg(cx.theme().secondary_hover)
}
pub(super) fn soft_transition(element: Div, id: &'static str, cx: &App) -> AnyElement {
    if cx.reduce_motion() {
        return element.into_any_element();
    }
    element
        .with_animation(
            id,
            Animation::new(cx.theme().motion.duration_fast),
            |element, progress| element.opacity(0.9 + progress * 0.1),
        )
        .into_any_element()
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

#[cfg(test)]
mod tests {
    use super::{
        BackdropStyle, Rgba, backdrop_color, sidebar_color, surface_color, text_colors, well_color,
    };

    #[test]
    fn compact_panel_icons_load_from_the_application_assets() {
        use gpui_kit::AssetSource;
        for icon in [
            "copy",
            "image",
            "check",
            "pencil",
            "ellipsis",
            "arrow-left",
            "chevron-up",
        ] {
            let path = format!("icons/{icon}.svg");
            let svg = super::Assets.load(&path).unwrap().unwrap();
            assert!(
                std::str::from_utf8(&svg).unwrap().contains("<svg"),
                "{path}"
            );
        }
    }

    #[test]
    fn light_theme_preserves_warm_paper_surfaces_and_ink() {
        let solid = BackdropStyle::Solid;
        assert_eq!(backdrop_color(false, solid), super::rgb(0xf0efec));
        assert_eq!(sidebar_color(false, solid), super::rgb(0xebe9e4));
        assert_eq!(well_color(false, solid), super::rgb(0xeceae4));
        assert_eq!(surface_color(false, solid), super::rgb(0xffffff));
        assert_eq!(
            text_colors(false),
            (super::rgb(0x18181b), super::rgb(0x57534e))
        );
        for surface in [
            backdrop_color(false, BackdropStyle::Solid),
            sidebar_color(false, BackdropStyle::Solid),
            well_color(false, BackdropStyle::Solid),
        ] {
            assert!(
                surface.r >= surface.g && surface.g > surface.b,
                "expected warm paper tone, got {:?}",
                surface
            );
        }
        let (_, muted) = text_colors(false);
        assert!(muted.r > muted.g && muted.g > muted.b);
    }

    #[test]
    fn night_reading_keeps_warm_paper_above_the_input_on_each_material() {
        let solid = BackdropStyle::Solid;
        assert_eq!(sidebar_color(true, solid), super::rgb(0x1c1b18));
        assert_eq!(backdrop_color(true, solid), super::rgb(0x24231f));
        assert_eq!(well_color(true, solid), super::rgb(0x1e1d1a));
        assert_eq!(surface_color(true, solid), super::rgb(0x312f2a));
        assert_eq!(
            text_colors(true),
            (super::rgb(0xf0e9dc), super::rgb(0xbeb6a8))
        );
        for dark in [false, true] {
            for material in [solid, BackdropStyle::Mica, BackdropStyle::Acrylic] {
                let well = well_color(dark, material);
                let paper = surface_color(dark, material);
                for desktop in [0., 1.] {
                    let mix = |channel: f32, alpha: f32| channel * alpha + desktop * (1. - alpha);
                    assert!(mix(paper.r, paper.a) > mix(well.r, well.a));
                    assert!(mix(paper.g, paper.a) > mix(well.g, well.a));
                    assert!(mix(paper.b, paper.a) > mix(well.b, well.a));
                }
            }
        }
    }

    #[test]
    fn material_opacity_separates_solid_mica_and_acrylic_while_keeping_cards_crisp() {
        for dark in [false, true] {
            let solid = backdrop_color(dark, BackdropStyle::Solid);
            let mica = backdrop_color(dark, BackdropStyle::Mica);
            let acrylic = backdrop_color(dark, BackdropStyle::Acrylic);
            assert_eq!(solid.a, 1.);
            assert!(
                (0.35..=0.60).contains(&mica.a),
                "dark={dark}, mica={}",
                mica.a
            );
            assert!(
                acrylic.a > mica.a && acrylic.a <= 0.70,
                "dark={dark}, acrylic={}",
                acrylic.a
            );
            assert!(sidebar_color(dark, BackdropStyle::Mica).a < 0.25);
            assert!(sidebar_color(dark, BackdropStyle::Acrylic).a < 0.25);
            assert!(surface_color(dark, BackdropStyle::Mica).a >= 0.85);
            assert!(surface_color(dark, BackdropStyle::Acrylic).a >= 0.85);
        }
    }

    #[test]
    fn dictionary_badges_keep_distinct_colors_and_group_grammar_details() {
        for dark in [false, true] {
            let ink = |tag| super::pos_ink(tag, dark);
            let tags = ["n.", "v.", "adj.", "adv.", "prep.", "int."];
            for (index, tag) in tags.iter().enumerate() {
                let color = ink(tag);
                let chroma = color.r.max(color.g).max(color.b) - color.r.min(color.g).min(color.b);
                assert!(chroma >= 0.3, "dark={dark}, tag={tag}, chroma={chroma}");
                let hue = super::Hsla::from(color).h;
                for other in &tags[..index] {
                    let gap = (hue - super::Hsla::from(ink(other)).h).abs();
                    let degrees = gap.min(1. - gap) * 360.;
                    assert!(degrees >= 15., "dark={dark}, {tag}/{other}: {degrees}°");
                }
            }
            for tag in ["pl.", "可数", "不可数", "可/不可数"] {
                assert_eq!(ink(tag), ink("n."));
            }
            for tag in ["vt.", "vi.", "vt.&vi.", "aux.", "系动"] {
                assert_eq!(ink(tag), ink("v."));
            }
            assert_eq!(ink("a."), ink("adj."));
            assert_eq!(ink("ad."), ink("adv."));
            assert_eq!(ink("[医]"), ink("[计]"));
        }
    }

    #[test]
    fn primary_and_secondary_text_meet_aa_on_solid_and_frosted_surfaces() {
        fn luminance(color: Rgba) -> f32 {
            let linear = |channel: f32| {
                if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
        }
        fn check_contrast(dark: bool, bg: Rgba, behind: f32) {
            let blend = |channel: f32| channel * bg.a + behind * (1. - bg.a);
            let base = Rgba {
                r: blend(bg.r),
                g: blend(bg.g),
                b: blend(bg.b),
                a: 1.,
            };
            let background = luminance(base);
            let focus = luminance(super::focus_color(dark));
            let ratio = (focus.max(background) + 0.05) / (focus.min(background) + 0.05);
            assert!(ratio >= 3., "dark={dark}, focus contrast={ratio}");
            let (primary, secondary) = text_colors(dark);
            for color in [primary, secondary] {
                let text = luminance(color);
                let ratio = (text.max(background) + 0.05) / (text.min(background) + 0.05);
                assert!(ratio >= 4.5, "dark={dark}, contrast={ratio}");
            }
            let opacity = super::POS_BADGE_OPACITY;
            for pos in ["n.", "v.", "adj.", "adv.", "prep.", "int.", "[医]"] {
                let ink = super::pos_ink(pos, dark);
                let badge = luminance(Rgba {
                    r: (1. - opacity) * base.r + opacity * ink.r,
                    g: (1. - opacity) * base.g + opacity * ink.g,
                    b: (1. - opacity) * base.b + opacity * ink.b,
                    a: 1.,
                });
                let text = luminance(ink);
                let ratio = (text.max(badge) + 0.05) / (text.min(badge) + 0.05);
                assert!(ratio >= 4.5, "dark={dark}, pos={pos}, contrast={ratio}");
            }
        }
        for dark in [false, true] {
            let worst_case_desktop = if dark { 1. } else { 0. };
            for material in [
                BackdropStyle::Solid,
                BackdropStyle::Mica,
                BackdropStyle::Acrylic,
            ] {
                check_contrast(dark, well_color(dark, material), worst_case_desktop);
            }
            // Solid window canvas must pass AA directly.
            check_contrast(
                dark,
                backdrop_color(dark, BackdropStyle::Solid),
                worst_case_desktop,
            );
            // Content cards (popover) must pass AA even over worst-case opposite desktop.
            check_contrast(
                dark,
                surface_color(dark, BackdropStyle::Mica),
                worst_case_desktop,
            );
            check_contrast(
                dark,
                surface_color(dark, BackdropStyle::Acrylic),
                worst_case_desktop,
            );
            // Translucent window chrome sits over Win11's own dark/light DWM luminosity tint.
            let win11_dwm_tint = if dark { 0.16 } else { 0.94 };
            check_contrast(
                dark,
                backdrop_color(dark, BackdropStyle::Mica),
                win11_dwm_tint,
            );
            check_contrast(
                dark,
                backdrop_color(dark, BackdropStyle::Acrylic),
                win11_dwm_tint,
            );
        }
    }
}
