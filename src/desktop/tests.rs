use super::{Wake, application, drive};
use crate::{
    app::{GlosynApp, Mode, SettingsTab},
    platform,
    selection::replacement::tests::TestEditor,
    translate::Service,
};
use gpui_kit::EntityInputHandler;
use gpui_kit::{AppContext, AsyncApp, Entity, Keystroke};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM},
    UI::WindowsAndMessaging::{
        HTCAPTION, SendMessageW, SetCursorPos, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_NCHITTEST,
    },
};

// Native tests share the process-wide main window and desktop focus.
static DESKTOP: Mutex<()> = Mutex::new(());

#[test]
fn warm_window_grace_expires_at_the_configured_boundary() {
    let hidden_since = Instant::now();
    assert!(!super::warm_window_expired(
        hidden_since,
        hidden_since + Duration::from_secs(59),
        Duration::from_secs(60),
    ));
    assert!(super::warm_window_expired(
        hidden_since,
        hidden_since + Duration::from_secs(60),
        Duration::from_secs(60),
    ));
    assert!(super::warm_window_expired(
        hidden_since,
        hidden_since,
        Duration::ZERO,
    ));
}

fn mouse_message(msg: u32, buttons: usize, x: i32, y: i32) {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::PostMessageW,
    };
    let hwnd = HWND(platform::main_window() as *mut _);
    unsafe {
        PostMessageW(
            Some(hwnd),
            msg,
            WPARAM(buttons),
            LPARAM(((y << 16) | x) as isize),
        )
        .unwrap();
    }
}

fn client_point(x: f32, y: f32) -> (i32, i32) {
    let (l, t, _, _) = platform::window_rect(platform::main_window()).unwrap();
    let scale = crate::screen::monitor_at_point(l, t).unwrap().scale;
    ((x * scale).round() as i32, (y * scale).round() as i32)
}

fn pointer(msg: u32, buttons: usize, x: f32, y: f32) {
    let (x, y) = client_point(x, y);
    mouse_message(msg, buttons, x, y);
}

fn click(x: f32, y: f32) {
    pointer(WM_MOUSEMOVE, 0, x, y);
    pointer(WM_LBUTTONDOWN, 1, x, y);
    pointer(WM_LBUTTONUP, 0, x, y);
}

fn press(key: &'static str, cx: &mut AsyncApp) {
    cx.update(|cx| {
        cx.windows()[0]
            .update(cx, |_, w, cx| {
                w.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
            })
            .unwrap();
    });
}

fn activate_panel_action(label: &str, cx: &mut AsyncApp) {
    enable_accessibility(platform::main_window());
    cx.update(|app| {
        app.windows()[0]
            .update(app, |_, window, app| activate_action(label, window, app))
            .unwrap();
    });
}

fn choose_menu_item(label: &str, cx: &mut AsyncApp) {
    cx.update(|app| {
        app.windows()[0]
            .update(app, |_, window, app| {
                for step in 1.. {
                    press_hidden_key("down", window, app);
                    let tree: serde_json::Value =
                        serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
                    let mut items = tree["nodes"]
                        .as_object()
                        .unwrap()
                        .values()
                        .map(|node| &node["aria"])
                        .filter(|item| item["role"] == "MenuItem");
                    let count = items.clone().count();
                    if items.any(|item| item["selected"] == true && item["label"] == label) {
                        press_hidden_key("enter", window, app);
                        return;
                    }
                    assert!(step < count, "menu item not selectable: {label}");
                }
            })
            .unwrap();
    });
}

fn wheel(x: f32, y: f32, notches: i16) {
    let (l, t, _, _) = platform::window_rect(platform::main_window()).unwrap();
    let (x, y) = client_point(x, y);
    mouse_message(
        windows::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL,
        ((notches * 120) as u16 as usize) << 16,
        l + x,
        t + y,
    );
}

async fn check_glossary_scroll(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    activate_panel_action("开发者与进阶", cx);
    check_window(model, Mode::Settings, "settings-developer", cx).await;
    let (editor, page) = read_panel(cx, crate::ui::Panel::glossary_controls);
    if page.max_offset().y > gpui_kit::px(0.) {
        wheel(550., 280., -70);
        wait_for(cx, "scroll to glossary", |_| {
            page.offset().y == -page.max_offset().y
        })
        .await;
    }
    check_window(model, Mode::Settings, "glossary-example", cx).await;
    let short = editor.read_with(cx, |v, _| v.input_bounds());
    let terms = (0..30)
        .map(|i| format!("{i} {} = 术语", "some word ".repeat(10)))
        .collect::<Vec<_>>()
        .join("\n");
    model.update(cx, |m, _| {
        m.settings_ui.as_mut().unwrap().draft.glossary = terms;
        m.request_ui_refresh();
    });
    wait_for(cx, "glossary grows for wrapped entries", |cx| {
        editor.read(cx).input_bounds().size.height > short.size.height
    })
    .await;
    // SetValue leaves the caret at the end. Scroll the editor independently of its page.
    let bounds = editor.read_with(cx, |v, _| v.input_bounds());
    let point = bounds.center();
    let offset = editor.read_with(cx, |v, _| v.scroll_offset().y);
    let page_before = page.offset().y;
    wheel(
        point.x.into(),
        point.y.into(),
        if offset < gpui_kit::px(-10.) { 4 } else { -4 },
    );
    wait_for(cx, "wheel scrolls the glossary editor", |cx| {
        editor.read(cx).scroll_offset().y != offset
    })
    .await;
    assert_eq!(page.offset().y, page_before);
    check_window(model, Mode::Settings, "glossary-overflow", cx).await;
    model.update(cx, |m, _| {
        m.settings_ui.as_mut().unwrap().draft.glossary.clear();
        m.request_ui_refresh();
    });
}

async fn check_composition(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    let win = cx.update(|cx| cx.windows()[0]);
    let editor = win
        .update(cx, |_, w, cx| {
            let root = w.root::<gpui_kit::base::Root>().flatten().unwrap();
            let panel = root
                .read(cx)
                .view()
                .clone()
                .downcast::<crate::ui::Panel>()
                .unwrap();
            panel.read(cx).composer_for_test()
        })
        .unwrap();
    for key in ["escape", "enter"] {
        model.update(cx, |m, _| {
            m.bubble.dirty = true;
            m.bubble.last_edit = Some(Instant::now());
        });
        win.update(cx, |_, w, cx| {
            editor.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(Some(0..5), "pinyin", None, w, cx)
            });
            model.update(cx, |_, cx| cx.notify());
        })
        .unwrap();
        assert_eq!(
            editor.read_with(cx, |input, _| input.value().to_string()),
            "pinyin"
        );
        assert_eq!(model.read_with(cx, |m, _| m.bubble.source.clone()), "hello");
        model.update(cx, |m, _| {
            assert!(m.bubble.composing);
            m.bubble.last_edit = Some(Instant::now() - Duration::from_secs(1));
            m.drain_events();
            assert!(m.bubble.cards.is_empty());
        });
        press(key, cx);
        model.read_with(cx, |m, _| {
            assert_eq!(m.mode, Mode::Bubble);
            assert!(m.bubble.cards.is_empty());
        });
        win.update(cx, |_, w, cx| {
            editor.update(cx, |input, cx| {
                let len = input.value().encode_utf16().count();
                input.replace_text_in_range(Some(0..len), "hello", w, cx);
            });
        })
        .unwrap();
    }
    win.update(cx, |_, w, cx| {
        editor.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(Some(0..5), "nihao", None, w, cx);
            input.replace_text_in_range(None, "你好", w, cx);
        });
    })
    .unwrap();
    assert_eq!(model.read_with(cx, |m, _| m.bubble.source.clone()), "你好");

    model.update(cx, |m, _| {
        m.update_state = crate::updater::UpdateState::Installing
    });
    win.update(cx, |_, w, cx| {
        editor.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..2), "blocked edit", w, cx);
        });
    })
    .unwrap();
    wait_for(cx, "blocked edit restores the displayed source", |cx| {
        model.read(cx).notice.as_ref().is_some_and(|n| n.error)
            && model.read(cx).bubble.source == "你好"
            && editor.read(cx).value().as_ref() == "你好"
    })
    .await;
    model.update(cx, |m, _| {
        m.update_state = crate::updater::UpdateState::Idle
    });
    win.update(cx, |_, w, cx| {
        editor.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..2), "hello", w, cx);
        });
    })
    .unwrap();
    wait_for(cx, "editing resumes after the operation", |cx| {
        model.read(cx).bubble.source == "hello" && model.read(cx).notice.is_none()
    })
    .await;
}

async fn check_history_scroll(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    model.update(cx, |m, _| {
        std::sync::Arc::make_mut(&mut m.history).entries = (0..200)
            .map(|i| crate::history::HistoryEntry {
                source: format!("entry {i}"),
                translation: format!("{} needle-{i:03}", "x".repeat(32 * 1024)),
                ..Default::default()
            })
            .map(std::sync::Arc::new)
            .collect();
        m.bubble.show_history = true;
        m.request_ui_refresh();
    });
    check_window(model, Mode::Bubble, "history-list", cx).await;
    let list = cx.update(|cx| {
        cx.windows()[0]
            .update(cx, |_, w, cx| {
                let root = w.root::<gpui_kit::base::Root>().flatten().unwrap();
                let panel = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<crate::ui::Panel>()
                    .unwrap();
                panel.read(cx).history_scroll()
            })
            .unwrap()
    });
    let bounds = list.bounds();
    let x = f32::from(bounds.left()) + 38.;
    let y = f32::from(bounds.top()) + 16.;
    assert!(list.max_offset().y > gpui_kit::px(8000.));
    wheel(x, y, -10);
    wait_for(cx, "scroll history rows", |_| {
        list.offset().y < gpui_kit::px(-100.)
    })
    .await;
    model.update(cx, |m, _| {
        m.bubble.history_query = "NEEDLE-199".into();
        m.request_ui_refresh();
    });
    wait_for(cx, "filter long translations and reset scroll", |_| {
        list.max_offset().y == gpui_kit::px(0.) && list.offset().y == gpui_kit::px(0.)
    })
    .await;
    let bounds = list.bounds();
    click(
        f32::from(bounds.left()) + 38.,
        f32::from(bounds.top()) + 16.,
    );
    wait_for(cx, "open the full filtered record", |cx| {
        let m = model.read(cx);
        !m.bubble.show_history
            && m.bubble.source == "entry 199"
            && m.bubble.cards[0].text.ends_with("needle-199")
    })
    .await;
    model.update(cx, |m, _| {
        m.clear_bubble();
        m.bubble.history_query.clear();
        m.history = Default::default();
        m.request_ui_refresh();
    });
    check_window(model, Mode::Bubble, "history-closed", cx).await;
}

fn mini_bar_pixels(hwnd: isize) -> image::RgbaImage {
    let (l, t, r, _) = platform::window_rect(hwnd).unwrap();
    let mon = xcap::Monitor::from_point(l, t).unwrap();
    let (width, y) = client_point(60., 8.);
    let x = (l + (r - l - width) / 2 - mon.x().unwrap()) as u32;
    mon.capture_region(x, (t + y - mon.y().unwrap()) as u32, width as u32, 1)
        .unwrap()
}

fn drag_highlight(cx: &mut AsyncApp) -> [u8; 3] {
    use gpui_kit::component::ActiveTheme;
    cx.update(|app| {
        let color = app.theme().accent_foreground.to_rgb();
        [color.r, color.g, color.b].map(|channel| (channel * 255.).round() as u8)
    })
}

fn highlight_width(image: &image::RgbaImage, row: u32, color: [u8; 3]) -> usize {
    image
        .rows()
        .nth(row as usize)
        .unwrap()
        .filter(|pixel| (0..3).all(|channel| pixel[channel].abs_diff(color[channel]) <= 4))
        .count()
}

async fn check_title_drag(x: f32, y: f32, check_bar: bool, cx: &mut AsyncApp) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
        SendInput,
    };
    use windows::Win32::UI::WindowsAndMessaging::WM_NCMOUSELEAVE;
    let hwnd = platform::main_window();
    let (left, top, right, bottom) = platform::window_rect(hwnd).unwrap();
    let mon = crate::screen::monitor_at_point(left, top).unwrap();
    let dx = if right + 30 < mon.work_x + mon.work_width as i32 {
        30
    } else {
        -30
    };
    let dy = if bottom + 20 < mon.work_y + mon.work_height as i32 {
        20
    } else {
        -20
    };
    let original = crate::screen::cursor_position().unwrap();
    let (x, y) = client_point(x, y);
    let (x, y) = (left + x, top + y);
    unsafe { SetCursorPos(x, y).unwrap() };
    cx.background_executor()
        .timer(Duration::from_millis(120))
        .await;
    let hit = unsafe {
        SendMessageW(
            HWND(hwnd as *mut _),
            WM_NCHITTEST,
            None,
            Some(LPARAM(((y << 16) | (x & 0xffff)) as isize)),
        )
    };
    assert_eq!(hit.0, HTCAPTION as isize, "title drag at {x},{y}");
    if check_bar {
        let expect_highlight = y - top < client_point(0., 16.).1;
        let color = drag_highlight(cx);
        wait_for(cx, "painted drag indicator before the press", |_| {
            (highlight_width(&mini_bar_pixels(hwnd), 0, color) > 0) == expect_highlight
        })
        .await;
    }
    let bar_before = check_bar.then(|| mini_bar_pixels(hwnd));
    // The OS move loop owns the UI thread until the mouse button is released.
    let bar_during = cx
        .background_executor()
        .spawn(async move {
            let button = |flags| unsafe {
                SendInput(
                    &[INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dwFlags: flags,
                                ..Default::default()
                            },
                        },
                    }],
                    std::mem::size_of::<INPUT>() as i32,
                )
            };
            assert_eq!(button(MOUSEEVENTF_LEFTDOWN), 1);
            std::thread::sleep(Duration::from_millis(90));
            unsafe { SetCursorPos(x + dx / 2, y + dy / 2).unwrap() };
            std::thread::sleep(Duration::from_millis(70));
            unsafe { SetCursorPos(x + dx, y + dy).unwrap() };
            std::thread::sleep(Duration::from_millis(70));
            if check_bar {
                // Windows can deliver a caption-leave during native mouse capture.
                mouse_message(WM_NCMOUSELEAVE, 0, 0, 0);
                std::thread::sleep(Duration::from_millis(150));
            }
            let moving = platform::window_is_moving(hwnd);
            let pixels = check_bar.then(|| mini_bar_pixels(hwnd));
            assert_eq!(button(MOUSEEVENTF_LEFTUP), 1);
            (pixels, moving)
        })
        .await;
    wait_for(cx, "native title drag finished moving the window", |_| {
        !platform::window_is_moving(hwnd)
            && platform::window_rect(hwnd).is_some_and(|(l, t, r, b)| {
                (l - left).abs() >= 10
                    && (t - top).abs() >= 5
                    && r - l == right - left
                    && b - t == bottom - top
            })
    })
    .await;
    unsafe { SetCursorPos(original.0, original.1).unwrap() };
    if let (Some(before), (Some(during), moving)) = (bar_before, bar_during) {
        let colors = |row: &image::RgbaImage| {
            let mut counts = std::collections::BTreeMap::new();
            for p in row.pixels() {
                *counts.entry([p[0], p[1], p[2]]).or_insert(0) += 1;
            }
            counts
        };
        assert!(
            before == during,
            "native drag at relative y {} changed the indicator, moving {moving}, before {:?}, during {:?}",
            y - top,
            colors(&before),
            colors(&during)
        );
    }
}

fn read_panel<T>(cx: &mut AsyncApp, read: impl FnOnce(&crate::ui::Panel) -> T) -> T {
    cx.update(|cx| {
        cx.windows()[0]
            .update(cx, |_, w, cx| {
                let root = w.root::<gpui_kit::base::Root>().flatten().unwrap();
                let panel = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<crate::ui::Panel>()
                    .unwrap();
                read(panel.read(cx))
            })
            .unwrap()
    })
}

