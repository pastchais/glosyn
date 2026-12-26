use super::{Wake, application, drive};
use crate::{
    app::{GlosynApp, HotkeyAction, Mode, SettingsTab},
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
    let (editor, page) = cx.update(|cx| {
        cx.windows()[0]
            .update(cx, |_, w, cx| {
                let root = w.root::<gpui_kit::base::Root>().flatten().unwrap();
                let panel = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<crate::ui::Panel>()
                    .unwrap();
                panel.read(cx).glossary_controls()
            })
            .unwrap()
    });
    wheel(550., 280., -70);
    wait_for(cx, "scroll to glossary", |_| {
        page.offset().y < gpui_kit::px(-200.)
    })
    .await;
    check_window(model, Mode::Settings, "glossary-example", cx).await;
    let short = editor.read_with(cx, |v, _| v.input_bounds());
    let terms = (0..30)
        .map(|i| format!("{i} {} = 术语", "some word ".repeat(10)))
        .collect::<Vec<_>>()
        .join("\n");
    model.update(cx, |m, _| {
        m.settings_ui.as_mut().unwrap().draft.glossary = terms;
        m.wake.send();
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
        m.wake.send();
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
            .collect();
        m.bubble.show_history = true;
        m.wake.send();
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
        m.wake.send();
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
        m.wake.send();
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
        wait_for(cx, "painted drag indicator before the press", |_| {
            mini_bar_pixels(hwnd)
                .pixels()
                .any(|p| p[2].saturating_sub(p[0]) > 100)
                == expect_highlight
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

fn services_scroll(cx: &mut AsyncApp) -> gpui_kit::ScrollHandle {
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
                panel.read(cx).settings_scroll_handle(SettingsTab::Services)
            })
            .unwrap()
    })
}

async fn check_service_reordering(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    let order = |m: &GlosynApp| m.settings_ui.as_ref().unwrap().draft.services.order[..2].to_vec();
    let before = model.read_with(cx, |m, _| order(m));
    for (start_y, end_y, expected) in [
        (138., 210., [&before[1], &before[0]]),
        (198., 124., [&before[0], &before[1]]),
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
            order(model.read(cx)).iter().eq(expected)
        })
        .await;
    }
    let first = before[0].clone();
    pointer(WM_MOUSEMOVE, 0, 246., 138.);
    pointer(WM_LBUTTONDOWN, 1, 246., 138.);
    pointer(WM_MOUSEMOVE, 1, 246., 147.);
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
    // The page has bottom padding, so release over the bottom half of the last card.
    pointer(WM_MOUSEMOVE, 1, 350., y - 20.);
    pointer(WM_LBUTTONUP, 0, 350., y - 20.);
    wait_for(cx, "service moved to the end", |cx| {
        model
            .read(cx)
            .settings_ui
            .as_ref()
            .unwrap()
            .draft
            .services
            .order
            .last()
            == Some(&first)
    })
    .await;
    unsafe { SetCursorPos(previous.0, previous.1).unwrap() };
}

