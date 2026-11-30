//! Glosyn 2.0 ("Quiet Precision") design tokens and egui style setup.

use std::sync::{Arc, OnceLock};

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
};

use crate::translate::Service;

#[derive(Clone, Copy)]
pub struct Palette {
    pub panel: Color32,
    pub sidebar: Color32,
    pub card: Color32,
    pub composer: Color32,
    pub control: Color32,
    pub pill: Color32,
    pub hover: Color32,
    pub fg: Color32,
    pub muted: Color32,
    pub clear: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent_soft: Color32,
    pub accent_border: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub top_edge: Color32,
    pub shadow: Color32,
    pub green: Color32,
    pub green_soft: Color32,
    pub amber: Color32,
    pub red: Color32,
    pub toggle_off: Color32,
    pub kbd_bg: Color32,
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        // Obsidian Ink (曜石暗)
        Palette {
            panel: Color32::from_rgba_unmultiplied(19, 20, 23, 250),
            sidebar: Color32::from_rgba_unmultiplied(14, 15, 18, 252),
            card: Color32::from_rgb(27, 29, 34),
            composer: Color32::from_rgb(13, 14, 17),
            control: Color32::from_rgba_unmultiplied(255, 255, 255, 14),
            pill: Color32::from_rgba_unmultiplied(255, 255, 255, 18),
            hover: Color32::from_rgba_unmultiplied(255, 255, 255, 28),
            fg: Color32::from_rgb(242, 243, 246),
            muted: Color32::from_rgb(147, 152, 166),
            clear: Color32::from_rgb(96, 102, 117),
            accent: Color32::from_rgb(76, 154, 255),
            accent_text: Color32::from_rgb(124, 181, 255),
            accent_soft: Color32::from_rgba_unmultiplied(76, 154, 255, 36),
            accent_border: Color32::from_rgba_unmultiplied(76, 154, 255, 92),
            border: Color32::from_rgba_unmultiplied(255, 255, 255, 22),
            border_strong: Color32::from_rgba_unmultiplied(255, 255, 255, 38),
            top_edge: Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            shadow: Color32::from_rgba_unmultiplied(0, 0, 0, 120),
            green: Color32::from_rgb(52, 211, 153),
            green_soft: Color32::from_rgba_unmultiplied(52, 211, 153, 36),
            amber: Color32::from_rgb(245, 158, 11),
            red: Color32::from_rgb(248, 113, 113),
            toggle_off: Color32::from_rgba_unmultiplied(255, 255, 255, 40),
            kbd_bg: Color32::from_rgb(22, 24, 29),
        }
    } else {
        // Warm Paper (宣纸白)
        Palette {
            panel: Color32::from_rgba_unmultiplied(246, 245, 242, 252),
            sidebar: Color32::from_rgba_unmultiplied(238, 236, 231, 252),
            card: Color32::from_rgb(255, 255, 255),
            composer: Color32::from_rgb(236, 234, 228),
            control: Color32::from_rgba_unmultiplied(24, 24, 27, 13),
            pill: Color32::from_rgba_unmultiplied(24, 24, 27, 16),
            hover: Color32::from_rgba_unmultiplied(24, 24, 27, 25),
            fg: Color32::from_rgb(24, 24, 27),
            muted: Color32::from_rgb(87, 83, 78),
            clear: Color32::from_rgb(154, 149, 142),
            accent: Color32::from_rgb(37, 99, 235),
            accent_text: Color32::from_rgb(29, 78, 216),
            accent_soft: Color32::from_rgba_unmultiplied(37, 99, 235, 26),
            accent_border: Color32::from_rgba_unmultiplied(37, 99, 235, 78),
            border: Color32::from_rgba_unmultiplied(28, 25, 23, 24),
            border_strong: Color32::from_rgba_unmultiplied(28, 25, 23, 42),
            top_edge: Color32::from_rgba_unmultiplied(255, 255, 255, 235),
            shadow: Color32::from_rgba_unmultiplied(24, 24, 27, 40),
            green: Color32::from_rgb(5, 150, 105),
            green_soft: Color32::from_rgba_unmultiplied(5, 150, 105, 28),
            amber: Color32::from_rgb(217, 119, 6),
            red: Color32::from_rgb(220, 38, 38),
            toggle_off: Color32::from_rgba_unmultiplied(24, 24, 27, 40),
            kbd_bg: Color32::from_rgb(243, 242, 238),
        }
    }
}

/// Restrained identity dot color per translation provider.
pub fn service_color(service: Service) -> Color32 {
    match service {
        Service::IndexTranslate => Color32::from_rgb(251, 114, 153),
        Service::YoudaoWeb | Service::Youdao => Color32::from_rgb(239, 68, 68),
        Service::Dictionary => Color32::from_rgb(245, 158, 11),
        Service::SavedResult => Color32::GRAY,
        Service::OpenAI | Service::Custom(_) => Color32::from_rgb(16, 185, 129),
        Service::DeepL => Color32::from_rgb(99, 102, 241),
        Service::Google => Color32::from_rgb(59, 130, 246),
        Service::SiliconFlow => Color32::from_rgb(139, 92, 246),
        Service::Zhipu => Color32::from_rgb(6, 182, 212),
        Service::Baidu => Color32::from_rgb(37, 99, 235),
        Service::Volcengine => Color32::from_rgb(236, 72, 153),
        Service::Tencent => Color32::from_rgb(14, 165, 233),
        Service::Azure => Color32::from_rgb(2, 132, 199),
    }
}