fn services_scroll(cx: &mut AsyncApp) -> gpui_kit::ScrollHandle {
    read_panel(cx, |panel| {
        panel.settings_scroll_handle(SettingsTab::Services)
    })
}

async fn check_service_reordering(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    let order = |state: &GlosynApp| {
        state
            .settings_ui
            .as_ref()
            .unwrap()
            .draft
            .services
            .active()
            .collect::<Vec<_>>()
    };
    let before = model.read_with(cx, |m, _| order(m));
    assert_eq!(before.len(), 2);
    for (start_y, end_y, expected, screen) in [
        (246., 315., [&before[1], &before[0]], "settings-drag-down"),
        (305., 236., [&before[0], &before[1]], "settings-drag-up"),
    ] {
        pointer(WM_MOUSEMOVE, 0, 246., start_y);
        pointer(WM_LBUTTONDOWN, 1, 246., start_y);
        pointer(WM_MOUSEMOVE, 1, 246., start_y + 7.);
        wait_for(cx, "service drag started", |cx| cx.has_active_drag()).await;
        pointer(WM_MOUSEMOVE, 1, 350., end_y);
        cx.background_executor()
            .timer(Duration::from_millis(90))
            .await;
        pointer(WM_LBUTTONUP, 0, 350., end_y);
        wait_for(cx, "service moved across adjacent item", |cx| {
            !cx.has_active_drag() && order(model.read(cx)).iter().eq(expected)
        })
        .await;
        check_window(model, Mode::Settings, screen, cx).await;
    }
    assert_eq!(model.read_with(cx, |state, _| order(state)), before);
}

async fn check_library_drag_scroll(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    let available = |state: &GlosynApp| {
        let list = &state.settings_ui.as_ref().unwrap().draft.services;
        list.order
            .iter()
            .filter(|id| !list.enabled.contains(id))
            .cloned()
            .collect::<Vec<_>>()
    };
    let before = model.read_with(cx, |state, _| available(state));
    pointer(WM_MOUSEMOVE, 0, 246., 333.);
    pointer(WM_LBUTTONDOWN, 1, 246., 333.);
    pointer(WM_MOUSEMOVE, 1, 246., 342.);
    wait_for(cx, "drag across pages started", |cx| cx.has_active_drag()).await;
    let viewport = services_scroll(cx);
    let y = f32::from(viewport.bounds().bottom()) - 5.;
    let previous = crate::screen::cursor_position().unwrap();
    let (left, top, _, _) = platform::window_rect(platform::main_window()).unwrap();
    let (edge_x, edge_y) = client_point(350., y);
    // A window bounds change makes GPUI resample the actual cursor during the drag.
    unsafe { SetCursorPos(left + edge_x, top + edge_y).unwrap() };
    pointer(WM_MOUSEMOVE, 1, 350., y);
    wait_for(cx, "held drag scrolls to the last service", |_| {
        viewport.offset().y == -viewport.max_offset().y
    })
    .await;
    pointer(WM_MOUSEMOVE, 1, 350., y - 328.);
    pointer(WM_LBUTTONUP, 0, 350., y - 328.);
    unsafe { SetCursorPos(previous.0, previous.1).unwrap() };
    wait_for(cx, "service moved to the end", |cx| {
        available(model.read(cx)).last() == before.first()
    })
    .await;
}

async fn check_theme_preview(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    use crate::config::LoginMode;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DwmGetWindowAttribute,
    };
    let hwnd = platform::main_window();
    for (label, mode) in [
        ("静默驻留托盘", LoginMode::Tray),
        ("打开翻译面板", LoginMode::Panel),
    ] {
        activate_panel_action(label, cx);
        wait_for(cx, "login preference applies immediately", |cx| {
            model.read(cx).settings.login_mode == mode
        })
        .await;
        platform::check_autostart(mode).unwrap();
        check_window(
            model,
            Mode::Settings,
            &format!("settings-login-{mode:?}"),
            cx,
        )
        .await;
    }
    for (label, dark) in [("浅色", false), ("夜读", true)] {
        activate_panel_action(label, cx);
        wait_for(cx, "live color scheme", |cx| model.read(cx).dark == dark).await;
        assert_eq!(platform::main_window(), hwnd);
        assert_eq!(
            model.read_with(cx, |app, _| app.settings.login_mode),
            LoginMode::Panel
        );
        let mut color = 0u32;
        // Win10 does not expose the per-window border color attribute.
        if unsafe {
            DwmGetWindowAttribute(
                HWND(hwnd as *mut _),
                DWMWA_BORDER_COLOR,
                (&raw mut color).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        }
        .is_ok()
        {
            assert_eq!(color, DWMWA_COLOR_NONE);
        }
    }
    activate_panel_action("关闭", cx);
    wait_for(cx, "remove login preference", |cx| {
        model.read(cx).settings.login_mode == LoginMode::Off
    })
    .await;
    platform::check_autostart(LoginMode::Off).unwrap();
}