async fn check_theme_preview(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DwmGetWindowAttribute,
    };
    let hwnd = platform::main_window();
    for (x, dark) in [(660., false), (617., true)] {
        pointer(WM_LBUTTONDOWN, 1, x, 114.);
        pointer(WM_LBUTTONUP, 0, x, 114.);
        wait_for(cx, "live color scheme", |cx| model.read(cx).dark == dark).await;
        assert_eq!(platform::main_window(), hwnd);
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
        m.wake.send();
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
    use windows::Win32::UI::Accessibility::UnhookWinEvent;
    const SAMPLE: &str = "The quick brown fox jumps over the lazy dog and then runs through the forest to find another place to sleep.";
    let _desktop = DESKTOP.lock().unwrap();
    let other = TestEditor::new("untouched", false);
    let editor = TestEditor::new(SAMPLE, false);
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    let hook = crate::trigger::watch_foreground();
    assert!(!hook.is_invalid());
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (release, hold) = tokio::sync::oneshot::channel();
        let mut hold = Some(hold);
        runtime.spawn(async move {
            for reply in ["译文预览", "你好", "Bonjour", "直接替换成功", "仅供复制"] {
                let (mut stream, _, request) = receive_request(&listener).await;
                let source = request["messages"][1]["content"].as_str().unwrap();
                assert!(source == SAMPLE || source == "quick");
                if reply == "仅供复制" { hold.take().unwrap().await.unwrap(); }
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {{\"choices\":[{{\"delta\":{{\"content\":\"{reply}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n");
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let model = cx.new(|_| {
            let mut m = GlosynApp::for_test();
            m.wake = wake;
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
        drive(model.clone(), rx, cx);
        cx.spawn(async move |cx| {
            let stamp = ClipboardStamp::current();
            let trigger = |cx: &mut AsyncApp| model.update(cx, |m, _| m.apply_hotkey(HotkeyAction::Replace));
            wait_for(cx, "fixture focus", |_| editor.focused()).await;
            editor.select(4, 9);
            trigger(cx);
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
            trigger(cx);
            wait_for(cx, "short word requires preview", |cx| model.read(cx).can_replace()).await;
            check_window(&model, Mode::Minimal, "replacement-preview", cx).await;
            model.update(cx, |m, _| m.set_target_language("fr"));
            wait_for(cx, "new direction", |cx| model.read(cx).primary_text() == Some("Bonjour")).await;
            check_window(&model, Mode::Minimal, "replacement-french", cx).await;
            let (l, t, _, b) = platform::window_rect(platform::main_window()).unwrap();
            let scale = crate::screen::monitor_at_point(l, t).unwrap().scale;
            click(63., (b - t) as f32 / scale - 22.);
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
            assert_eq!(editor.text(), SAMPLE.replacen("quick", corrected, 1));
            editor.undo();
            assert_eq!(editor.text(), SAMPLE);
            editor.select(0, -1);
            trigger(cx);
            wait_for(cx, "direct write", |cx| !model.read(cx).replacing() && editor.text() == "直接替换成功").await;
            assert_eq!(model.read_with(cx, |m, _| m.mode), Mode::Hidden);
            editor.undo();
            assert_eq!(editor.text(), SAMPLE);
            editor.select(0, -1);
            trigger(cx);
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
                model.read(cx).notice.as_ref().is_some_and(|n| !n.error && n.text == "译文已复制")
            }).await;
            verify();
            assert_eq!(editor.text(), SAMPLE);
            assert_eq!(other.text(), "untouched");
            press("escape", cx);
            result.set(true);
            cx.update(|cx| cx.quit());
        }).detach();
    });
    unsafe {
        let _ = UnhookWinEvent(hook);
    }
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
                m.wake.send();
            });
            check_window(&model, Mode::Bubble, "bubble-after-whats-new", cx).await;
            assert_eq!(platform::main_window(), hwnd);

            // 2. Warm reuse via Window::replace_root from Bubble -> Settings with show_dialog == true.
            model.update(cx, |m, _| {
                m.open_whats_new();
                m.wake.send();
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
        m.wake.send();
        svc
    });
    let viewport = services_scroll(cx);
    wheel(510., 300., 80);
    wait_for(cx, "scroll to custom model controls", |_| {
        viewport.offset().y == gpui_kit::px(0.)
    })
    .await;
    check_window(model, Mode::Settings, "models-fetch", cx).await;
    click(703., 247.);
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
    click(605., 247.);
    check_window(model, Mode::Settings, "models-menu", cx).await;
    press("down", cx);
    press("enter", cx);
    wait_for(cx, "model selected in the draft only", |cx| {
        let m = model.read(cx);
        m.settings.services.custom.is_empty()
            && m.settings_ui.as_ref().unwrap().draft.services.custom[0]
                .api
                .model
                .starts_with("example-")
    })
    .await;
    for (ok, name, color) in [
        (true, "service-test-success", [5u8, 104, 71]),
        (false, "service-test-error", [185u8, 28, 28]),
    ] {
        click(268., 318.);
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
        let (x, y) = client_point(210., 325.);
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
    click(605., 247.);
    check_window(model, Mode::Settings, "service-test-change-model", cx).await;
    click(585., 302.);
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
        let (expected, translucent) = model.read_with(cx, |m, _| {
            let expected = if m.dark {
                [19u8, 20, 23]
            } else {
                [245, 246, 248]
            };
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
    let blue_pixels = |image: &image::RgbaImage| {
        image
            .rows()
            .nth(y as usize)
            .unwrap()
            .filter(|p| p[2].saturating_sub(p[0]) > 100)
            .count()
    };
    let minimum_width = client_point(44., 0.).0 as usize;
    let hovered = check_window_when(
        model,
        Mode::Minimal,
        &format!("minimal-hover-{label}"),
        cx,
        |image| blue_pixels(image) >= minimum_width,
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
        |image| blue_pixels(image) == 0,
    )
    .await;
    unsafe { SetCursorPos(l + x, t + y).unwrap() };
    check_window_when(
        model,
        Mode::Minimal,
        &format!("minimal-reenter-{label}"),
        cx,
        |image| blue_pixels(image) == blue_pixels(&hovered),
    )
    .await;
    unsafe { SetCursorPos(l + x, t + client_point(0., 30.).1).unwrap() };
    let idle = check_window_when(
        model,
        Mode::Minimal,
        &format!("minimal-{label}"),
        cx,
        |image| blue_pixels(image) == 0,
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
        m.wake.send();
    });
    let closed = check_window(model, Mode::Minimal, "dictionary-word", cx).await;
    click(382., 68.);
    let expanded = check_window(model, Mode::Minimal, "dictionary-example", cx).await;
    assert!(expanded.height() > closed.height());
    click(382., 68.);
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
    let click_dock = |x| {
        let (left, top, _, bottom) = platform::window_rect(platform::main_window()).unwrap();
        let scale = crate::screen::monitor_at_point(left, top).unwrap().scale;
        click(x, (bottom - top) as f32 / scale - 22.);
    };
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
        m.wake.send();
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
        m.wake.send();
    });
    let noticed = check_window(model, Mode::Minimal, "translation-notice", cx).await;
    assert!(
        noticed.height() as f32 > 92. * scale,
        "minimal notice clipped below floor: {}px at {scale}x",
        noticed.height()
    );
    model.update(cx, |m, _| {
        m.notice = None;
        m.wake.send();
    });
    let before_compare = check_window(model, Mode::Minimal, "translation-choice", cx)
        .await
        .dimensions();
    click_dock(43.);
    let after_compare = check_window(model, Mode::Minimal, "translation-compare", cx)
        .await
        .dimensions();
    assert!(
        after_compare.1 > before_compare.1,
        "opening compare did not grow minimal height: {before_compare:?} -> {after_compare:?}"
    );
    click(80., 103.);
    wait_for(cx, "select alternative translation", |cx| {
        model.read(cx).minimal.service == Some(Service::DeepL)
    })
    .await;
    let verify = crate::selection::verify_clipboard_copy("我们会在周五发布更新。".into());
    press("ctrl-shift-c", cx);
    wait_for(cx, "copy selected translation as plain text", |cx| {
        model
            .read(cx)
            .notice
            .as_ref()
            .is_some_and(|n| n.text == "译文已复制")
    })
    .await;
    verify();
    let original = "**Gate B12**\n09:35";
    model.update(cx, |m, _| {
        m.clear_bubble();
        m.notice = None;
        m.minimal.ocr_text = Some(original.into());
        m.wake.send();
    });
    let original_size = check_window(model, Mode::Minimal, "ocr-local", cx)
        .await
        .dimensions();
    let verify = crate::selection::verify_clipboard_copy(original.into());
    press("enter", cx);
    wait_for(cx, "copy literal OCR text", |cx| {
        model
            .read(cx)
            .notice
            .as_ref()
            .is_some_and(|n| n.text == "已复制原文")
    })
    .await;
    verify();
    let copied = check_window(model, Mode::Minimal, "ocr-copied", cx).await;
    assert_eq!(
        original_size,
        copied.dimensions(),
        "copy feedback resized OCR"
    );
    click_dock(96.);
    check_window(model, Mode::Bubble, "ocr-edit", cx).await;
    model.update(cx, |m, _| {
        assert!(m.bubble.local_ocr && m.bubble.source == original);
        m.clear_bubble();
        m.notice = None;
    });
}