fn load_first(candidates: &[&str]) -> Option<Vec<u8>> {
    candidates.iter().find_map(|p| std::fs::read(p).ok())
}

fn cached_fonts() -> &'static FontDefinitions {
    static FONTS: OnceLock<FontDefinitions> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut fonts = FontDefinitions::default();

        if let Some(bytes) = load_first(&[
            r"C:\Windows\Fonts\SegUIVar.ttf",
            r"C:\Windows\Fonts\segoeui.ttf",
        ]) {
            fonts
                .font_data
                .insert("latin".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
                family.insert(0, "latin".to_owned());
            }
        }

        if let Some(bytes) = load_first(&[
            r"C:\Windows\Fonts\CascadiaMono.ttf",
            r"C:\Windows\Fonts\consola.ttf",
        ]) {
            fonts
                .font_data
                .insert("mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
                family.insert(0, "mono".to_owned());
            }
        }

        if let Some(bytes) = load_first(&[
            r"C:\Windows\Fonts\msyh.ttc",
            r"C:\Windows\Fonts\msyh.ttf",
            r"C:\Windows\Fonts\msyhbd.ttc",
            r"C:\Windows\Fonts\simhei.ttf",
        ]) {
            fonts
                .font_data
                .insert("cjk".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
                let idx = usize::from(family.first().is_some_and(|n| n == "latin"));
                family.insert(idx, "cjk".to_owned());
            }
            if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
                family.push("cjk".to_owned());
            }
        }

        fonts
    })
}

#[cfg(test)]
pub fn install(ctx: &egui::Context, dark: bool) {
    install_scaled(ctx, dark, 1.0);
}

pub fn clamp_scale(ui_scale: f32) -> f32 {
    if ui_scale.is_finite() {
        ui_scale.clamp(0.85, 1.35)
    } else {
        1.0
    }
}

/// Active user font/UI scale stored in `ctx` (defaults to `1.0`).
pub fn ui_scale(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(egui::Id::new("glosyn-ui-scale")))
        .unwrap_or(1.0)
}

/// Scale a base typographic size by the active `ui_scale`, snapped to 0.5pt.
pub fn sz(ctx: &egui::Context, base: f32) -> f32 {
    (base * ui_scale(ctx) * 2.0).round() * 0.5
}

pub fn install_scaled(ctx: &egui::Context, dark: bool, raw_scale: f32) {
    let fonts_id = egui::Id::new("glosyn-fonts-installed");
    let already_installed = ctx.data(|d| d.get_temp::<bool>(fonts_id)).unwrap_or(false);
    if !already_installed {
        ctx.set_fonts(cached_fonts().clone());
        ctx.data_mut(|d| d.insert_temp(fonts_id, true));
    }
    let scale = clamp_scale(raw_scale);
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("glosyn-ui-scale"), scale));
    let p = palette(dark);
    let mut style = (*ctx.style()).clone();
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.override_text_color = Some(p.fg);
    visuals.panel_fill = p.panel;
    visuals.window_fill = p.card;
    visuals.extreme_bg_color = p.composer;
    visuals.faint_bg_color = p.control;
    visuals.hyperlink_color = p.accent_text;
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.window_stroke = Stroke::new(1.0_f32, p.border_strong);
    visuals.menu_corner_radius = CornerRadius::same(9);
    visuals.selection.bg_fill = p.accent.gamma_multiply(0.30);
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);

    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
    ] {
        widget.bg_fill = p.control;
        widget.weak_bg_fill = p.control;
        widget.bg_stroke = Stroke::new(1.0_f32, p.border);
        widget.fg_stroke = Stroke::new(1.0_f32, p.fg);
        widget.corner_radius = CornerRadius::same(8);
    }
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.hovered.bg_fill = p.hover;
    visuals.widgets.hovered.weak_bg_fill = p.hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_strong);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.fg);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.bg_fill = p.accent_soft;
    visuals.widgets.active.weak_bg_fill = p.accent_soft;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent_border);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.fg);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.open.bg_fill = p.hover;
    visuals.widgets.open.weak_bg_fill = p.hover;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, p.border_strong);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, p.fg);
    visuals.widgets.open.corner_radius = CornerRadius::same(8);

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2((10.0 * scale).round(), (5.0 * scale).round());
    style.spacing.interact_size.y = (28.0 * scale).round();
    style.spacing.scroll.bar_width = 5.0;
    style.spacing.scroll.floating = true;
    style.text_styles = [
        (
            TextStyle::Heading,
            FontId::new((18.0 * scale * 2.0).round() * 0.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Body,
            FontId::new((14.0 * scale * 2.0).round() * 0.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new((13.0 * scale * 2.0).round() * 0.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Small,
            FontId::new((11.5 * scale * 2.0).round() * 0.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new((12.0 * scale * 2.0).round() * 0.5, FontFamily::Monospace),
        ),
    ]
    .into();
    ctx.set_style(style);
}