async fn check_settings_minimize(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, IsIconic, PostMessageW, SC_RESTORE, WM_SYSCOMMAND,
        WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    let hwnd = HWND(platform::main_window() as *mut _);
    let minimized = || unsafe { IsIconic(hwnd).as_bool() };
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    assert_ne!(ex_style & WS_EX_APPWINDOW.0, 0);
    assert_eq!(ex_style & (WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0, 0);
    let width = model.update(cx, |m, _| {
        let s = m.settings_ui.as_mut().unwrap();
        s.draft.glossary = "pending edit".into();
        s.recording = Some("panel".into());
        m.request_ui_refresh();
        super::dimensions(m).0
    });
    click(width - 48., 24.);
    wait_for(
        cx,
        "settings minimized and hotkey recording released",
        |cx| {
            minimized()
                && model
                    .read(cx)
                    .settings_ui
                    .as_ref()
                    .unwrap()
                    .recording
                    .is_none()
        },
    )
    .await;
    unsafe {
        PostMessageW(
            Some(hwnd),
            WM_SYSCOMMAND,
            WPARAM(SC_RESTORE as usize),
            LPARAM(0),
        )
    }
    .unwrap();
    wait_for(cx, "native settings restore", |_| !minimized()).await;
    check_window(model, Mode::Settings, "settings-restored", cx).await;
    click(width - 48., 24.);
    wait_for(cx, "minimize restored settings", |_| minimized()).await;
    model.update(cx, |m, _| m.open_settings());
    wait_for(cx, "settings restored from tray", |_| {
        !minimized() && platform::foreground_window() == hwnd.0 as isize
    })
    .await;
    model.read_with(cx, |m, _| {
        let s = m.settings_ui.as_ref().unwrap();
        assert_eq!(s.tab, SettingsTab::Hotkeys);
        assert_eq!(s.draft.glossary, "pending edit");
        assert!(s.has_unsaved_changes() && !s.confirm_discard);
    });
}

#[test]
#[ignore = "opens an isolated Windows Forms editor and the native replacement preview"]
fn native_replacement_preview_and_direct_mode() {
    use crate::app::workflow_tests::receive_request;
    use crate::selection::ClipboardStamp;
    use tokio::io::AsyncWriteExt;
    const SAMPLE: &str = "The quick brown fox jumps over the lazy dog and then runs through the forest to find another place to sleep.";
    let _desktop = DESKTOP.lock().unwrap();
    let other = TestEditor::new("untouched", false);
    let editor = TestEditor::new(SAMPLE, false);
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (release, hold) = tokio::sync::oneshot::channel();
        let mut hold = Some(hold);
        runtime.spawn(async move {
            for reply in ["译文预览", "你好", "您好", "棕色", "Bonjour", "直接替换成功", "仅供复制"] {
                let (mut stream, _, request) = receive_request(&listener).await;
                let source = request["messages"][1]["content"].as_str().unwrap();
                if reply == "您好" {
                    let refine: serde_json::Value = serde_json::from_str(source).unwrap();
                    assert_eq!(refine["source"], "quick");
                    assert_eq!(refine["current_translation"], "你好");
                    assert_eq!(refine["target_lang"], "zh-HANS");
                    assert!(refine["instruction"].as_str().unwrap().contains("商务邮件"));
                } else {
                    assert!(matches!(source, SAMPLE | "quick" | "brown"));
                }
                if reply == "仅供复制" { hold.take().unwrap().await.unwrap(); }
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {{\"choices\":[{{\"delta\":{{\"content\":\"{reply}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n");
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let model = cx.new(|_| {
            let mut m = GlosynApp::for_test();
            m.wake = wake;
            m.dark = false;
            m.settings.dark_mode = Some(false);
            m.settings.history_enabled = false;
            m.settings.update.auto_check = false;
            m.settings.services.enabled.clear();
            m.settings.services.add_custom();
            let api = &mut m.settings.services.custom[0].api;
            api.base_url = url;
            api.model = "local".into();
            m.runtime = Some(runtime);
            m.mode = Mode::Hidden;
            m
        });
        let resident = model.update(cx, |model, _| model.attach_test_resident());
        assert!(crate::trigger::foreground_epoch().is_some());
        drive(model.clone(), rx, cx);
        cx.spawn(async move |cx| {
            let stamp = ClipboardStamp::current();
            let trigger = || resident.send_resident(crate::ipc::ResidentToUi::ReplaceSelection(
                crate::ipc::BadgeSelection::new(editor.root, None)
            )).unwrap();
            wait_for(cx, "fixture focus", |_| editor.focused()).await;
            editor.select(4, 9);
            trigger();
            wait_for(cx, "initial preview", |cx| model.read(cx).can_replace()).await;
            check_window(&model, Mode::Minimal, "replacement-first-use", cx).await;
            assert!(model.read_with(cx, |m, _| m.suggested_pair().is_some()));
            press("escape", cx);
            wait_for(cx, "cancel returns to editor", |cx| {
                let state = model.read(cx);
                state.mode == Mode::Hidden && !state.replacing() && editor.focused()
            })
            .await;
            assert_eq!(editor.text(), SAMPLE);
            model.update(cx, |m, _| {
                m.settings.language_pair = Some(crate::languages::LanguagePair { native: "zh-HANS".into(), foreign: "en".into() });
                m.settings.direct_replacement = true;
            });
            editor.select(4, 9);
            trigger();
            wait_for(cx, "short word requires preview", |cx| model.read(cx).can_replace()).await;
            check_window(&model, Mode::Minimal, "replacement-preview", cx).await;
            assert!(model.read_with(cx, |app, _| app.replacement_destination().contains("原选区")));
            activate_panel_action("更多操作", cx);
            check_window(&model, Mode::Minimal, "replacement-tools", cx).await;
            activate_panel_action("语气与双语", cx);
            check_window(&model, Mode::Minimal, "replacement-options", cx).await;
            activate_panel_action("商务邮件", cx);
            wait_for(cx, "business tone preview", |cx| model.read(cx).replacement_text() == Some("您好")).await;
            activate_panel_action("双语写回", cx);
            wait_for(cx, "bilingual write enabled", |cx| model.read(cx).replacement_bilingual()).await;
            check_window(&model, Mode::Minimal, "replacement-bilingual", cx).await;
            assert_eq!(editor.text(), SAMPLE);
            activate_panel_action("替换双语", cx);
            wait_for(cx, "bilingual write complete", |cx| {
                let state = model.read(cx);
                state.mode == Mode::Hidden && !state.replacing() && editor.focused()
            }).await;
            assert_eq!(editor.text().replace("\r\n", "\n"), SAMPLE.replacen("quick", "您好\n\nquick", 1));
            assert_eq!(ClipboardStamp::current(), stamp);
            editor.undo();
            assert_eq!(editor.text(), SAMPLE);
            editor.select(10, 15);
            trigger();
            wait_for(cx, "new selection resets tone and bilingual", |cx| {
                let state = model.read(cx);
                state.replacement_text() == Some("棕色") && !state.replacement_bilingual() && state.replacement_toning().is_none()
            }).await;
            model.update(cx, |m, _| m.set_target_language("fr"));
            wait_for(cx, "new direction", |cx| model.read(cx).primary_text() == Some("Bonjour")).await;
            check_window(&model, Mode::Minimal, "replacement-french", cx).await;
            activate_panel_action("编辑译文", cx);
            let win = cx.update(|cx| cx.windows()[0]);
            let panel = win.update(cx, |_, w, cx| {
                w.root::<gpui_kit::base::Root>().flatten().unwrap()
                    .read(cx).view().clone().downcast::<crate::ui::Panel>().unwrap()
            }).unwrap();
            wait_for(cx, "replacement editor", |cx| panel.read(cx).replacement_editor_for_test().is_some()).await;
            let input = panel.read_with(cx, |p, _| p.replacement_editor_for_test().unwrap());
            let corrected = "**Bonjour** à tous";
            win.update(cx, |_, w, cx| input.update(cx, |v, cx| v.set_value(corrected, w, cx))).unwrap();
            check_window(&model, Mode::Minimal, "replacement-edit", cx).await;
            assert_eq!(editor.text(), SAMPLE);
            press("ctrl-enter", cx);
            wait_for(cx, "literal replacement draft", |cx| model.read(cx).primary_text() == Some(corrected)).await;
            assert_eq!(editor.text(), SAMPLE);
            press("enter", cx);
            press("enter", cx);
            wait_for(cx, "confirmed replacement", |cx| {
                let state = model.read(cx);
                state.mode == Mode::Hidden && !state.replacing() && editor.focused()
            })
            .await;
            assert_eq!(editor.text(), SAMPLE.replacen("brown", corrected, 1));
            editor.undo();
            assert_eq!(editor.text(), SAMPLE);
            editor.select(0, -1);
            trigger();
            wait_for(cx, "direct write", |cx| !model.read(cx).replacing() && editor.text() == "直接替换成功").await;
            assert_eq!(model.read_with(cx, |m, _| m.mode), Mode::Hidden);
            editor.undo();
            assert_eq!(editor.text(), SAMPLE);
            editor.select(0, -1);
            trigger();
            wait_for(cx, "direct request", |cx| model.read(cx).replacing() && model.read(cx).mode == Mode::Hidden).await;
            let epoch = crate::trigger::foreground_epoch();
            platform::focus_window(other.root);
            wait_for(cx, "switch away", |_| other.focused() && epoch != crate::trigger::foreground_epoch()).await;
            platform::focus_window(editor.root);
            wait_for(cx, "switch back", |_| editor.focused()).await;
            editor.select(0, -1);
            release.send(()).unwrap();
            wait_for(cx, "changed focus prevents automatic write", |cx| {
                let m = model.read(cx);
                m.mode == Mode::Minimal && m.primary_text() == Some("仅供复制") && !m.can_replace()
            }).await;
            check_window(&model, Mode::Minimal, "replacement-changed", cx).await;
            assert_eq!(editor.text(), SAMPLE);
            assert_eq!(other.text(), "untouched");
            assert_eq!(ClipboardStamp::current(), stamp);
            let verify = crate::selection::verify_clipboard_copy("仅供复制".into());
            press("enter", cx);
            wait_for(cx, "stale target copies instead", |cx| {
                model.read(cx).copy_feedback_active("confirm-replace")
            }).await;
            verify();
            assert_eq!(editor.text(), SAMPLE);
            assert_eq!(other.text(), "untouched");
            press("escape", cx);
            result.set(true);
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert!(passed.get());
}

fn configure_local_replies(
    app: &mut GlosynApp,
    replies: &'static [&str],
) -> std::sync::mpsc::Receiver<serde_json::Value> {
    use tokio::io::AsyncWriteExt;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    app.settings.history_enabled = false;
    app.dark = false;
    app.settings.dark_mode = Some(false);
    app.settings.bubble.auto_hide = false;
    app.settings.update.auto_check = false;
    app.settings.auto_translate_ms = 0;
    app.settings.app_scene_presets = false;
    app.settings.services.enabled.clear();
    app.settings.services.add_custom();
    let api = &mut app.settings.services.custom[0].api;
    api.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    api.model = "local".into();
    let (sender, requests) = std::sync::mpsc::channel();
    runtime.spawn(async move {
        for reply in replies {
            let (mut stream, _, request) = crate::app::workflow_tests::receive_request(&listener).await;
            sender.send(request).unwrap();
            let content = serde_json::json!({
                "choices": [{"delta":{"content": reply},"finish_reason":"stop"}]
            });
            let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {content}\n\ndata: [DONE]\n\n");
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    app.runtime = Some(runtime);
    requests
}

#[test]
#[ignore = "opens the compact translation panel and verifies clipboard formats and shutdown"]
fn native_compact_copy_formats_and_shutdown() {
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, receiver) = Wake::channel();
        let mut app = GlosynApp::for_test();
        app.wake = wake;
        let requests = configure_local_replies(&mut app, &["使用 **Cargo** 构建项目。"]);
        app.open_with_text("Build the project with Cargo.".into(), true);
        let model = cx.new(|_| app);
        drive(model.clone(), receiver, cx);
        cx.spawn(async move |cx| {
            wait_for(cx, "Markdown translation", |cx| {
                model.read(cx).primary_text() == Some("使用 **Cargo** 构建项目。")
            })
            .await;
            let reading = check_window(&model, Mode::Minimal, "compact-plain", cx).await;
            let verify = crate::selection::verify_clipboard_copy("使用 Cargo 构建项目。".into());
            press("enter", cx);
            wait_for(cx, "plain copy", |cx| {
                model.read(cx).copy_feedback_active("minimal-copy")
            })
            .await;
            verify();
            activate_panel_action("选择复制格式", cx);
            let formats = check_window(&model, Mode::Minimal, "compact-formats", cx).await;
            assert_eq!(formats.dimensions(), reading.dimensions());
            let verify =
                crate::selection::verify_clipboard_copy("使用 **Cargo** 构建项目。".into());
            activate_panel_action("复制 Markdown", cx);
            wait_for(cx, "Markdown copy", |cx| {
                model.read(cx).copy_feedback_active("minimal-copy-markdown")
            })
            .await;
            verify();
            assert_eq!(requests.try_iter().count(), 1);
            model.update(cx, |app, _| {
                app.quitting = true;
                app.request_ui_refresh();
            });
            result.set(true);
        })
        .detach();
    });
    assert!(passed.get());
    assert_eq!(platform::main_window(), 0);
}

#[test]
#[ignore = "opens native pin and OCR windows with an isolated local translation service"]
fn native_snip_pin_and_overlay() {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{RECT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, SetKeyboardState, VK_SHIFT,
    };

    let _desktop = DESKTOP.lock().unwrap();
    let _clipboard = crate::selection::preserve_clipboard_for_test(std::process::id());
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    super::set_warm_window_grace_for_tests(Duration::from_millis(1400));
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, receiver) = Wake::channel();
        let monitor = crate::screen::monitor_at_cursor().unwrap();
        let paper = image::Rgba([236, 239, 240, 255]);
        let frame = crate::ocr::bgra_frame(image::RgbaImage::from_pixel(720, 240, paper));
        let sample = platform::compose_snip_overlay(
            &frame,
            &[(
                RECT {
                    left: 62,
                    top: 85,
                    right: 660,
                    bottom: 157,
                },
                "Open this file".into(),
            )],
        )
        .unwrap();
        let sample =
            image::RgbaImage::from_raw(720, 240, sample.as_bytes(0).unwrap().to_vec()).unwrap();
        let mut image = image::RgbaImage::from_pixel(
            monitor.width,
            monitor.height,
            image::Rgba([96, 72, 45, 255]),
        );
        image::imageops::replace(&mut image, &sample, 120, 144);
        let mut app = GlosynApp::for_test();
        app.wake = wake;
        let requests = configure_local_replies(&mut app, &["打开此文件"]);
        let resident = app.attach_test_resident();
        app.settings.ocr_minimal = Some(false);
        app.snip.return_mode = Mode::Hidden;
        app.snip.screenshot = Some(crate::screen::Screenshot {
            image,
            monitor: monitor.clone(),
        });
        app.set_mode(Mode::Snip);
        let model = cx.new(|_| app);
        drive(model.clone(), receiver, cx);
        cx.spawn(async move |cx| {
            wait_for(cx, "snip fixture", |_| {
                platform::window_rect(platform::main_window()).is_some_and(
                    |(left, top, right, bottom)| {
                        right - left == monitor.width as i32
                            && bottom - top == monitor.height as i32
                    },
                )
            })
            .await;
            mouse_message(WM_LBUTTONDOWN, 1, 120, 144);
            wait_for(cx, "pin selection anchor", |cx| {
                model.read(cx).snip.start.is_some()
            })
            .await;
            mouse_message(WM_MOUSEMOVE, 1, 840, 384);
            wait_for(cx, "snip selection", |cx| {
                model
                    .read(cx)
                    .snip
                    .current
                    .is_some_and(|point| (point.x * monitor.scale - 840.).abs() < 2.)
            })
            .await;
            unsafe {
                let mut previous = [0; 256];
                GetKeyboardState(&mut previous).unwrap();
                let mut held = previous;
                held[VK_SHIFT.0 as usize] = 0x80;
                SetKeyboardState(&held).unwrap();
                SendMessageW(
                    HWND(platform::main_window() as *mut _),
                    WM_LBUTTONUP,
                    Some(WPARAM(4)),
                    Some(LPARAM((384 << 16) | 840)),
                );
                SetKeyboardState(&previous).unwrap();
            }
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            assert_eq!(model.read_with(cx, |app, _| app.mode), Mode::Snip);
            let display = xcap::Monitor::from_point(monitor.x, monitor.y).unwrap();
            if let Some(path) = std::env::var_os("GLOSYN_TEST_SCREENSHOTS") {
                display
                    .capture_region(0, 0, monitor.width.min(1350), monitor.height.min(660))
                    .unwrap()
                    .save(std::path::Path::new(&path).join("snip-adjust.png"))
                    .unwrap();
            }
            press("p", cx);
            wait_for(cx, "independent pin", |cx| {
                let app = model.read(cx);
                app.mode == Mode::Hidden && app.snip.pins.len() == 1 && cx.windows().len() == 1
            })
            .await;
            let handle = model.read_with(cx, |app, _| app.snip.pins[0].0);
            let hwnd = handle
                .update(cx, |_, window, _| {
                    let RawWindowHandle::Win32(raw) = window.window_handle().unwrap().as_raw()
                    else {
                        unreachable!()
                    };
                    raw.hwnd.get()
                })
                .unwrap();
            let pin_key = |key, cx: &mut AsyncApp| {
                handle
                    .update(cx, |_, window, context| {
                        window.dispatch_keystroke(Keystroke::parse(key).unwrap(), context);
                    })
                    .unwrap();
            };
            cx.background_executor()
                .timer(Duration::from_millis(1750))
                .await;
            let (left, top, right, bottom) = platform::window_rect(hwnd).unwrap();
            assert_eq!(platform::window_process_id(hwnd), std::process::id());
            assert!((right - left - 720).abs() <= 2 && (bottom - top - 240).abs() <= 2);
            let pinned = display
                .capture_region(
                    (left - monitor.x) as u32,
                    (top - monitor.y) as u32,
                    (right - left) as u32,
                    (bottom - top) as u32,
                )
                .unwrap();
            assert!(pinned.pixels().any(|pixel| pixel[0] < 40 && pixel[1] < 40));
            let captured =
                crate::screen::capture_region(left, top, pinned.width(), pinned.height()).unwrap();
            assert_eq!(captured.dimensions(), pinned.dimensions());
            assert_eq!(captured.get_pixel(12, 12).0, [236, 239, 240, 255]);
            for (source, actual) in pinned.pixels().zip(captured.pixels()).step_by(131) {
                assert_eq!(actual.0, [source[2], source[1], source[0], 255]);
            }
            if let Some(path) = std::env::var_os("GLOSYN_TEST_SCREENSHOTS") {
                pinned
                    .save(std::path::Path::new(&path).join("snip-pin.png"))
                    .unwrap();
            }
            pin_key("c", cx);
            let copy = crate::selection::read_clipboard_image().unwrap().unwrap();
            assert_eq!(copy.dimensions(), pinned.dimensions());
            assert_eq!(copy.get_pixel(12, 12).0, [240, 239, 236, 255]);
            resident
                .send_resident(crate::ipc::ResidentToUi::Shutdown)
                .unwrap();
            wait_for(cx, "hidden exit explains the pinned image", |cx| {
                let app = model.read(cx);
                app.mode == Mode::Bubble
                    && !app.quitting
                    && app.snip.pins.len() == 1
                    && app
                        .notice
                        .as_ref()
                        .is_some_and(|note| note.text.contains("贴图"))
                    && cx.windows().len() == 2
            })
            .await;
            model.update(cx, |app, _| app.close_panel());
            wait_for(cx, "original pin remains usable", |cx| {
                let app = model.read(cx);
                app.mode == Mode::Hidden && app.snip.pins.len() == 1
            })
            .await;
            pin_key("t", cx);
            wait_for(cx, "pin OCR completed", |cx| {
                let app = model.read(cx);
                app.mode != Mode::Hidden && !app.bubble.recognizing && !app.minimal.recognizing
            })
            .await;
            model.read_with(cx, |app, _| {
                assert!(
                    !app.bubble.source.is_empty(),
                    "OCR failed: {:?}",
                    app.notice.as_ref().map(|notice| &notice.text)
                );
            });
            wait_for(cx, "pin translation completed", |cx| {
                model.read(cx).bubble.cards.iter().all(|card| card.finished)
            })
            .await;
            model.read_with(cx, |app, _| {
                assert_eq!(
                    app.primary_text(),
                    Some("打开此文件"),
                    "source={:?}, errors={:?}, notice={:?}",
                    app.bubble.source,
                    app.bubble
                        .cards
                        .iter()
                        .map(|card| &card.error)
                        .collect::<Vec<_>>(),
                    app.notice.as_ref().map(|notice| &notice.text)
                );
                assert!(
                    app.can_show_snip_overlay(),
                    "overlay missing: {:?}, {:?}",
                    app.bubble.source,
                    app.notice.as_ref().map(|notice| &notice.text)
                );
            });
            let request = requests.try_recv().unwrap();
            assert!(request["messages"][1]["content"].is_string());
            assert!(!request.to_string().contains("data:image"));
            pin_key("escape", cx);
            wait_for(cx, "closed pin", |cx| model.read(cx).snip.pins.is_empty()).await;
            check_window(&model, Mode::Bubble, "snip-text-card", cx).await;
            press("alt-o", cx);
            wait_for(cx, "translated overlay", |cx| {
                model.read(cx).snip_overlay_image().is_some()
            })
            .await;
            check_window(&model, Mode::Bubble, "snip-overlay", cx).await;
            activate_panel_action("复制叠字图片", cx);
            wait_for(cx, "copy overlay", |cx| {
                model.read(cx).copy_feedback_active("snip-copy-overlay")
            })
            .await;
            let translated = crate::selection::read_clipboard_image().unwrap().unwrap();
            assert_eq!(translated.dimensions(), copy.dimensions());
            assert!(translated != copy);
            activate_panel_action("文本", cx);
            wait_for(cx, "back to original translation", |cx| {
                let app = model.read(cx);
                app.snip_overlay_image().is_none() && app.primary_text() == Some("打开此文件")
            })
            .await;
            assert!(requests.try_recv().is_err());
            model.update(cx, |app, _| app.request_hide());
            result.set(true);
        })
        .detach();
    });
    super::set_warm_window_grace_for_tests(Duration::from_secs(60));
    assert!(passed.get());
}

#[test]
#[ignore = "runs a native startup loop without opening the requested window"]
fn native_missing_initial_panel_never_confirms_startup() {
    let _desktop = DESKTOP.lock().unwrap();
    let confirmed = Rc::new(Cell::new(false));
    let result = confirmed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, receiver) = Wake::channel();
        let mut app = GlosynApp::for_test();
        app.wake = wake;
        app.mode = Mode::Bubble;
        let model = cx.new(|_| app);
        super::drive_with_ready(model.clone(), receiver, cx, move || {
            result.set(true);
            Err("启动回调不应被调用".into())
        });
        model.update(cx, |app, _| app.request_hide());
    });
    assert!(!confirmed.get());
}

#[test]
#[ignore = "opens the local-only panel and verifies the next ordinary query against loopback"]
fn native_local_session_and_naming() {
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, receiver) = Wake::channel();
        let mut app = GlosynApp::for_test();
        app.wake = wake;
        let requests = configure_local_replies(&mut app, &["普通查询"]);
        app.settings.bubble_width = crate::config::MIN_BUBBLE_WIDTH;
        app.show_bubble(Some(String::new()));
        app.event_sender()
            .send(crate::app::AppEvent::ResidentCommand(
                crate::ipc::ResidentToUi::LocalSession(Some(uuid::Uuid::new_v4())),
            ))
            .unwrap();
        let model = cx.new(|_| app);
        drive(model.clone(), receiver, cx);
        cx.spawn(async move |cx| {
            wait_for(cx, "local mode enabled", |cx| model.read(cx).local_only()).await;
            check_window(&model, Mode::Bubble, "local-empty", cx).await;
            model.update(cx, |app, _| app.open_with_text("ephemeral".into(), true));
            check_window(&model, Mode::Minimal, "local-word", cx).await;
            let definition = model.read_with(cx, |app, _| app.primary_text().unwrap().to_owned());
            assert!(definition.contains("短暂"));
            let verify = crate::selection::verify_clipboard_copy(definition);
            press("ctrl-shift-c", cx);
            wait_for(cx, "copy local definition", |cx| {
                model.read(cx).copy_feedback_active("minimal-copy")
            })
            .await;
            verify();
            model.update(cx, |app, _| {
                app.clear_bubble();
                app.notice = None;
                app.bubble.from_ocr = true;
                app.minimal.ocr_text = Some("retry_interval_ms".into());
                app.request_ui_refresh();
            });
            check_window(&model, Mode::Minimal, "local-ocr-identifier", cx).await;
            model.update(cx, |app, _| {
                app.minimal.ocr_text = Some("retry interval".into());
                app.request_ui_refresh();
            });
            check_window(&model, Mode::Minimal, "local-ocr-phrase", cx).await;
            press("alt-n", cx);
            wait_for(cx, "text-only OCR naming", |cx| {
                model.read(cx).bubble.naming_requested
            })
            .await;
            check_window(&model, Mode::Minimal, "local-ocr-naming", cx).await;
            model.read_with(cx, |app, _| {
                assert!(app.bubble.source.is_empty());
                assert!(app.local_only());
            });
            assert!(requests.try_recv().is_err());
            model.update(cx, |app, _| {
                app.open_with_text("retry interval".into(), false)
            });
            check_window(&model, Mode::Bubble, "local-phrase", cx).await;
            press("alt-n", cx);
            wait_for(cx, "explicit naming", |cx| {
                model.read(cx).bubble.naming_requested
            })
            .await;
            check_window(&model, Mode::Bubble, "local-naming", cx).await;
            assert!(requests.try_recv().is_err());
            press("escape", cx);
            wait_for(cx, "close and clear local panel", |cx| {
                let app = model.read(cx);
                app.mode == Mode::Hidden && !app.local_only() && app.bubble.source.is_empty()
            })
            .await;
            model.update(cx, |app, _| {
                app.open_with_text("ordinary query".into(), false)
            });
            wait_for(cx, "ordinary query", |cx| {
                model.read(cx).primary_text() == Some("普通查询")
            })
            .await;
            let request = requests.try_recv().unwrap();
            assert_eq!(request["messages"][1]["content"], "ordinary query");
            model.update(cx, |app, _| {
                app.quitting = true;
                app.request_ui_refresh();
            });
            result.set(true);
        })
        .detach();
    });
    assert!(passed.get());
}

