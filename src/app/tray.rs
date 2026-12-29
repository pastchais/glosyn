use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::diagnostics::{self, Category};
use crate::platform::TrayMenuState;

pub(crate) struct Tray {
    icon: TrayIcon,
    dark: bool,
    marked: bool,
    tooltip: String,
}

impl Tray {
    pub fn new(menu: &TrayMenuState, dark: bool) -> Option<Self> {
        let tooltip = tooltip(menu);
        let marked = menu.update_action().is_some();
        let icon = TrayIconBuilder::new()
            .with_tooltip(&tooltip)
            .with_icon(load_icon(dark, marked)?)
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        Some(Self {
            icon,
            dark,
            marked,
            tooltip,
        })
    }

    pub fn sync(&mut self, dark: bool, menu: &TrayMenuState) {
        let marked = menu.update_action().is_some();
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
        let next = tooltip(menu);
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

fn tooltip(menu: &TrayMenuState) -> String {
    let mut text = format!("Glosyn v{} · 左键开合翻译面板", env!("CARGO_PKG_VERSION"));
    if !menu.panel_hotkey.is_empty() {
        text.push_str(&format!("（{}）", menu.panel_hotkey));
    }
    if menu.local_only {
        text.push_str("\n本次仅本机");
    } else if let Some(label) = menu.update_action() {
        text.push_str("\n右键 · ");
        text.push_str(label);
    } else if let Some(progress) = &menu.update_label {
        text.push('\n');
        text.push_str(progress);
    }
    if menu.selection_paused {
        text.push_str("\n自动划词已暂停");
    }
    if let Some(error) = &menu.warning {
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
        let mut menu = crate::app::build_tray_menu_state(
            None,
            &["热键冲突".into()],
            &state,
            true,
            false,
            false,
        );
        menu.panel_hotkey = "Ctrl+Alt+A".into();
        let message = tooltip(&menu);
        assert!(message.contains("左键") && message.contains("Ctrl+Alt+A"));
        assert!(message.contains("右键 · 新版本 v99.0.0 已就绪"));
        assert!(message.contains("暂停") && message.contains("热键冲突"));
        menu.local_only = true;
        assert!(menu.update_action().is_none());
        assert!(!tooltip(&menu).contains("v99.0.0"));
        let busy = crate::app::build_tray_menu_state(
            None,
            &[],
            &crate::updater::UpdateState::Checking,
            false,
            false,
            false,
        );
        assert!(busy.update_action().is_none());
        assert!(tooltip(&busy).contains("正在检查更新"));
        assert!(!tooltip(&busy).contains("右键"));
        for dark in [false, true] {
            assert!(load_icon(dark, true).is_some());
            assert!(load_icon(dark, false).is_some());
        }
    }
}
