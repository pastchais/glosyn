use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::diagnostics::{self, Category};
use crate::platform::TrayMenuState;
use crate::updater::UpdateState;

pub(crate) struct Tray {
    icon: TrayIcon,
    dark: bool,
    marked: bool,
    tooltip: String,
}

impl Tray {
    pub fn new(errors: &[String], dark: bool) -> Option<Self> {
        let tooltip = tooltip(None, false, errors.first().map(String::as_str));
        let icon = TrayIconBuilder::new()
            .with_tooltip(&tooltip)
            .with_icon(load_icon(dark, false)?)
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        Some(Self {
            icon,
            dark,
            marked: false,
            tooltip,
        })
    }

    pub fn sync(&mut self, dark: bool, menu: &TrayMenuState, state: &UpdateState) {
        let action = update_action(menu, state);
        let marked = action.is_some();
        if self.dark != dark || self.marked != marked {
            if let Some(icon) = load_icon(dark, marked)
                && self.icon.set_icon(Some(icon)).is_ok()
            {
                self.dark = dark;
                self.marked = marked;
            } else {
                diagnostics::warn(Category::System, "tray_icon_failed", serde_json::json!({}));
            }
        }
        let next = tooltip(action, menu.selection_paused, menu.warning.as_deref());
        if self.tooltip != next {
            if let Err(error) = self.icon.set_tooltip(Some(&next)) {
                diagnostics::warn(
                    Category::System,
                    "tray_tooltip_failed",
                    serde_json::json!({"error": error.to_string()}),
                );
            } else {
                self.tooltip = next;
            }
        }
    }
}

fn update_action<'a>(menu: &'a TrayMenuState, state: &UpdateState) -> Option<&'a str> {
    if menu.local_only || state.is_busy() || state.available_info().is_none() {
        return None;
    }
    menu.update_label.as_deref()
}

fn tooltip(update: Option<&str>, paused: bool, error: Option<&str>) -> String {
    let mut text = format!("Glosyn v{} — 桌面翻译", env!("CARGO_PKG_VERSION"));
    if let Some(label) = update {
        text.push_str("\n右键 · ");
        text.push_str(label);
    }
    if paused {
        text.push_str("\n自动划词已暂停");
    }
    if let Some(error) = error {
        text.push('\n');
        text.push_str(error);
    }
    text
}

fn load_icon(dark: bool, marked: bool) -> Option<Icon> {
    let bytes: &[u8] = if dark {
        include_bytes!("../../assets/tray-dark.png")
    } else {
        include_bytes!("../../assets/tray-light.png")
    };
    let mut image = image::load_from_memory(bytes)
        .ok()?
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    if marked {
        let border = if dark {
            [37, 33, 30, 255]
        } else {
            [255, 249, 237, 255]
        };
        for top in 0..=12_u32 {
            for left in 19..=31_u32 {
                let distance = left.abs_diff(25).pow(2) + top.abs_diff(6).pow(2);
                let color = match distance {
                    0..=20 => [238, 119, 46, 255],
                    21..=36 => border,
                    _ => continue,
                };
                image.put_pixel(left, top, image::Rgba(color));
            }
        }
    }
    Icon::from_rgba(image.into_raw(), 32, 32).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_marks_only_actionable_updates_outside_local_mode() {
        let state = crate::app::workflow_tests::ready_update_for_test();
        let mut menu = TrayMenuState {
            update_label: crate::app::tray_update_label(&state),
            ..Default::default()
        };
        let message = tooltip(update_action(&menu, &state), true, Some("热键冲突"));
        assert!(message.contains("v99.0.0 已就绪"));
        assert!(message.contains("暂停") && message.contains("热键冲突"));
        assert!(update_action(&menu, &UpdateState::Checking).is_none());
        menu.local_only = true;
        assert!(update_action(&menu, &state).is_none());
        for dark in [false, true] {
            assert!(load_icon(dark, true).is_some());
            assert!(load_icon(dark, false).is_some());
        }
    }
}