#[test]
#[ignore = "opens the result card and inline term fields with an isolated local translation service"]
fn native_result_term_inline_save_and_undo() {
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, receiver) = Wake::channel();
        let mut app = GlosynApp::for_test();
        app.wake = wake;
        let requests = configure_local_replies(&mut app, &["机器学习", "研究机器学习"]);
        app.settings.bubble_width = crate::config::MIN_BUBBLE_WIDTH;
        app.open_with_text("machine learning".into(), false);
        let model = cx.new(|_| app);
        drive(model.clone(), receiver, cx);
        cx.spawn(async move |cx| {
            let editing_term = |app: &mut gpui_kit::App| {
                app.windows()[0]
                    .update(app, |_, window, cx| {
                        let root = window.root::<gpui_kit::base::Root>().flatten().unwrap();
                        let panel = root
                            .read(cx)
                            .view()
                            .clone()
                            .downcast::<crate::ui::Panel>()
                            .unwrap();
                        panel.read(cx).editing_term()
                    })
                    .unwrap()
            };
            wait_for(cx, "translated term", |app| {
                model.read(app).primary_text() == Some("机器学习")
            })
            .await;
            assert!(requests.try_recv().is_ok());
            let frame = check_window(&model, Mode::Bubble, "term-result", cx).await;
            let (left, top, _, _) = platform::window_rect(platform::main_window()).unwrap();
            let scale = crate::screen::monitor_at_point(left, top).unwrap().scale;
            assert!((frame.width() as f32 / scale - crate::config::MIN_BUBBLE_WIDTH).abs() < 2.);
            let click_term = || {
                click(
                    frame.width() as f32 / scale - 185.,
                    frame.height() as f32 / scale - 56.,
                )
            };
            click_term();
            wait_for(cx, "term editor opens", editing_term).await;
            check_window(&model, Mode::Bubble, "term-inline", cx).await;
            press("escape", cx);
            wait_for(cx, "term editor cancels", |app| !editing_term(app)).await;
            assert!(model.read_with(cx, |app, _| app.settings.glossary.is_empty()));
            click_term();
            wait_for(cx, "term editor reopens", editing_term).await;
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            press("enter", cx);
            wait_for(cx, "term saved", |app| {
                !editing_term(app)
                    && model.read(app).settings.glossary == "machine learning = 机器学习"
            })
            .await;
            assert_eq!(
                crate::config::load().unwrap().glossary,
                "machine learning = 机器学习"
            );
            let saved = check_window(&model, Mode::Bubble, "term-saved", cx).await;
            assert!(requests.try_recv().is_err());
            let verify = crate::selection::verify_clipboard_copy("机器学习".into());
            press("ctrl-1", cx);
            wait_for(cx, "copy while term undo stays available", |cx| {
                let app = model.read(cx);
                app.pending_result_term().is_some()
                    && app.copy_feedback_active(&format!(
                        "copy-{}",
                        app.bubble.cards[0].service.name()
                    ))
            })
            .await;
            click(
                saved.width() as f32 / scale - 32.,
                saved.height() as f32 / scale - 16.,
            );
            wait_for(cx, "undo result term", |app| {
                model.read(app).settings.glossary.is_empty()
            })
            .await;
            assert!(crate::config::load().unwrap().glossary.is_empty());
            verify();
            model.update(cx, |app, _| {
                app.notice = None;
                app.request_ui_refresh();
            });
            check_window(&model, Mode::Bubble, "term-undo", cx).await;
            pointer(WM_LBUTTONDOWN, 1, 29., 236.);
            pointer(WM_MOUSEMOVE, 1, 64., 236.);
            pointer(WM_LBUTTONUP, 0, 64., 236.);
            wait_for(cx, "selected part of translated text", |app| {
                app.windows()[0]
                    .update(app, |_, window, context| {
                        gpui_kit::base::TextSelection::selected_text(window, context) == "机器"
                    })
                    .unwrap()
            })
            .await;
            click_term();
            wait_for(cx, "term editor with selection", editing_term).await;
            check_window(&model, Mode::Bubble, "term-partial", cx).await;
            press("enter", cx);
            wait_for(cx, "partial translation requires source term", |app| {
                editing_term(app)
                    && model
                        .read(app)
                        .notice
                        .as_ref()
                        .is_some_and(|note| note.error)
            })
            .await;
            assert!(crate::config::load().unwrap().glossary.is_empty());
            press("escape", cx);
            wait_for(cx, "discard partial term", |app| !editing_term(app)).await;
            model.update(cx, |app, _| {
                let card = app.primary_card().unwrap();
                assert!(app.save_result_term(
                    card.service,
                    card.run_id,
                    "machine learning",
                    "机器学习"
                ));
                app.open_with_text("study machine learning".into(), false);
            });
            wait_for(cx, "matching glossary on next query", |app| {
                model.read(app).primary_text() == Some("研究机器学习")
            })
            .await;
            let request = requests.try_recv().unwrap();
            assert!(
                request["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("机器学习")
            );
            assert_eq!(
                model.read_with(cx, |app, _| app.primary_card().unwrap().glossary_matches),
                1
            );
            check_window(&model, Mode::Bubble, "term-match", cx).await;
            result.set(true);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    assert!(passed.get());
}

#[test]
#[ignore = "opens the native bilingual view and verifies isolated segment edits"]
fn native_bilingual_reading_and_copy() {
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, receiver) = Wake::channel();
        let mut app = GlosynApp::for_test();
        app.wake = wake;
        let requests = configure_local_replies(&mut app, &["打开文件夹。\n\n保存文件。", "开启目录。"]);
        app.open_with_text("Open the folder.\n\nSave the file.".into(), false);
        let model = cx.new(|_| app);
        drive(model.clone(), receiver, cx);
        cx.spawn(async move |cx| {
            let original = "打开文件夹。\n\n保存文件。";
            wait_for(cx, "two translated paragraphs", |cx| {
                model.read(cx).primary_text() == Some(original)
            }).await;
            let request = requests.try_recv().unwrap();
            assert!(request["messages"][1]["content"].as_str().unwrap().contains("Save the file."));
            let translated = check_window(&model, Mode::Bubble, "bilingual-original", cx).await;
            click(277., 197.);
            let bilingual = check_window(&model, Mode::Bubble, "bilingual-reading", cx).await;
            assert!(bilingual.height() > translated.height());
            click(358., 269.);
            wait_for(cx, "one segment sent", |_| match requests.try_recv() {
                Ok(request) => {
                    let content = request["messages"][1]["content"].as_str().unwrap();
                    assert!(content.contains("Open the folder.") && !content.contains("Save the file."));
                    true
                }
                Err(_) => false,
            }).await;
            check_window(&model, Mode::Bubble, "bilingual-retranslated", cx).await;
            assert_eq!(model.read_with(cx, |app, _| app.primary_text().map(str::to_owned)).as_deref(), Some(original));
            let verify = crate::selection::verify_clipboard_copy("**原文**\n\nOpen the folder.\n\n**译文**\n\n开启目录。\n\n---\n\n**原文**\n\nSave the file.\n\n**译文**\n\n保存文件。".into());
            click(407., 232.);
            wait_for(cx, "copy both paragraphs", |cx| {
                model.read(cx).copy_feedback_active("bilingual-copy-markdown")
            }).await;
            verify();
            model.update(cx, |app, _| {
                app.quitting = true;
                app.request_ui_refresh();
            });
            result.set(true);
        }).detach();
    });
    assert!(passed.get());
}

#[test]
#[ignore = "opens native windows on an interactive Windows desktop"]
fn native_settings_minimize_and_restore() {
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| {
            let mut m = GlosynApp::for_test();
            m.wake = wake;
            m.mode = Mode::Hidden;
            m.open_settings();
            m.settings_ui.as_mut().unwrap().tab = SettingsTab::Hotkeys;
            m
        });
        drive(model.clone(), rx, cx);
        cx.spawn(async move |cx| {
            check_window(&model, Mode::Settings, "settings-before-minimize", cx).await;
            check_settings_minimize(&model, cx).await;
            model.update(cx, |m, _| m.show_bubble(None));
            check_window(&model, Mode::Bubble, "bubble-after-settings", cx).await;
            result.set(true);
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    assert!(passed.get());
}

#[test]
#[ignore = "opens native windows on an interactive Windows desktop"]
fn native_whats_new_dialog_on_startup_and_window_reuse() {
    use gpui_kit::component::WindowExt;

    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| {
            let mut m = GlosynApp::for_test();
            m.wake = wake;
            // Keep tests hermetic: prevent dismiss_whats_new from persisting to disk.
            m.settings.update.last_seen_version = crate::updater::current_version().to_owned();
            m.mode = Mode::Hidden;
            m.open_whats_new();
            m
        });
        drive(model.clone(), rx, cx);
        cx.spawn(async move |cx| {
            // 1. Cold open via gpui_kit::open_window with whats_new.show_dialog == true.
            wait_for(cx, "what's new dialog opens on cold startup", |cx| {
                model.read(cx).mode == Mode::Settings
                    && cx.windows().len() == 1
                    && platform::main_window() != 0
                    && cx.windows()[0]
                        .update(cx, |_, w, cx| w.has_active_dialog(cx))
                        .unwrap_or(false)
            })
            .await;
            let hwnd = platform::main_window();

            // Dismiss and switch to Bubble so the window stays alive for reuse.
            cx.update(|cx| {
                cx.windows()[0]
                    .update(cx, |_, w, cx| w.close_dialog(cx))
                    .unwrap();
            });
            model.update(cx, |m, _| {
                m.start_whats_new();
                m.request_ui_refresh();
            });
            check_window(&model, Mode::Bubble, "bubble-after-whats-new", cx).await;
            assert_eq!(platform::main_window(), hwnd);

            // 2. Warm reuse via Window::replace_root from Bubble -> Settings with show_dialog == true.
            model.update(cx, |m, _| {
                m.open_whats_new();
                m.request_ui_refresh();
            });
            wait_for(cx, "what's new dialog opens after replace_root", |cx| {
                model.read(cx).mode == Mode::Settings
                    && cx.windows().len() == 1
                    && platform::main_window() == hwnd
                    && cx.windows()[0]
                        .update(cx, |_, w, cx| w.has_active_dialog(cx))
                        .unwrap_or(false)
            })
            .await;

            result.set(true);
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    assert!(passed.get());
}

async fn check_model_picker(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (method, status, json) in [
            (
                "GET /v1/models",
                "200 OK",
                r#"{"data":[{"id":"example-a"},{"id":"example-b"}]}"#,
            ),
            (
                "POST /v1/chat/completions",
                "200 OK",
                r#"{"choices":[{"message":{"content":"你好"}}]}"#,
            ),
            ("POST /v1/chat/completions", "401 Unauthorized", "{}"),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&socket);
            let mut header = String::new();
            while !header.ends_with("\r\n\r\n") {
                assert!(request.read_line(&mut header).unwrap() > 0);
            }
            assert!(header.starts_with(&format!("{method} HTTP/1.1\r\n")));
            let header = header.to_ascii_lowercase();
            assert!(header.contains("authorization: bearer unsaved-test-key\r\n"));
            if let Some(len) = header
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
            {
                let mut body = vec![0; len.parse().unwrap()];
                request.read_exact(&mut body).unwrap();
                let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(payload["model"], "example-a");
            }
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}", json.len()).unwrap();
        }
    });
    let svc = model.update(cx, |m, _| {
        let s = m.settings_ui.as_mut().unwrap();
        let svc = s.draft.services.add_custom();
        s.creds.insert(svc.name(), "unsaved-test-key".into());
        s.draft.services.move_service(&svc.name(), 0);
        let api = &mut s.draft.services.custom.last_mut().unwrap().api;
        api.base_url = url;
        api.model.clear();
        s.expanded = Some(svc);
        m.request_ui_refresh();
        svc
    });
    let viewport = services_scroll(cx);
    wheel(510., 300., 80);
    wait_for(cx, "scroll to custom model controls", |_| {
        viewport.offset().y == gpui_kit::px(0.)
    })
    .await;
    check_window(model, Mode::Settings, "models-fetch", cx).await;
    activate_panel_action("获取模型", cx);
    wait_for(cx, "fetch model list from custom endpoint", |cx| {
        matches!(
            model
                .read(cx)
                .settings_ui
                .as_ref()
                .unwrap()
                .model_lists
                .get(&svc),
            Some(crate::app::ModelList::Ready(_))
        )
    })
    .await;
    check_window(model, Mode::Settings, "models-ready", cx).await;
    activate_panel_action("选择模型（2）", cx);
    check_window(model, Mode::Settings, "models-menu", cx).await;
    choose_menu_item("example-a", cx);
    wait_for(cx, "model selected in the draft only", |cx| {
        let app = model.read(cx);
        let draft = &app.settings_ui.as_ref().unwrap().draft;
        app.settings.services.custom.is_empty() && draft.services.custom[0].api.model == "example-a"
    })
    .await;
    for (ok, name, color) in [
        (true, "service-test-success", [5u8, 104, 71]),
        (false, "service-test-error", [185u8, 28, 28]),
    ] {
        activate_panel_action("测试连接", cx);
        wait_for(cx, "connection test completes before saving", |cx| {
            let m = model.read(cx);
            m.settings.services.custom.is_empty()
                && m.settings_ui
                    .as_ref()
                    .unwrap()
                    .tests
                    .get(&svc)
                    .is_some_and(|state| {
                        !state.running
                            && state.ok == ok
                            && state.message.contains(if ok { "你好" } else { "凭据" })
                    })
        })
        .await;
        let (x, y) = client_point(210., 431.);
        let (w, h) = client_point(280., 50.);
        check_window_when(model, Mode::Settings, name, cx, |image| {
            image::imageops::crop_imm(image, x as u32, y as u32, w as u32, h as u32)
                .to_image()
                .pixels()
                .any(|p| (0..3).all(|i| color[i].abs_diff(p[i]) <= 6))
        })
        .await;
    }
    server.join().unwrap();
    activate_panel_action("选择模型（2）", cx);
    check_window(model, Mode::Settings, "service-test-change-model", cx).await;
    choose_menu_item("example-b", cx);
    wait_for(
        cx,
        "changing the draft model invalidates its previous test",
        |cx| {
            let s = model.read(cx).settings_ui.as_ref().unwrap();
            s.draft.services.custom[0].api.model == "example-b" && !s.tests.contains_key(&svc)
        },
    )
    .await;
}

async fn wait_for(
    cx: &mut AsyncApp,
    description: &str,
    mut ready: impl FnMut(&mut gpui_kit::App) -> bool,
) {
    let start = Instant::now();
    while !cx.update(&mut ready) {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "timed out waiting for {description}"
        );
        cx.background_executor()
            .timer(Duration::from_millis(40))
            .await;
    }
}

async fn check_window(
    model: &Entity<GlosynApp>,
    mode: Mode,
    name: &str,
    cx: &mut AsyncApp,
) -> image::RgbaImage {
    check_window_when(model, mode, name, cx, |_| true).await
}