async fn check_conversion_preview(model: &Entity<GlosynApp>, cx: &mut AsyncApp) {
    let identifier = "load_pending_internationalization_preferences_and_application_configuration";
    let ordinary = check_window(model, Mode::Minimal, "conversion-baseline", cx).await;
    model.update(cx, |m, _| {
        m.bubble.source = identifier.into();
        m.bubble.cards[0].text = "加载配置".into();
        m.wake.send();
    });
    let compact = check_window(model, Mode::Minimal, "conversion", cx).await;
    let extra_height = compact.height() - ordinary.height();
    assert!(extra_height > 0 && extra_height <= client_point(0., 40.).1 as u32);
    let previous = crate::screen::cursor_position().unwrap();
    let (l, t, _, _) = platform::window_rect(platform::main_window()).unwrap();
    let (x, y) = client_point(86., 65.);
    unsafe { SetCursorPos(l + x, t + y).unwrap() };
    cx.background_executor()
        .timer(Duration::from_millis(850))
        .await;
    let preview = check_window(model, Mode::Minimal, "conversion-preview", cx).await;
    unsafe { SetCursorPos(previous.0, previous.1).unwrap() };
    assert_eq!(preview.dimensions(), compact.dimensions());
    let verify =
        crate::selection::verify_clipboard_copy(crate::naming::format(identifier, "kebab"));
    click(294., 65.);
    wait_for(cx, "copy full identifier with the last shortcut", |cx| {
        model
            .read(cx)
            .notice
            .as_ref()
            .is_some_and(|n| n.text == "已复制转换结果")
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
    click(98., 152.);
    wait_for(cx, "copy camel case in the full panel", |cx| {
        model
            .read(cx)
            .notice
            .as_ref()
            .is_some_and(|n| n.text == "已复制转换结果")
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
                    m.wake.send();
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
                m.wake.send();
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
                        m.wake.send();
                    });
                    let short = check_window(&model, Mode::Bubble, "languages-short", cx).await;
                    model.update(cx, |m, _| {
                        m.bubble.detected = "es".into();
                        m.bubble.target_lang = "pt".into();
                        m.wake.send();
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
                    click(242., 27.);
                    check_window(&model, Mode::Bubble, "languages-menu", cx).await;
                    press("down", cx);
                    press("enter", cx);
                    wait_for(cx, "narrow language picker selection", |cx| {
                        model.read(cx).bubble.target_lang_manual
                            && model.read(cx).bubble.target_lang != "pt"
                    })
                    .await;
                    let target = model.read_with(cx, |m, _| m.bubble.target_lang.clone());
                    model.update(cx, |m, _| {
                        m.notice = None;
                        m.update_state = crate::updater::UpdateState::Installing;
                    });
                    click(242., 27.);
                    check_window(&model, Mode::Bubble, "languages-blocked-menu", cx).await;
                    press("down", cx);
                    press("down", cx);
                    press("enter", cx);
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
                    });
                    click(242., 27.);
                    check_window(&model, Mode::Bubble, "languages-retry-menu", cx).await;
                    press("down", cx);
                    press("down", cx);
                    press("enter", cx);
                    wait_for(cx, "language picker can retry after the operation", |cx| {
                        model.read(cx).bubble.target_lang != target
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
                        vec![crate::history::HistoryEntry {
                            source: m.bubble.source.clone(),
                            target_lang: m.bubble.target_lang.clone(),
                            starred: true,
                            ..Default::default()
                        }];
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
                        m.wake.send();
                    });
                    let first = check_window(&model, Mode::Minimal, "minimal-markdown-first", cx).await;
                    model.update(cx, |m, _| {
                        m.bubble.cards[0].text = m.bubble.cards[0].text.replace("甲结果", "乙结果");
                        m.wake.send();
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
                    m.wake.send();
                });
                check_window(&model, Mode::Settings, &format!("settings-{tab:?}"), cx).await;
                if tab == SettingsTab::Services {
                    check_service_reordering(&model, cx).await;
                    check_model_picker(&model, cx).await;
                }
                if tab == SettingsTab::About {
                    let verify = crate::selection::verify_clipboard_copy(format!(
                        "v{} ({})  /  Windows {}  /  MIT License",
                        env!("CARGO_PKG_VERSION"),
                        env!("GLOSYN_GIT_HASH"),
                        std::env::consts::ARCH
                    ));
                    pointer(WM_LBUTTONDOWN, 1, 485., 158.);
                    pointer(WM_LBUTTONUP, 0, 485., 158.);
                    wait_for(cx, "copy version feedback", |cx| {
                        model
                            .read(cx)
                            .notice
                            .as_ref()
                            .is_some_and(|n| n.text == "版本信息已复制" && !n.error)
                    })
                    .await;
                    verify();
                    check_window(&model, Mode::Settings, "version-copied", cx).await;
                    wait_for(cx, "copy feedback expires", |cx| {
                        model.read(cx).notice.is_none()
                    })
                    .await;
                }
            }
            model.update(cx, |m, _| {
                let s = m.settings_ui.as_mut().unwrap();
                s.draft.fullscreen_dnd = !s.draft.fullscreen_dnd;
                s.draft.ui_scale = 1.22;
                s.tab = SettingsTab::General;
                m.wake.send();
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
            click(32., 110.);
            press("escape", cx);
            wait_for(cx, "Escape resumes editing the same draft", |cx| {
                model.read(cx).settings_ui.as_ref().is_some_and(|s| {
                    s.tab == SettingsTab::General && !s.confirm_discard && s.has_unsaved_changes()
                })
            })
            .await;
            press("escape", cx);
            check_window(&model, Mode::Settings, "confirm-continue", cx).await;
            click(220., 236.);
            wait_for(cx, "continue editing", |cx| {
                model
                    .read(cx)
                    .settings_ui
                    .as_ref()
                    .is_some_and(|s| !s.confirm_discard && s.has_unsaved_changes())
            })
            .await;
            press("escape", cx);
            check_window(&model, Mode::Settings, "confirm-discard", cx).await;
            click(135., 236.);
            check_window(&model, Mode::Minimal, "return-to-mini", cx).await;
            assert_eq!(hwnd, platform::main_window());
            assert!(model.read_with(cx, |m, _| m.settings_ui.is_none()));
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
            let badge_pos = crate::screen::cursor_position().unwrap();
            let badge_previous = platform::foreground_window();
            model.update(cx, |m, _| {
                m.show_selection_badge("warm badge".into(), badge_pos, badge_previous);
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
            let pos = crate::screen::cursor_position().unwrap();
            let previous = platform::foreground_window();
            model.update(cx, |m, _| {
                m.show_selection_badge("hello".into(), pos, previous)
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
            assert_ne!(platform::main_window(), platform::foreground_window());
            model.update(cx, |m, _| {
                let revision = m.window_revision;
                m.show_selection_badge("world".into(), pos, previous);
                assert_eq!(m.window_revision, revision);
                assert_eq!(m.badge.text, "world");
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
            let frame = image::RgbaImage::from_pixel(monitor.width, monitor.height, color);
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
            check_local_snip(&model, sample.unwrap(), cx).await;
            model.update(cx, |m, _| {
                m.quitting = true;
                m.wake.send();
            });
            result.set(true);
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
                        m.wake.send();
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
                m.wake.send();
            });
            result.set(true);
        })
        .detach();
    });
    assert!(passed.get());
}