async fn check_window_when(
    model: &Entity<GlosynApp>,
    mode: Mode,
    name: &str,
    cx: &mut AsyncApp,
    frame_ready: impl Fn(&image::RgbaImage) -> bool,
) -> image::RgbaImage {
    wait_for(cx, name, |cx| {
        model.read(cx).mode == mode && cx.windows().len() == 1 && platform::main_window() != 0
    })
    .await;
    let started = Instant::now();
    let mut previous = None;
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
        let bounds =
            platform::window_rect(platform::main_window()).expect("native window rectangle");
        let (l, t, r, b) = bounds;
        let mon = xcap::Monitor::from_point(l, t).unwrap();
        let (x, y) = ((l - mon.x().unwrap()) as u32, (t - mon.y().unwrap()) as u32);
        let (w, h) = ((r - l) as u32, (b - t) as u32);
        assert!(
            w >= 26 && h >= 26 && x + w <= mon.width().unwrap() && y + h <= mon.height().unwrap(),
            "{name} outside monitor: {bounds:?}"
        );
        let image = mon.capture_region(x, y, w, h).unwrap();
        let (expected, translucent) = model.read_with(cx, |m, app| {
            use gpui_kit::component::ActiveTheme;
            let background = app.theme().background.to_rgb();
            let expected = [background.r, background.g, background.b]
                .map(|channel| (channel * 255.).round() as u8);
            let translucent = super::panel_backdrop(mode, m.settings.backdrop_style)
                != crate::config::BackdropStyle::Solid;
            (expected, translucent)
        });
        let bg_tolerance = if translucent { 96 } else { 4 };
        let mut background = 0;
        let mut text = 0;
        for pixel in image.pixels().step_by(7) {
            if (0..3).all(|i| expected[i].abs_diff(pixel[i]) <= bg_tolerance) {
                background += 1;
            }
            if (0..3).all(|i| expected[i].abs_diff(pixel[i]) >= 100) {
                text += 1;
            }
        }
        let (layout_width, layout_height) = cx.update(|cx| {
            cx.windows()[0]
                .update(cx, |_, win, _| {
                    let sz = win.viewport_size();
                    (
                        (f32::from(sz.width) * win.scale_factor()).round() as u32,
                        (f32::from(sz.height) * win.scale_factor()).round() as u32,
                    )
                })
                .unwrap()
        });
        let logo = mode != Mode::Badge
            || image
                .pixels()
                .any(|p| p[2] > 190 && p[0] < 140 && p[1] < 170);
        let painted = background > w * h / 7 / 25
            && text >= 3
            && logo
            && layout_width.abs_diff(w) <= 2
            && layout_height.abs_diff(h) <= 2;
        let ready = painted && previous == Some(bounds) && frame_ready(&image);
        if ready || started.elapsed() > Duration::from_secs(6) {
            if let Some(path) = std::env::var_os("GLOSYN_TEST_SCREENSHOTS") {
                image
                    .save(std::path::Path::new(&path).join(format!("{name}.png")))
                    .unwrap();
            }
            assert!(
                ready,
                "{name}: {bounds:?}, GPUI {layout_width}×{layout_height}, background {background}, text {text}, logo {logo}, cursor {:?}",
                crate::screen::cursor_position()
            );
            return image;
        }
        previous = painted.then_some(bounds);
    }
}

async fn check_mini_hover(model: &Entity<GlosynApp>, label: &str, cx: &mut AsyncApp) {
    let previous = crate::screen::cursor_position().unwrap();
    let (l, t, _, _) = platform::window_rect(platform::main_window()).unwrap();
    let (x, y) = client_point(32., 8.);
    // Hover beyond the painted bar to exercise the full native caption hitbox.
    unsafe { SetCursorPos(l + x, t + y).unwrap() };
    let color = drag_highlight(cx);
    let highlighted = |image: &image::RgbaImage| highlight_width(image, y as u32, color);
    let minimum_width = client_point(44., 0.).0 as usize;
    let hovered = check_window_when(
        model,
        Mode::Minimal,
        &format!("minimal-hover-{label}"),
        cx,
        |image| highlighted(image) >= minimum_width,
    )
    .await;
    let mon = crate::screen::monitor_at_point(l, t).unwrap();
    let outside = if t - 16 >= mon.y {
        (l + x, t - 16)
    } else {
        let (_, _, _, b) = platform::window_rect(platform::main_window()).unwrap();
        (l + x, b + 16)
    };
    unsafe { SetCursorPos(outside.0, outside.1).unwrap() };
    let outside_image = check_window_when(
        model,
        Mode::Minimal,
        &format!("minimal-exit-{label}"),
        cx,
        |image| highlighted(image) == 0,
    )
    .await;
    unsafe { SetCursorPos(l + x, t + y).unwrap() };
    check_window_when(
        model,
        Mode::Minimal,
        &format!("minimal-reenter-{label}"),
        cx,
        |image| highlighted(image) == highlighted(&hovered),
    )
    .await;
    unsafe { SetCursorPos(l + x, t + client_point(0., 30.).1).unwrap() };
    let idle = check_window_when(
        model,
        Mode::Minimal,
        &format!("minimal-{label}"),
        cx,
        |image| highlighted(image) == 0,
    )
    .await;
    let strip = |image: &image::RgbaImage| {
        image
            .rows()
            .nth(y as usize)
            .unwrap()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        strip(&outside_image),
        strip(&idle),
        "window exit restores idle bar geometry and color"
    );
    unsafe { SetCursorPos(previous.0, previous.1).unwrap() };
}

async fn check_example(model: &Entity<GlosynApp>, cx: &mut AsyncApp) -> image::RgbaImage {
    use crate::translate::{DictionaryEntry, PosItem, SenseItem};
    model.update(cx, |m, _| {
        m.minimal.dictionary = Some(DictionaryEntry {
            headword: "hello".into(),
            phonetic: "həˈləʊ".into(),
            pos_items: vec![PosItem {
                pos: "int.".into(),
                senses: vec![SenseItem {
                    meaning: "你好，喂".into(),
                    example_en: "She smiled and said <b>hello</b>.".into(),
                    example_zh: "她微笑着打了个招呼。".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        });
        m.request_ui_refresh();
    });
    let closed = check_window(model, Mode::Minimal, "dictionary-word", cx).await;
    activate_panel_action("看例句", cx);
    let expanded = check_window(model, Mode::Minimal, "dictionary-example", cx).await;
    assert!(expanded.height() > closed.height());
    activate_panel_action("收起例句", cx);
    let collapsed = check_window(model, Mode::Minimal, "dictionary-collapsed", cx).await;
    assert_eq!(collapsed.height(), closed.height());
    expanded
}

async fn check_local_snip(model: &Entity<GlosynApp>, sample: image::RgbaImage, cx: &mut AsyncApp) {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, SetKeyboardState, VK_CONTROL,
    };
    let monitor = crate::screen::monitor_at_cursor().unwrap();
    let mut image =
        image::RgbaImage::from_pixel(monitor.width, monitor.height, image::Rgba([255; 4]));
    let mut sample = sample;
    for pixel in sample.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    image::imageops::replace(&mut image, &sample, 48, 48);
    model.update(cx, |m, _| {
        m.clear_bubble();
        m.snip.text_only = false;
        m.snip.screenshot = Some(crate::screen::Screenshot {
            image,
            monitor: monitor.clone(),
        });
        m.set_mode(Mode::Snip);
    });
    wait_for(cx, "local capture overlay", |_| {
        platform::window_rect(platform::main_window()).is_some_and(|(l, t, r, b)| {
            r - l == monitor.width as i32 && b - t == monitor.height as i32
        })
    })
    .await;
    mouse_message(WM_LBUTTONDOWN, 1, 48, 48);
    wait_for(cx, "begin text selection", |cx| {
        model.read(cx).snip.start.is_some()
    })
    .await;
    let x = 48 + sample.width() as i32;
    let y = 48 + sample.height() as i32;
    // Change only this UI thread's key state and release Ctrl before mouse-up.
    unsafe {
        let mut previous = [0; 256];
        GetKeyboardState(&mut previous).unwrap();
        let mut held = previous;
        held[VK_CONTROL.0 as usize] = 0x80;
        SetKeyboardState(&held).unwrap();
        SendMessageW(
            HWND(platform::main_window() as *mut _),
            WM_MOUSEMOVE,
            Some(WPARAM(9)),
            Some(LPARAM(((y << 16) | x) as isize)),
        );
        SetKeyboardState(&previous).unwrap();
    }
    wait_for(cx, "Ctrl locks local recognition", |cx| {
        model.read(cx).snip.text_only
    })
    .await;
    mouse_message(WM_LBUTTONUP, 0, x, y);
    wait_for(cx, "Windows OCR finished", |cx| {
        let m = model.read(cx);
        m.mode == Mode::Minimal && !m.minimal.recognizing
    })
    .await;
    check_window(model, Mode::Minimal, "snip-text-only", cx).await;
    model.read_with(cx, |m, _| {
        assert!(m.bubble.cards.is_empty() && m.bubble.source.is_empty());
        assert!(
            m.minimal
                .ocr_text
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty()),
            "{:?}",
            m.minimal.error
        );
    });
}

async fn check_minimal_actions(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    model.update(cx, |m, _| {
        m.clear_bubble();
        m.notice = None;
        m.bubble.source = "We will ship the update on Friday.".into();
        for (service, text) in [
            (Service::Google, "我们将在周五发出更新。"),
            (Service::DeepL, "**我们会在周五发布更新。**"),
        ] {
            let mut card = crate::app::CardState::new(service);
            card.text = text.into();
            card.finished = true;
            m.bubble.cards.push(card);
        }
        m.minimal.service = Some(Service::Google);
        m.request_ui_refresh();
    });
    let scale = {
        let (left, top, _, _) = platform::window_rect(platform::main_window()).unwrap();
        crate::screen::monitor_at_point(left, top).unwrap().scale
    };
    model.update(cx, |m, _| {
        m.notice = Some(crate::app::Notice {
            text: "译文已复制".into(),
            error: false,
            expires: Instant::now() + Duration::from_secs(30),
        });
        m.request_ui_refresh();
    });
    let noticed = check_window(model, Mode::Minimal, "translation-notice", cx).await;
    assert!(
        noticed.height() as f32 > 92. * scale,
        "minimal notice clipped below floor: {}px at {scale}x",
        noticed.height()
    );
    model.update(cx, |m, _| {
        m.notice = None;
        m.request_ui_refresh();
    });
    let before_compare = check_window(model, Mode::Minimal, "translation-choice", cx)
        .await
        .dimensions();
    activate_panel_action("其他译文", cx);
    let after_compare = check_window(model, Mode::Minimal, "translation-compare", cx)
        .await
        .dimensions();
    assert!(
        after_compare.1 > before_compare.1,
        "opening compare did not grow minimal height: {before_compare:?} -> {after_compare:?}"
    );
    activate_panel_action("选用", cx);
    wait_for(cx, "select alternative translation", |cx| {
        model.read(cx).minimal.service == Some(Service::DeepL)
    })
    .await;
    let verify = crate::selection::verify_clipboard_copy("我们会在周五发布更新。".into());
    press("enter", cx);
    wait_for(cx, "copy selected translation as plain text", |cx| {
        model.read(cx).copy_feedback_active("minimal-copy")
    })
    .await;
    verify();
    let original = "**Gate B12**\n09:35";
    model.update(cx, |m, _| {
        m.clear_bubble();
        m.notice = None;
        m.minimal.ocr_text = Some(original.into());
        m.request_ui_refresh();
    });
    let original_size = check_window(model, Mode::Minimal, "ocr-local", cx)
        .await
        .dimensions();
    let verify = crate::selection::verify_clipboard_copy(original.into());
    press("enter", cx);
    wait_for(cx, "copy literal OCR text", |cx| {
        model.read(cx).copy_feedback_active("ocr-copy")
    })
    .await;
    verify();
    let copied = check_window(model, Mode::Minimal, "ocr-copied", cx).await;
    assert_eq!(
        original_size,
        copied.dimensions(),
        "copy feedback resized OCR"
    );
    activate_panel_action("编辑原文", cx);
    check_window(model, Mode::Bubble, "ocr-edit", cx).await;
    model.update(cx, |m, _| {
        assert!(m.bubble.local_ocr && m.bubble.source == original);
        m.clear_bubble();
        m.notice = None;
    });
}

async fn check_conversion_preview(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    let identifier = "load_pending_internationalization_preferences_and_application_configuration";
    let formats = model.update(cx, |m, _| {
        m.bubble.source = identifier.into();
        m.bubble.cards[0].text = "加载配置".into();
        m.request_ui_refresh();
        std::mem::take(&mut m.settings.copy_formats)
    });
    let ordinary = check_window(model, Mode::Minimal, "conversion-baseline", cx).await;
    model.update(cx, |m, _| {
        m.settings.copy_formats = formats;
        m.request_ui_refresh();
    });
    let compact = check_window(model, Mode::Minimal, "conversion", cx).await;
    let extra_height = compact.height() - ordinary.height();
    assert!(extra_height > 0 && extra_height <= client_point(0., 40.).1 as u32);
    let previous = crate::screen::cursor_position().unwrap();
    let (l, t, _, _) = platform::window_rect(platform::main_window()).unwrap();
    let (first, last) = read_panel(cx, |panel| {
        let buttons = panel.naming_bounds.borrow();
        assert_eq!(buttons.len(), crate::naming::styles().len());
        let first = buttons.first().unwrap().center();
        let last = buttons.last().unwrap().center();
        assert_eq!(first.y, last.y);
        (first, last)
    });
    let (x, y) = client_point(first.x.into(), first.y.into());
    unsafe { SetCursorPos(l + x, t + y).unwrap() };
    cx.background_executor()
        .timer(Duration::from_millis(850))
        .await;
    let preview = check_window(model, Mode::Minimal, "conversion-preview", cx).await;
    unsafe { SetCursorPos(previous.0, previous.1).unwrap() };
    assert_eq!(preview.dimensions(), compact.dimensions());
    let verify =
        crate::selection::verify_clipboard_copy(crate::naming::format(identifier, "kebab"));
    click(last.x.into(), last.y.into());
    wait_for(cx, "copy full identifier with the last shortcut", |cx| {
        model.read(cx).copy_feedback_active("minimal-name-kebab")
    })
    .await;
    verify();
    let copied = check_window(model, Mode::Minimal, "conversion-copied", cx).await;
    assert_eq!(copied.dimensions(), compact.dimensions());
    model.update(cx, |m, _| {
        m.bubble.source = "retry_interval_ms".into();
        m.bubble.cards[0].text = "重试间隔（毫秒）".into();
        m.notice = None;
        m.expand_minimal_to_bubble();
    });
    check_window(model, Mode::Bubble, "conversion-panel", cx).await;
    let verify = crate::selection::verify_clipboard_copy("retryIntervalMs".into());
    let camel = read_panel(cx, |panel| panel.naming_bounds.borrow()[0].center());
    click(camel.x.into(), camel.y.into());
    wait_for(cx, "copy camel case in the full panel", |cx| {
        model
            .read(cx)
            .copy_feedback_active("source-name-lowerCamel")
    })
    .await;
    verify();
    model.update(cx, |m, _| {
        m.bubble.source = "hello".into();
        m.notice = None;
        m.collapse_bubble_to_minimal();
    });
}

#[test]
#[ignore = "opens the clipboard recovery panel and hotkey settings on an interactive desktop"]
fn native_clipboard_recovery_and_hotkey_settings() {
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| {
            let mut m = GlosynApp::for_test();
            m.wake = wake;
            m.settings.history_enabled = false;
            m.settings.update.auto_check = false;
            m.settings.minimal_translation = true;
            m.mode = Mode::Hidden;
            m
        });
        drive(model.clone(), rx, cx);
        cx.spawn(async move |cx| {
            for (dark, label) in [(true, "dark"), (false, "light")] {
                model.update(cx, |m, _| {
                    m.settings.dark_mode = Some(dark);
                    m.dark = dark;
                    m.settings_ui = None;
                    m.show_clipboard_recovery_for_test();
                });
                check_window(
                    &model,
                    Mode::Minimal,
                    &format!("clipboard-recovery-{label}"),
                    cx,
                )
                .await;
                assert!(!model.read_with(cx, |m, _| m.can_retry_minimal()));
                model.update(cx, |m, _| {
                    m.activation_changed(true);
                    m.activation_changed(false);
                });
                assert_eq!(model.read_with(cx, |m, _| m.mode), Mode::Minimal);
                let (l, t, _, b) = platform::window_rect(platform::main_window()).unwrap();
                let scale = crate::screen::monitor_at_point(l, t).unwrap().scale;
                click(165., (b - t) as f32 / scale - 10.);
                wait_for(cx, "keep current clipboard", |_| {
                    !crate::selection::has_backup()
                })
                .await;
                check_window(
                    &model,
                    Mode::Minimal,
                    &format!("clipboard-kept-{label}"),
                    cx,
                )
                .await;
                assert!(!crate::selection::has_backup());
                assert!(model.read_with(cx, |m, _| m.minimal.error.is_none()));
                model.update(cx, |m, _| {
                    m.open_settings();
                    m.settings_ui.as_mut().unwrap().tab = SettingsTab::Hotkeys;
                    m.request_ui_refresh();
                });
                check_window(&model, Mode::Settings, &format!("hotkeys-{label}"), cx).await;
                wheel(480., 400., -20);
                check_window(
                    &model,
                    Mode::Settings,
                    &format!("hotkey-conflict-help-{label}"),
                    cx,
                )
                .await;
                model.update(cx, |m, _| {
                    m.show_clipboard_recovery_for_test();
                    m.open_settings();
                });
                check_window(
                    &model,
                    Mode::Settings,
                    &format!("settings-clipboard-recovery-{label}"),
                    cx,
                )
                .await;
                model.update(cx, |m, _| m.discard_clipboard_backup());
            }
            model.update(cx, |m, _| {
                m.quitting = true;
                m.request_ui_refresh();
            });
            result.set(true);
        })
        .detach();
    });
    assert!(passed.get());
}

#[test]
#[ignore = "opens native windows on an interactive Windows desktop"]
fn native_panels_and_tray_lifecycle() {
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| {
            let mut m = GlosynApp::for_test();
            m.wake = wake;
            m.settings.history_enabled = false;
            m.settings.bubble.auto_hide = false;
            m.settings.update.auto_check = false;
            m.runtime = Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .unwrap(),
            );
            m.mode = Mode::Hidden;
            m
        });
        drive(model.clone(), rx, cx);
        cx.spawn(async move |cx| {
            wait_for(cx, "idle tray", |cx| {
                cx.windows().is_empty() && cx.graphical_environment().is_none()
            })
            .await;
            let mut panel_hwnd = None;
            let mut sample = None;
            for (dark, label) in [(true, "dark"), (false, "light")] {
                model.update(cx, |m, _| {
                    m.settings.dark_mode = Some(dark);
                    m.dark = dark;
                    m.show_bubble(Some(String::new()));
                });
                let empty =
                    check_window(&model, Mode::Bubble, &format!("bubble-{label}"), cx).await;
                assert_eq!(
                    *panel_hwnd.get_or_insert_with(platform::main_window),
                    platform::main_window()
                );
                if dark {
                    click(409., 26.);
                    wait_for(cx, "pin empty panel", |cx| model.read(cx).bubble.pinned).await;
                    let pinned = check_window(&model, Mode::Bubble, "empty-pinned", cx).await;
                    assert_eq!(
                        pinned.dimensions(),
                        empty.dimensions(),
                        "pinning an empty panel changes its bounds"
                    );
                    press("ctrl-p", cx);
                    check_history_scroll(&model, cx).await;
                    check_title_drag(285., 24., false, cx).await;
                    model.update(cx, |m, _| {
                        let mut card = crate::app::CardState::new(Service::IndexTranslate);
                        card.text = "中".into();
                        card.finished = true;
                        m.bubble.cards = vec![card];
                        m.request_ui_refresh();
                    });
                    let short = check_window(&model, Mode::Bubble, "languages-short", cx).await;
                    model.update(cx, |m, _| {
                        m.bubble.detected = "es".into();
                        m.bubble.target_lang = "pt".into();
                        m.request_ui_refresh();
                    });
                    let long = check_window(&model, Mode::Bubble, "languages-full", cx).await;
                    assert_eq!(
                        short.height(),
                        long.height(),
                        "long language names pushed the toolbar onto another line"
                    );
                    let hwnd = platform::main_window();
                    let (l, t, _, b) = platform::window_rect(hwnd).unwrap();
                    platform::place_window(hwnd, l, t, client_point(338., 0.).0, b - t);
                    let narrow = check_window(&model, Mode::Bubble, "languages-narrow", cx).await;
                    assert_eq!(narrow.width(), client_point(338., 0.).0 as u32);
                    activate_panel_action(crate::languages::short_name("pt"), cx);
                    check_window(&model, Mode::Bubble, "languages-menu", cx).await;
                    choose_menu_item(crate::languages::name("zh-HANS"), cx);
                    wait_for(cx, "narrow language picker selection", |cx| {
                        model.read(cx).bubble.target_lang_manual
                            && model.read(cx).bubble.target_lang == "zh-HANS"
                    })
                    .await;
                    let target = model.read_with(cx, |m, _| m.bubble.target_lang.clone());
                    model.update(cx, |m, _| {
                        m.notice = None;
                        m.update_state = crate::updater::UpdateState::Installing;
                        m.request_ui_refresh();
                    });
                    check_window(&model, Mode::Bubble, "languages-installing", cx).await;
                    press("tab", cx);
                    press("down", cx);
                    press("down", cx);
                    press("enter", cx);
                    check_window(&model, Mode::Bubble, "languages-blocked-menu", cx).await;
                    model.update(cx, |m, _| {
                        assert_eq!(m.bubble.target_lang, target);
                        assert_eq!(m.bubble.cards[0].text, "中");
                        m.set_target_language("pt");
                    });
                    wait_for(cx, "blocked language picker preserves the result", |cx| {
                        model.read(cx).notice.as_ref().is_some_and(|n| n.error)
                    })
                    .await;
                    model.read_with(cx, |m, _| {
                        assert_eq!(m.bubble.target_lang, target);
                        assert_eq!(m.bubble.cards[0].text, "中");
                    });
                    check_window(&model, Mode::Bubble, "languages-blocked", cx).await;
                    model.update(cx, |m, _| {
                        m.notice = None;
                        m.update_state = crate::updater::UpdateState::Idle;
                        m.request_ui_refresh();
                    });
                    check_window(&model, Mode::Bubble, "languages-unblocked", cx).await;
                    activate_panel_action(crate::languages::short_name(&target), cx);
                    check_window(&model, Mode::Bubble, "languages-retry-menu", cx).await;
                    choose_menu_item(crate::languages::name("en"), cx);
                    wait_for(cx, "language picker can retry after the operation", |cx| {
                        model.read(cx).bubble.target_lang == "en"
                    })
                    .await;
                    check_window(&model, Mode::Bubble, "languages-recovered", cx).await;
                }
                model.update(cx, |m, _| {
                    let mut card = crate::app::CardState::new(Service::Dictionary);
                    card.text = "你好；喂。".into();
                    card.finished = true;
                    m.bubble.cards = vec![card];
                    m.minimal.service = Some(Service::Dictionary);
                    m.bubble.source = "hello".into();
                    m.minimal.pinned = true;
                    std::sync::Arc::make_mut(&mut m.history).entries =
                        vec![std::sync::Arc::new(crate::history::HistoryEntry {
                            source: m.bubble.source.clone(),
                            target_lang: m.bubble.target_lang.clone(),
                            starred: true,
                            ..Default::default()
                        })];
                    m.set_mode(Mode::Minimal);
                });
                check_window(&model, Mode::Minimal, &format!("minimal-{label}"), cx).await;
                assert_eq!(panel_hwnd, Some(platform::main_window()));
                if dark {
                    check_title_drag(110., 8., true, cx).await;
                    let (l, t, _, b) = platform::window_rect(platform::main_window()).unwrap();
                    let scale = crate::screen::monitor_at_point(l, t).unwrap().scale;
                    check_title_drag(115., (b - t) as f32 / scale - 20., true, cx).await;
                }
                check_mini_hover(&model, label, cx).await;
                if dark {
                    check_conversion_preview(&model, cx).await;
                    model.update(cx, |m, _| {
                        m.bubble.cards[0].text = "## 甲结果\n**类型（Type）**是指变量。\n~~~rust\nlet value = \"**literal**\";\n~~~".into();
                        m.request_ui_refresh();
                    });
                    let first = check_window(&model, Mode::Minimal, "minimal-markdown-first", cx).await;
                    model.update(cx, |m, _| {
                        m.bubble.cards[0].text = m.bubble.cards[0].text.replace("甲结果", "乙结果");
                        m.request_ui_refresh();
                    });
                    let next = check_window(&model, Mode::Minimal, "minimal-markdown-replaced", cx).await;
                    assert_ne!(first, next, "same-length result replacement must update the rendered text");
                    model.update(cx, |m, _| m.expand_minimal_to_bubble());
                    check_window(&model, Mode::Bubble, "bubble-markdown-replaced", cx).await;
                    model.update(cx, |m, _| m.collapse_bubble_to_minimal());
                    check_window(&model, Mode::Minimal, "minimal-markdown-returned", cx).await;
                } else {
                    sample = Some(check_example(&model, cx).await);
                    check_minimal_actions(&model, cx).await;
                }
                model.update(cx, |m, _| m.open_settings());
                check_window(&model, Mode::Settings, &format!("settings-{label}"), cx).await;
                assert_eq!(panel_hwnd, Some(platform::main_window()));
                if dark {
                    check_title_drag(300., 22., false, cx).await;
                    check_theme_preview(&model, cx).await;
                }
            }
            model.update(cx, |m, _| {
                m.settings.services.enabled = vec![Service::Dictionary.name()]
            });
            model.update(cx, |m, _| m.show_bubble(Some("hello".into())));
            check_window(&model, Mode::Bubble, "bubble", cx).await;
            model.update(cx, |m, _| {
                m.bubble.cards.clear();
                m.bubble.dirty = false;
            });
            check_composition(&model, cx).await;
            model.update(cx, |m, _| m.show_bubble(Some("hello".into())));
            let win = cx.update(|cx| cx.windows()[0]);
            win.update(cx, |_, w, cx| {
                w.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
            })
            .unwrap();
            wait_for(cx, "offline dictionary", |cx| {
                model
                    .read(cx)
                    .bubble
                    .cards
                    .iter()
                    .any(|c| c.finished && c.dictionary.is_some())
            })
            .await;
            model.update(cx, |m, _| m.collapse_bubble_to_minimal());
            check_window(&model, Mode::Minimal, "minimal", cx).await;
            model.update(cx, |m, _| m.open_settings());
            check_window(&model, Mode::Settings, "settings", cx).await;
            check_glossary_scroll(&model, cx).await;
            for tab in [
                SettingsTab::Services,
                SettingsTab::Hotkeys,
                SettingsTab::About,
            ] {
                model.update(cx, |m, _| {
                    m.settings_ui.as_mut().unwrap().tab = tab;
                    m.request_ui_refresh();
                });
                check_window(&model, Mode::Settings, &format!("settings-{tab:?}"), cx).await;
                if tab == SettingsTab::Services {
                    check_library_drag_scroll(&model, cx).await;
                    check_model_picker(&model, cx).await;
                }
                if tab == SettingsTab::About {
                    let version = format!(
                        "v{} ({})  /  Windows {}  /  MIT License",
                        env!("CARGO_PKG_VERSION"),
                        env!("GLOSYN_GIT_HASH"),
                        std::env::consts::ARCH
                    );
                    let verify = crate::selection::verify_clipboard_copy(version.clone());
                    activate_panel_action(&version, cx);
                    wait_for(cx, "copy version feedback", |cx| {
                        model.read(cx).copy_feedback_active("version")
                    })
                    .await;
                    verify();
                    check_window(&model, Mode::Settings, "version-copied", cx).await;
                    wait_for(cx, "copy feedback expires", |cx| {
                        !model.read(cx).copy_feedback_active("version")
                    })
                    .await;
                }
            }
            let saved_fullscreen_dnd = model.read_with(cx, |app, _| app.settings.fullscreen_dnd);
            model.update(cx, |m, _| {
                let s = m.settings_ui.as_mut().unwrap();
                s.draft.fullscreen_dnd = !saved_fullscreen_dnd;
                s.draft.ui_scale = 1.22;
                s.tab = SettingsTab::General;
                m.request_ui_refresh();
            });
            cx.update(|cx| {
                cx.windows()[0]
                    .update(cx, |_, w, cx| {
                        w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx)
                    })
                    .unwrap()
            });
            wait_for(cx, "unsaved settings confirmation", |cx| {
                model
                    .read(cx)
                    .settings_ui
                    .as_ref()
                    .is_some_and(|s| s.confirm_discard)
            })
            .await;
            let hwnd = platform::main_window();
            let (l, t, _, _) = platform::window_rect(hwnd).unwrap();
            let (w, h) = client_point(395., 430.);
            platform::place_window(hwnd, l, t, w, h);
            check_window(&model, Mode::Settings, "confirm-narrow", cx).await;
            click(32., 150.);
            check_window(&model, Mode::Settings, "confirm-outside", cx).await;
            assert!(model.read_with(cx, |app, _| {
                app.settings_ui.as_ref().is_some_and(|settings| {
                    settings.tab == SettingsTab::General
                        && settings.confirm_discard
                        && settings.has_unsaved_changes()
                })
            }));
            press("escape", cx);
            wait_for(cx, "Escape resumes editing the same draft", |cx| {
                model.read(cx).settings_ui.as_ref().is_some_and(|s| {
                    s.tab == SettingsTab::General && !s.confirm_discard && s.has_unsaved_changes()
                })
            })
            .await;
            press("escape", cx);
            check_window(&model, Mode::Settings, "confirm-continue", cx).await;
            activate_panel_action("继续编辑", cx);
            model.read_with(cx, |app, _| {
                let settings = app.settings_ui.as_ref().expect("continue editing");
                assert!(!settings.confirm_discard && settings.has_unsaved_changes());
                assert_ne!(settings.draft.fullscreen_dnd, saved_fullscreen_dnd);
                assert_eq!(app.settings.fullscreen_dnd, saved_fullscreen_dnd);
            });
            press("escape", cx);
            check_window(&model, Mode::Settings, "confirm-discard", cx).await;
            activate_panel_action("放弃草稿", cx);
            check_window(&model, Mode::Minimal, "return-to-mini", cx).await;
            assert_eq!(hwnd, platform::main_window());
            model.read_with(cx, |app, _| {
                assert!(app.settings_ui.is_none());
                assert_eq!(app.settings.fullscreen_dnd, saved_fullscreen_dnd);
            });
            super::set_warm_window_grace_for_tests(Duration::from_secs(60));
            let warm_hwnd = platform::main_window();
            model.update(cx, |m, _| m.request_hide());
            wait_for(cx, "warm window remains hidden", |cx| {
                model.read(cx).mode == Mode::Hidden
                    && cx.windows().len() == 1
                    && platform::main_window() == warm_hwnd
                    && unsafe {
                        !windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(HWND(
                            warm_hwnd as *mut _,
                        ))
                        .as_bool()
                    }
            })
            .await;
            let warm_badge_hwnd = platform::main_window();
            let badge_editor = TestEditor::new("warm badge hello world", false);
            badge_editor.select(0, 10);
            let badge_pos = crate::screen::cursor_position().unwrap();
            model.update(cx, |m, _| {
                m.settings.selection_toolbar.micro_icon = true;
                m.settings.hotkeys.selection_badge = true;
                m.show_selection_badge("warm badge".into(), badge_pos, badge_editor.root);
            });
            wait_for(cx, "warm window survives native badge", |cx| {
                model.read(cx).mode == Mode::Badge
                    && cx.windows().len() == 1
                    && cx.graphical_environment().is_some()
                    && platform::main_window() != warm_badge_hwnd
                    && unsafe {
                        windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(
                            HWND(warm_badge_hwnd as *mut _),
                        ))
                        .as_bool()
                            && !windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                                HWND(warm_badge_hwnd as *mut _),
                            )
                            .as_bool()
                    }
            })
            .await;
            let native_badge_hwnd = platform::main_window();
            mouse_message(
                windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN,
                1,
                15,
                15,
            );
            mouse_message(
                windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP,
                0,
                15,
                15,
            );
            wait_for(cx, "warm badge click reuses panel", |cx| {
                matches!(model.read(cx).mode, Mode::Bubble | Mode::Minimal)
                    && cx.windows().len() == 1
                    && platform::main_window() == warm_badge_hwnd
                    && platform::main_window() != native_badge_hwnd
            })
            .await;
            check_window(
                &model,
                model.read_with(cx, |m, _| m.mode),
                "warm-badge-reopened",
                cx,
            )
            .await;
            model.update(cx, |m, _| m.show_bubble(None));
            check_window(&model, Mode::Bubble, "warm-window-reused", cx).await;
            assert_eq!(platform::main_window(), warm_hwnd);
            super::set_warm_window_grace_for_tests(Duration::ZERO);
            model.update(cx, |m, _| m.request_hide());
            wait_for(cx, "close and release DirectX", |cx| {
                cx.windows().is_empty() && cx.graphical_environment().is_none()
            })
            .await;
            super::set_warm_window_grace_for_tests(Duration::from_secs(60));
            platform::focus_window(badge_editor.root);
            wait_for(cx, "badge source regains focus", |_| badge_editor.focused()).await;
            badge_editor.select(11, 16);
            let pos = crate::screen::cursor_position().unwrap();
            model.update(cx, |m, _| {
                m.show_selection_badge("hello".into(), pos, badge_editor.root)
            });
            wait_for(cx, "native badge without GPUI", |cx| {
                model.read(cx).mode == Mode::Badge
                    && cx.windows().is_empty()
                    && cx.graphical_environment().is_none()
                    && platform::main_window() != 0
                    && unsafe {
                        windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(HWND(
                            platform::main_window() as *mut _,
                        ))
                        .as_bool()
                    }
            })
            .await;
            let (badge_left, badge_top, badge_right, badge_bottom) =
                platform::window_rect(platform::main_window()).unwrap();
            let badge_monitor = xcap::Monitor::from_point(badge_left, badge_top).unwrap();
            let badge_image = badge_monitor
                .capture_region(
                    (badge_left - badge_monitor.x().unwrap()) as u32,
                    (badge_top - badge_monitor.y().unwrap()) as u32,
                    (badge_right - badge_left) as u32,
                    (badge_bottom - badge_top) as u32,
                )
                .unwrap();
            let expected_badge = if model.read_with(cx, |m, _| m.dark) {
                [39u8, 42, 48]
            } else {
                [248u8, 249, 251]
            };
            assert!(
                (0..3).all(|channel| {
                    badge_image
                        .get_pixel(badge_image.width() / 2, 1)[channel]
                        .abs_diff(expected_badge[channel])
                        <= 20
                }),
                "native badge rounded-card background was not captured"
            );
            assert!(
                badge_image
                    .pixels()
                    .map(|pixel| (pixel[0], pixel[1], pixel[2]))
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    > 8,
                "native badge icon did not render"
            );
            if let Some(path) = std::env::var_os("GLOSYN_TEST_SCREENSHOTS") {
                badge_image
                    .save(std::path::Path::new(&path).join("badge.png"))
                    .unwrap();
            }
            assert_eq!(platform::foreground_window(), badge_editor.root);
            badge_editor.select(17, 22);
            model.update(cx, |m, _| {
                let revision = m.window_revision;
                m.show_selection_badge("world".into(), pos, badge_editor.root);
                assert_eq!(m.window_revision, revision);
                assert_eq!(m.badge.as_ref().unwrap().selection.text.as_deref(), Some("world"));
            });
            use windows::Win32::UI::WindowsAndMessaging::{
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
            };
            mouse_message(WM_LBUTTONDOWN, 1, 15, 15);
            mouse_message(WM_LBUTTONUP, 0, 15, 15);
            wait_for(cx, "badge click", |cx| {
                matches!(model.read(cx).mode, Mode::Bubble | Mode::Minimal)
            })
            .await;
            check_window(&model, model.read_with(cx, |m, _| m.mode), "reopened", cx).await;
            let monitor = crate::screen::monitor_at_cursor().unwrap();
            let color = image::Rgba([34, 71, 97, 255]);
            let mut bgra = color;
            bgra.0.swap(0, 2);
            let frame = crate::screen::BgraImage::from_pixel(monitor.width, monitor.height, bgra);
            model.update(cx, |m, _| {
                m.snip.return_mode = Mode::Bubble;
                m.snip.screenshot = Some(crate::screen::Screenshot {
                    image: frame,
                    monitor: monitor.clone(),
                });
                m.set_mode(Mode::Snip);
            });
            wait_for(cx, "capture overlay", |cx| {
                model.read(cx).mode == Mode::Snip
                    && platform::window_rect(platform::main_window()).is_some_and(|(l, t, r, b)| {
                        r - l == monitor.width as i32 && b - t == monitor.height as i32
                    })
            })
            .await;
            mouse_message(WM_LBUTTONDOWN, 1, 50, 50);
            mouse_message(WM_MOUSEMOVE, 1, 310, 190);
            wait_for(cx, "selection started", |cx| {
                model.read(cx).snip.start.is_some()
                    && model.read(cx).snip.current.is_some_and(|p| p.x > 150.)
            })
            .await;
            let display = xcap::Monitor::from_point(monitor.x, monitor.y).unwrap();
            wait_for(cx, "undimmed selection and dimmed surround", |_| {
                let image = display.capture_region(0, 0, 160, 105).unwrap();
                image.get_pixel(105, 95) == &color && image.get_pixel(15, 15)[2] < 65
            })
            .await;
            if let Some(path) = std::env::var_os("GLOSYN_TEST_SCREENSHOTS") {
                display
                    .capture_image()
                    .unwrap()
                    .save(std::path::Path::new(&path).join("snip.png"))
                    .unwrap();
            }
            mouse_message(WM_RBUTTONDOWN, 2, 310, 190);
            mouse_message(WM_RBUTTONUP, 0, 310, 190);
            wait_for(cx, "right click resets selection", |cx| {
                model.read(cx).mode == Mode::Snip && model.read(cx).snip.start.is_none()
            })
            .await;
            cx.update(|cx| {
                cx.windows()[0]
                    .update(cx, |_, w, cx| {
                        w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx)
                    })
                    .unwrap()
            });
            wait_for(cx, "escape cancels capture", |cx| {
                model.read(cx).mode == Mode::Bubble && model.read(cx).snip.screenshot.is_none()
            })
            .await;
            check_window(&model, Mode::Bubble, "snip-cancelled", cx).await;
            check_local_snip(&model, sample.unwrap(), cx).await;
            model.update(cx, |m, _| {
                m.quitting = true;
                m.request_ui_refresh();
            });
            result.set(true);
        })
        .detach();
    });
    assert!(passed.get());
}

#[test]
#[ignore = "opens the real Win32 badge popup on an interactive Windows desktop"]
fn native_badge_context_menu() {
    use windows::Win32::{
        Foundation::WPARAM,
        UI::{
            Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN},
            WindowsAndMessaging::{
                FindWindowW, PostMessageW, WM_CANCELMODE, WM_KEYDOWN, WM_RBUTTONDOWN, WM_RBUTTONUP,
            },
        },
    };

    let _desktop = DESKTOP.lock().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    platform::set_badge_click_handler(move |click| {
        let _ = sender.send(click);
    });
    let (left, top) = crate::screen::cursor_position().unwrap();
    platform::show_native_badge(&platform::NativeBadgeFrame::micro_for_test(
        left - 14,
        top - 14,
        28,
    ))
    .unwrap();
    let owner = platform::main_window();
    assert_ne!(owner, 0);
    unsafe {
        SendMessageW(HWND(owner as *mut _), WM_RBUTTONDOWN, None, None);
        SendMessageW(HWND(owner as *mut _), WM_RBUTTONUP, None, None);
    }
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(1)).unwrap(),
        platform::BadgeClick::Menu
    );
    let (done, closed) = std::sync::mpsc::channel();
    let observer = std::thread::spawn(move || {
        let badge = HWND(owner as *mut _);
        let start = Instant::now();
        let mut captured = None;
        while start.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(50));
            let Ok(menu) = (unsafe { FindWindowW(windows::core::w!("#32768"), None) }) else {
                continue;
            };
            if platform::window_process_id(menu.0 as isize) != std::process::id() {
                continue;
            }
            std::thread::sleep(Duration::from_millis(250));
            let Some((left, top, right, bottom)) = platform::window_rect(menu.0 as isize) else {
                continue;
            };
            if let Ok(monitor) = xcap::Monitor::from_point(left, top)
                && let (Ok(origin_x), Ok(origin_y)) = (monitor.x(), monitor.y())
                && platform::window_process_id(menu.0 as isize) == std::process::id()
            {
                captured = monitor
                    .capture_region(
                        (left - origin_x) as u32,
                        (top - origin_y) as u32,
                        (right - left) as u32,
                        (bottom - top) as u32,
                    )
                    .ok();
            }
            for key in [VK_DOWN, VK_RETURN] {
                unsafe {
                    let _ =
                        PostMessageW(Some(badge), WM_KEYDOWN, WPARAM(key.0 as usize), LPARAM(1));
                }
            }
            break;
        }
        if closed.recv_timeout(Duration::from_secs(1)).is_err() {
            unsafe {
                let _ = PostMessageW(Some(badge), WM_CANCELMODE, WPARAM(0), LPARAM(0));
            }
        }
        captured
    });
    let selected = platform::show_badge_menu();
    let _ = done.send(());
    let screenshot = observer.join().unwrap();
    platform::hide_native_badge();
    platform::clear_badge_click_handler();
    let screenshot = screenshot.expect("badge popup must be owned by the test process");
    if let Some(path) = std::env::var_os("GLOSYN_TEST_SCREENSHOTS") {
        screenshot
            .save(std::path::Path::new(&path).join("badge-menu.png"))
            .unwrap();
    }
    assert_eq!(selected.unwrap(), Some(platform::BadgeAction::Translate));
}

pub(crate) fn press_hidden_key(
    key: &'static str,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
) {
    let keystroke = Keystroke::parse(key).unwrap();
    window.dispatch_keystroke(keystroke.clone(), cx);
    window.dispatch_event(
        gpui_kit::PlatformInput::KeyUp(gpui_kit::KeyUpEvent { keystroke }),
        cx,
    );
    window.refresh();
    window.draw(cx).clear(cx);
}

fn resize_hidden_panel(
    handle: gpui_kit::AnyWindowHandle,
    width: f32,
    height: f32,
    cx: &mut gpui_kit::App,
) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let (hwnd, scale, current) = handle
        .update(cx, |_, window, app| {
            window.bounds_changed(app);
            let RawWindowHandle::Win32(raw) = window.window_handle().unwrap().as_raw() else {
                panic!("expected a native panel");
            };
            (
                raw.hwnd.get(),
                window.scale_factor(),
                window.viewport_size(),
            )
        })
        .unwrap();
    let (left, top, right, bottom) = platform::window_rect(hwnd).unwrap();
    let frame_width = right - left - (f32::from(current.width) * scale).round() as i32;
    let frame_height = bottom - top - (f32::from(current.height) * scale).round() as i32;
    platform::place_window(
        hwnd,
        0,
        0,
        (width * scale).round() as i32 + frame_width,
        (height * scale).round() as i32 + frame_height,
    );
    handle
        .update(cx, |_, window, app| {
            window.bounds_changed(app);
            let viewport = window.viewport_size();
            assert!(
                (f32::from(viewport.width) - width).abs() <= 1.
                    && (f32::from(viewport.height) - height).abs() <= 1.,
                "expected {width}x{height}, viewport={viewport:?}, scale={scale}->{}, frame={:?}",
                window.scale_factor(),
                platform::window_rect(hwnd),
            );
        })
        .unwrap();
    hwnd
}

pub(crate) fn activate_action(label: &str, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    for step in 1.. {
        press_hidden_key("shift-tab", window, cx);
        let tree: serde_json::Value =
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
        let focus = tree["gpui_focus"].as_str().unwrap_or_default();
        if tree["nodes"][focus]["aria"]["label"] == label {
            press_hidden_key("enter", window, cx);
            return;
        }
        if step >= tree["frame"]["tab_stop_count"].as_u64().unwrap() {
            break;
        }
    }
    panic!("not keyboard accessible: {label}");
}

fn enable_accessibility(hwnd: isize) {
    use windows::Win32::UI::{Accessibility::UiaRootObjectId, WindowsAndMessaging::WM_GETOBJECT};

    unsafe {
        SendMessageW(
            HWND(hwnd as *mut _),
            WM_GETOBJECT,
            None,
            Some(LPARAM(UiaRootObjectId as isize)),
        );
    }
}

pub(crate) fn draw_hidden_panel(
    handle: gpui_kit::AnyWindowHandle,
    width: f32,
    height: f32,
    cx: &mut gpui_kit::App,
) -> String {
    let hwnd = resize_hidden_panel(handle, width, height, cx);
    enable_accessibility(hwnd);
    handle
        .update(cx, |_, window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json().expect("accessibility tree")
        })
        .unwrap()
}

pub(crate) fn run_hidden_panel(
    setup: impl FnOnce(&mut GlosynApp) + 'static,
    check: impl FnOnce(
        Entity<GlosynApp>,
        Entity<crate::ui::Panel>,
        gpui_kit::AnyWindowHandle,
        &mut gpui_kit::App,
    ) + 'static,
) {
    use gpui_kit::{WindowKind, WindowOptions};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application()
        .with_windowing(super::WindowingRequest::Windowed(
            super::GraphicalEnvironment::detect(),
        ))
        .run(move |cx| {
            gpui_kit::init(cx);
            let model = cx.new(|_| {
                let mut app = GlosynApp::for_test();
                setup(&mut app);
                app
            });
            let options = WindowOptions {
                kind: WindowKind::PopUp,
                titlebar: None,
                is_resizable: false,
                show: false,
                focus: false,
                ..Default::default()
            };
            let (handle, panel) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| crate::ui::Panel::new(model.clone(), window, cx))
            })
            .unwrap();
            let (hwnd, scale) = handle
                .update(cx, |_, window, _| {
                    let RawWindowHandle::Win32(raw) = window.window_handle().unwrap().as_raw()
                    else {
                        panic!("expected a Windows test panel");
                    };
                    (raw.hwnd.get(), window.scale_factor())
                })
                .unwrap();
            platform::place_window(hwnd, 0, 0, (780. * scale) as i32, (620. * scale) as i32);
            resize_hidden_panel(handle, 780., 620., cx);
            check(model, panel, handle, cx);
            result.set(true);
            cx.quit();
        });
    assert!(passed.get(), "hidden GPUI panel did not complete");
}

#[test]
#[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
fn isolated_history_menu_returns_focus_and_empty_search_keeps_the_store() {
    run_hidden_panel(
        |app| {
            app.settings.history_enabled = true;
            app.bubble.show_history = true;
            app.bubble.history_starred_only = true;
            std::sync::Arc::make_mut(&mut app.history).record(crate::history::HistoryEntry {
                source: "example".into(),
                translation: "例子".into(),
                target_lang: "zh-HANS".into(),
                starred: true,
                ..Default::default()
            });
        },
        |model, _, handle, cx| {
            crate::ui::style::install(false, 1., crate::config::BackdropStyle::Solid, cx);
            let tree = draw_hidden_panel(handle, 400., 600., cx);
            assert!(tree.contains("更多操作"));
            let trigger = handle
                .update(cx, |_, window, app| {
                    let mut found = false;
                    for _ in 0..45 {
                        press_hidden_key("tab", window, app);
                        let tree: serde_json::Value =
                            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
                        let focus = tree["gpui_focus"].as_str().unwrap_or_default();
                        if tree["nodes"][focus]["aria"]["label"] == "更多操作" {
                            found = true;
                            break;
                        }
                    }
                    assert!(found, "history menu trigger must be reachable by Tab");
                    let trigger = window.focused(app).unwrap();
                    press_hidden_key("enter", window, app);
                    trigger
                })
                .unwrap();
            handle
                .update(cx, |_, window, app| {
                    assert!(
                        window
                            .debug_a11y_tree_json()
                            .unwrap()
                            .contains("删除记录及学习数据")
                    );
                    press_hidden_key("escape", window, app);
                })
                .unwrap();
            handle
                .update(cx, |_, window, app| {
                    window.refresh();
                    window.draw(app).clear(app);
                    assert!(
                        !window
                            .debug_a11y_tree_json()
                            .unwrap()
                            .contains("删除记录及学习数据")
                    );
                    assert!(trigger.is_focused(window));
                    assert!(model.read(app).bubble.show_history);
                })
                .unwrap();
            model.update(cx, |app, cx| {
                app.bubble.history_query = "unmatched".into();
                cx.notify();
            });
            let tree = draw_hidden_panel(handle, 400., 600., cx);
            assert!(tree.contains("清空搜索") && !tree.contains("暂无历史"));
            assert_eq!(model.read(cx).history.entries.len(), 1);
        },
    );
}

#[test]
#[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
fn isolated_settings_search_restores_engine_position_after_an_inline_change() {
    use gpui_kit::{Focusable, point, px};
    run_hidden_panel(
        |app| {
            app.open_settings();
            let ui = app.settings_ui.as_mut().unwrap();
            ui.tab = SettingsTab::Services;
            ui.draft.services.add_custom_preset(
                &"示例引擎".repeat(40),
                "http://127.0.0.1:1/v1",
                "demo",
            );
        },
        |model, panel, handle, cx| {
            crate::ui::style::install(true, 1.35, crate::config::BackdropStyle::Solid, cx);
            let tree = draw_hidden_panel(handle, 420., 530., cx);
            assert!(tree.contains("保存更改"));
            let scroll = panel.read(cx).settings_scroll_handle(SettingsTab::Services);
            assert!(scroll.max_offset().y > px(130.));
            scroll.set_offset(point(px(0.), px(-120.)));
            draw_hidden_panel(handle, 420., 530., cx);
            let before = scroll.offset();
            assert!(before.y < px(0.));
            let search = panel.read(cx).settings_search_for_test();
            handle
                .update(cx, |_, window, app| {
                    press_hidden_key("ctrl-k", window, app);
                    assert!(search.focus_handle(app).is_focused(window));
                    search.update(app, |editor, cx| {
                        editor.replace_text_in_range(None, "OCR", window, cx)
                    });
                })
                .unwrap();
            let tree = draw_hidden_panel(handle, 420., 530., cx);
            assert_eq!(search.read(cx).value(), "OCR");
            let results: serde_json::Value = serde_json::from_str(&tree).unwrap();
            assert!(
                results["nodes"]
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|node| node["aria"]["label"] == "截图识别语言：自动")
            );
            let overlay = model.read(cx).settings.snip_overlay_default;
            model.update(cx, |state, cx| {
                state.apply_instant_setting(|s| s.snip_overlay_default = !overlay);
                cx.notify();
            });
            handle
                .update(cx, |_, window, app| {
                    search.update(app, |editor, cx| {
                        editor.replace_text_in_range(Some(0..3), "xyz-no-match", window, cx)
                    });
                })
                .unwrap();
            let empty = draw_hidden_panel(handle, 420., 530., cx);
            assert!(empty.contains("清除设置搜索") && !empty.contains("试试「"));
            handle
                .update(cx, |_, window, app| {
                    search.update(app, |editor, cx| {
                        editor.replace_text_in_range(Some(0..12), "", window, cx)
                    });
                })
                .unwrap();
            draw_hidden_panel(handle, 420., 530., cx);
            assert_eq!(scroll.offset(), before);
            let state = model.read(cx);
            assert_ne!(state.settings.snip_overlay_default, overlay);
            let ui = state.settings_ui.as_ref().unwrap();
            assert!(ui.tab == SettingsTab::Services && ui.has_unsaved_changes());
        },
    );
}

#[test]
#[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
fn isolated_settings_error_reveals_anki_endpoint_after_filtered_save() {
    use gpui_kit::Focusable;
    run_hidden_panel(
        |app| {
            app.open_settings();
            let ui = app.settings_ui.as_mut().unwrap();
            ui.tab = SettingsTab::Hotkeys;
            ui.draft.anki.enabled = true;
            ui.draft.anki.endpoint = "https://invalid.example/".into();
            ui.draft.anki.deck = "Test deck".into();
        },
        |model, panel, handle, cx| {
            let search = handle
                .update(cx, |_, window, app| {
                    window.draw(app).clear(app);
                    let input = panel.read(app).settings_search_for_test();
                    input.focus_handle(app).focus(window, app);
                    input.update(app, |state, cx| state.set_value("快捷键", window, cx));
                    window.refresh();
                    window.draw(app).clear(app);
                    input
                })
                .unwrap();
            assert_eq!(search.read(cx).value(), "快捷键");
            handle
                .update(cx, |_, window, app| {
                    window.dispatch_keystroke(Keystroke::parse("ctrl-s").unwrap(), app);
                    window.refresh();
                    window.draw(app).clear(app);
                    let ui = model.read(app).settings_ui.as_ref().unwrap();
                    assert!(ui.error.is_some());
                    assert_eq!(ui.draft.anki.deck, "Test deck");
                    assert!(search.read(app).value().is_empty());
                    let input = panel.read(app).settings_field_for_test("anki-endpoint");
                    assert!(input.focus_handle(app).is_focused(window));
                    let viewport = panel
                        .read(app)
                        .settings_scroll_handle(SettingsTab::General)
                        .bounds();
                    let field = input.read(app).input_bounds();
                    assert!(
                        field.size.width > gpui_kit::px(0.)
                            && field.size.height > gpui_kit::px(0.)
                            && field.top() >= viewport.top()
                            && field.bottom() <= viewport.bottom()
                            && field.left() >= viewport.left()
                            && field.right() <= viewport.right(),
                        "field={field:?} viewport={viewport:?}"
                    );
                    input.update(app, |editor, cx| {
                        let length = editor.value().encode_utf16().count();
                        editor.replace_text_in_range(
                            Some(0..length),
                            "http://127.0.0.1:8765",
                            window,
                            cx,
                        );
                    });
                })
                .unwrap();
            handle
                .update(cx, |_, window, app| {
                    window.dispatch_keystroke(Keystroke::parse("ctrl-s").unwrap(), app);
                    window.refresh();
                    window.draw(app).clear(app);
                    let state = model.read(app);
                    let ui = state.settings_ui.as_ref().unwrap();
                    assert!(ui.error.is_none() && !ui.has_unsaved_changes());
                    assert_eq!(state.settings.anki.deck, "Test deck");
                    assert_eq!(state.settings.anki.endpoint, "http://127.0.0.1:8765");
                    assert!(!state.anki_syncing && !state.anki_testing);
                })
                .unwrap();
            model.update(cx, |state, _| {
                state.open_settings_for_service(Service::Baidu)
            });
            handle
                .update(cx, |_, window, app| {
                    window.refresh();
                    window.draw(app).clear(app);
                    let input = panel
                        .read(app)
                        .settings_field_for_test("secret-baidu-appid");
                    assert!(input.focus_handle(app).is_focused(window));
                })
                .unwrap();
        },
    );
}

#[test]
#[ignore = "opens isolated native settings and translation panels on an interactive Windows desktop"]
fn native_settings_cross_page_search() {
    use gpui_kit::Focusable;

    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, receiver) = Wake::channel();
        let model = cx.new(|_| {
            let mut app = GlosynApp::for_test();
            app.wake = wake;
            app.mode = Mode::Hidden;
            app.settings.dark_mode = Some(false);
            app.settings.bubble.auto_hide = false;
            app.settings.update.auto_check = false;
            app.settings.auto_translate_ms = 0;
            app.open_settings();
            app
        });
        drive(model.clone(), receiver, cx);
        cx.spawn(async move |cx| {
            check_window(&model, Mode::Settings, "settings-home", cx).await;
            press("ctrl-k", cx);
            let window = cx.update(|app| app.windows()[0]);
            let search = window
                .update(cx, |_, window, app| {
                    let root = window.root::<gpui_kit::base::Root>().flatten().unwrap();
                    let panel = root
                        .read(app)
                        .view()
                        .clone()
                        .downcast::<crate::ui::Panel>()
                        .unwrap();
                    let input = panel.read(app).settings_search_for_test();
                    assert!(input.focus_handle(app).is_focused(window));
                    input.update(app, |editor, context| {
                        editor.replace_text_in_range(None, "对冲竞速", window, context);
                    });
                    input
                })
                .unwrap();
            check_window(&model, Mode::Settings, "settings-search", cx).await;
            assert_eq!(
                model.read_with(cx, |app, _| app.settings_ui.as_ref().unwrap().tab),
                SettingsTab::General
            );
            let saved = || {
                crate::config::load_from(&crate::config::settings_path())
                    .unwrap()
                    .unwrap()
            };
            click(723., 141.);
            wait_for(cx, "toggle search result without navigating", |app| {
                let state = model.read(app);
                state.settings.hedged_minimal_enabled
                    && state
                        .settings_ui
                        .as_ref()
                        .unwrap()
                        .draft
                        .hedged_minimal_enabled
                    && search.read(app).value() == "对冲竞速"
            })
            .await;
            assert!(saved().hedged_minimal_enabled);
            check_window(&model, Mode::Settings, "settings-search-saved", cx).await;
            click(663., 598.);
            wait_for(cx, "undo search result change", |app| {
                !model.read(app).settings.hedged_minimal_enabled
                    && search.read(app).value() == "对冲竞速"
            })
            .await;
            assert!(!saved().hedged_minimal_enabled);
            check_window(&model, Mode::Settings, "settings-search-undone", cx).await;
            for (query, screen) in [
                ("叠字", "settings-overlay"),
                ("AnkiConnect", "settings-anki"),
            ] {
                window
                    .update(cx, |_, window, app| {
                        search.update(app, |editor, context| {
                            editor.set_value(query, window, context);
                        });
                    })
                    .unwrap();
                check_window(&model, Mode::Settings, screen, cx).await;
                assert!(!saved().snip_overlay_default && !saved().anki.enabled);
                click(723., 141.);
                wait_for(cx, "enable only the requested setting", |app| {
                    let settings = &model.read(app).settings;
                    settings.snip_overlay_default == (query == "叠字")
                        && settings.anki.enabled == (query == "AnkiConnect")
                })
                .await;
                check_window(&model, Mode::Settings, &format!("{screen}-enabled"), cx).await;
                click(663., 598.);
                wait_for(cx, "restore private defaults", |app| {
                    let settings = &model.read(app).settings;
                    !settings.snip_overlay_default && !settings.anki.enabled
                })
                .await;
                assert!(!saved().snip_overlay_default && !saved().anki.enabled);
            }
            click(85., 149.);
            wait_for(cx, "open engines and clear search", |app| {
                model.read(app).settings_ui.as_ref().unwrap().tab == SettingsTab::Services
                    && search.read(app).value().is_empty()
            })
            .await;
            check_window(&model, Mode::Settings, "settings-engines", cx).await;
            let before = saved().services.active().collect::<Vec<_>>();
            assert_eq!(before, [Service::IndexTranslate, Service::Dictionary]);
            click(706., 246.);
            wait_for(cx, "move first enabled service below second", |app| {
                model.read(app).settings.services.active().next() == Some(before[1])
            })
            .await;
            assert!(saved().services.active().eq(before.iter().rev().copied()));
            check_window(&model, Mode::Settings, "settings-priority", cx).await;
            click(682., 305.);
            wait_for(cx, "restore first enabled service priority", |app| {
                model
                    .read(app)
                    .settings
                    .services
                    .active()
                    .eq(before.iter().copied())
            })
            .await;
            assert!(saved().services.active().eq(before));
            check_window(&model, Mode::Settings, "settings-priority-restored", cx).await;
            check_service_reordering(&model, cx).await;
            wheel(550., 340., -85);
            check_window(&model, Mode::Settings, "settings-library", cx).await;
            model.update(cx, |app, _| {
                app.show_bubble(Some(String::new()));
            });
            check_window(&model, Mode::Bubble, "onboarding", cx).await;
            model.update(cx, |app, _| {
                app.show_bubble(Some("ephemeral".into()));
                let mut card = crate::app::CardState::new(Service::IndexTranslate);
                card.text = "**ephemeral**\n短暂的，转瞬即逝的。".into();
                card.finished = true;
                app.bubble.cards = vec![card];
                app.bubble.dirty = false;
                app.bubble.lexical =
                    Some(crate::translate::dictionary::lookup("ephemeral").unwrap());
                app.collapse_bubble_to_minimal();
            });
            check_window(&model, Mode::Minimal, "minimal-headword", cx).await;
            result.set(true);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    assert!(passed.get());
}

#[test]
#[ignore = "captures Solid / Mica / Acrylic material screenshots on an interactive Windows desktop"]
fn native_backdrop_materials_visual_check() {
    use crate::config::BackdropStyle;
    let _desktop = DESKTOP.lock().unwrap();
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| {
            let mut m = GlosynApp::for_test();
            m.wake = wake;
            m.settings.history_enabled = false;
            m.settings.bubble.auto_hide = false;
            m.settings.update.auto_check = false;
            m.mode = Mode::Hidden;
            m
        });
        drive(model.clone(), rx, cx);
        cx.spawn(async move |cx| {
            for (dark, theme_label) in [(true, "dark"), (false, "light")] {
                let mut captures = Vec::new();
                for (style, mat_label) in [
                    (BackdropStyle::Solid, "solid"),
                    (BackdropStyle::Mica, "mica"),
                    (BackdropStyle::Acrylic, "acrylic"),
                ] {
                    model.update(cx, |m, _| {
                        m.settings.dark_mode = Some(dark);
                        m.dark = dark;
                        m.settings.backdrop_style = style;
                        m.open_settings();
                    });
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    let settings_img = check_window(
                        &model,
                        Mode::Settings,
                        &format!("mat-settings-{theme_label}-{mat_label}"),
                        cx,
                    )
                    .await;
                    captures.push((mat_label, settings_img));

                    model.update(cx, |m, _| {
                        m.show_bubble(Some("ephemeral".into()));
                        let mut bilibili = crate::app::CardState::new(Service::IndexTranslate);
                        bilibili.text = "短暂的；瞬息的；朝生暮死的。".into();
                        bilibili.finished = true;
                        bilibili.elapsed = Some(Duration::from_millis(142));
                        let mut dict = crate::app::CardState::new(Service::Dictionary);
                        dict.dictionary = crate::translate::dictionary::lookup("ephemeral").ok();
                        dict.text = "短暂的".into();
                        dict.finished = true;
                        m.bubble.cards = vec![bilibili, dict];
                        m.bubble.dirty = false;
                        m.request_ui_refresh();
                    });
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    check_window(
                        &model,
                        Mode::Bubble,
                        &format!("mat-bubble-{theme_label}-{mat_label}"),
                        cx,
                    )
                    .await;
                }
                if platform::supports_system_backdrop() && platform::system_transparency_enabled() {
                    assert_ne!(
                        captures[0].1, captures[1].1,
                        "{theme_label}: Solid and Mica must render visibly distinct frames"
                    );
                    assert_ne!(
                        captures[0].1, captures[2].1,
                        "{theme_label}: Solid and Acrylic must render visibly distinct frames"
                    );
                    assert_ne!(
                        captures[1].1, captures[2].1,
                        "{theme_label}: Mica and Acrylic must render visibly distinct frames"
                    );
                }
            }
            model.update(cx, |m, _| {
                m.quitting = true;
                m.request_ui_refresh();
            });
            result.set(true);
        })
        .detach();
    });
    assert!(passed.get());
}
