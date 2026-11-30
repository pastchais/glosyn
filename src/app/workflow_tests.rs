use super::*;
use egui::{Event, Key, Modifiers as EguiMods, PointerButton, RawInput, Rect};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

fn frame(app: &mut GlosynApp, modifiers: EguiMods, mut events: Vec<Event>) -> egui::FullOutput {
    let releases: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Key {
                key,
                physical_key,
                modifiers,
                pressed: true,
                ..
            } => Some(Event::Key {
                key: *key,
                physical_key: *physical_key,
                modifiers: *modifiers,
                pressed: false,
                repeat: false,
            }),
            _ => None,
        })
        .collect();
    events.extend(releases);
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 740.0))),
        modifiers,
        events,
        ..Default::default()
    };
    app.ctx.clone().run(input, |ctx| match app.mode {
        Mode::Bubble => crate::ui::draw_bubble(app, ctx),
        Mode::Minimal => crate::ui::draw_minimal(app, ctx),
        Mode::Settings => crate::ui::draw_settings(app, ctx),
        _ => unreachable!(),
    })
}

fn label_position(output: &egui::FullOutput, label: &str) -> Pos2 {
    output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            let labels: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                })
                .collect();
            panic!("missing label {label} in {labels:?}")
        })
}

fn pointer(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: EguiMods::NONE,
    }
}

fn click(app: &mut GlosynApp, pos: Pos2) {
    frame(
        app,
        EguiMods::NONE,
        vec![Event::PointerMoved(pos), pointer(pos, true)],
    );
    frame(app, EguiMods::NONE, vec![pointer(pos, false)]);
}

#[test]
fn settings_add_drag_remove_and_restore_custom_service_order() {
    let mut app = GlosynApp::for_test(egui::Context::default());
    app.mode = Mode::Settings;
    let mut state = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
    state.tab = SettingsTab::Services;
    state.draft.services.order = vec![Service::Google.name(), Service::OpenAI.name()];
    app.settings_ui = Some(state);
    let out = frame(&mut app, EguiMods::NONE, vec![]);
    click(&mut app, label_position(&out, "添加自定义服务"));
    let custom = &mut app.settings_ui.as_mut().unwrap().draft.services.custom[0];
    custom.api.base_url = "http://localhost:11434/v1".into();
    custom.api.model = "sample".into();
    let added = custom.id;
    let service = Service::Custom(added);
    frame(&mut app, EguiMods::NONE, vec![]);
    let grip = |s| {
        app.ctx
            .read_response(egui::Id::new(("service-grip", s)))
            .unwrap()
            .rect
    };
    let start = grip(service).center();
    let end = grip(Service::Google).center_top();
    frame(
        &mut app,
        EguiMods::NONE,
        vec![Event::PointerMoved(start), pointer(start, true)],
    );
    frame(&mut app, EguiMods::NONE, vec![Event::PointerMoved(end)]);
    frame(&mut app, EguiMods::NONE, vec![pointer(end, false)]);
    let state = app.settings_ui.as_ref().unwrap();
    assert_eq!(
        state.draft.services.order,
        [
            service.name(),
            Service::Google.name(),
            Service::OpenAI.name()
        ]
    );
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("settings.json");
    config::save_to(&state.draft, &path).unwrap();
    assert_eq!(
        config::load_from(&path)
            .unwrap()
            .unwrap()
            .services
            .active()
            .next(),
        Some(service)
    );

    let out = frame(&mut app, EguiMods::NONE, vec![]);
    click(&mut app, label_position(&out, "移除服务"));
    let draft = &app.settings_ui.as_ref().unwrap().draft;
    assert!(draft.services.resolve(&service.name()).is_none());
    assert!(!draft.service_enabled(&service.name()));
    assert!(!draft.services.order.contains(&service.name()));
    assert_eq!(
        config::load_from(&path)
            .unwrap()
            .unwrap()
            .services
            .resolve(&service.name()),
        Some(service)
    );
}

fn key_event(key: Key, modifiers: EguiMods) -> Event {
    Event::Key {
        key,
        physical_key: None,
        modifiers,
        pressed: true,
        repeat: false,
    }
}

fn copied(output: &egui::FullOutput) -> Option<&str> {
    output
        .platform_output
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        })
}

#[test]
fn both_windows_use_recorded_copy_bindings_and_preserve_native_copy() {
    let mut app = GlosynApp::for_test(egui::Context::default());
    for (service, text) in [(Service::Google, "first"), (Service::OpenAI, "second")] {
        let mut card = CardState::new(service);
        card.text = text.into();
        card.finished = true;
        app.bubble.cards.push(card);
    }
    let ctrl_shift = EguiMods::CTRL | EguiMods::SHIFT;
    assert_eq!(
        copied(&frame(&mut app, ctrl_shift, vec![Event::Copy])),
        Some("first")
    );
    assert_eq!(
        copied(&frame(&mut app, EguiMods::CTRL, vec![Event::Copy])),
        None
    );

    app.mode = Mode::Settings;
    let mut state = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
    state.tab = SettingsTab::Hotkeys;
    state.recording = Some(config::HK_APP_COPY_PRIMARY.into());
    app.settings_ui = Some(state);
    frame(
        &mut app,
        EguiMods::ALT,
        vec![key_event(Key::J, EguiMods::ALT)],
    );
    app.settings_ui.as_mut().unwrap().recording = Some(config::HK_APP_COPY_NUMBERED.into());
    frame(
        &mut app,
        EguiMods::ALT,
        vec![key_event(Key::Num1, EguiMods::ALT)],
    );
    app.settings = app.settings_ui.take().unwrap().draft;
    assert_eq!(app.settings.hotkeys.app.copy_primary, "Alt+J");
    assert_eq!(
        app.settings.hotkeys.numbered_copy(9).as_deref(),
        Some("Alt+9")
    );
    app.mode = Mode::Bubble;
    assert_eq!(
        copied(&frame(&mut app, ctrl_shift, vec![Event::Copy])),
        None
    );
    assert_eq!(
        copied(&frame(
            &mut app,
            EguiMods::CTRL,
            vec![key_event(Key::Num2, EguiMods::CTRL)]
        )),
        None
    );
    assert_eq!(
        copied(&frame(
            &mut app,
            EguiMods::ALT,
            vec![key_event(Key::Num2, EguiMods::ALT)]
        )),
        Some("second")
    );
    for mode in [Mode::Bubble, Mode::Minimal] {
        app.mode = mode;
        app.minimal.text = "first".into();
        app.settings
            .hotkeys
            .set_enabled(config::HK_APP_COPY_PRIMARY, true);
        assert_eq!(
            copied(&frame(
                &mut app,
                EguiMods::ALT,
                vec![key_event(Key::J, EguiMods::ALT)]
            )),
            Some("first")
        );
        app.settings
            .hotkeys
            .set_enabled(config::HK_APP_COPY_PRIMARY, false);
        assert_eq!(
            copied(&frame(
                &mut app,
                EguiMods::ALT,
                vec![key_event(Key::J, EguiMods::ALT)]
            )),
            None
        );
    }
}

#[test]
fn naming_button_shows_the_style_and_copies_the_full_identifier() {
    let mut app = GlosynApp::for_test(egui::Context::default());
    app.bubble.source = "get user configuration".into();
    frame(&mut app, EguiMods::NONE, vec![]);
    let out = frame(&mut app, EguiMods::NONE, vec![]);
    let pos = label_position(&out, "小驼峰");
    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("getUserConfiguration"))));
    frame(
        &mut app,
        EguiMods::NONE,
        vec![Event::PointerMoved(pos), pointer(pos, true)],
    );
    assert_eq!(
        copied(&frame(&mut app, EguiMods::NONE, vec![pointer(pos, false)])),
        Some("getUserConfiguration")
    );
}

async fn receive_request(listener: &TcpListener) -> (TcpStream, String, serde_json::Value) {
    let mut socket = BufReader::new(listener.accept().await.unwrap().0);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(socket.read_line(&mut headers).await.unwrap() > 0);
    }
    let headers = headers.to_ascii_lowercase();
    let len = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut body = vec![0; len];
    socket.read_exact(&mut body).await.unwrap();
    (
        socket.into_inner(),
        headers,
        serde_json::from_slice(&body).unwrap(),
    )
}

#[test]
fn editing_hiding_and_opening_settings_invalidate_previous_ocr() {
    let ctx = egui::Context::default();
    for action in ["edit", "hide", "settings"] {
        let mut app = GlosynApp::for_test(ctx.clone());
        app.bubble.source = "new text".into();
        app.snip.busy = true;
        app.bubble.recognizing = true;
        let seq = app.next_capture_seq();
        match action {
            "edit" => app.on_source_edited(),
            "hide" => app.request_hide(&ctx),
            _ => app.open_settings(&ctx),
        }
        let mode = app.mode;
        app.handle_app_event(
            &ctx,
            AppEvent::Ocr {
                seq,
                result: Ok("old result".into()),
            },
        );
        assert_eq!(app.mode, mode);
        assert_eq!(app.bubble.source, "new text");
        assert!(!app.snip.busy);
    }
}

#[test]
fn settings_draft_survives_reopen_and_a_panel_shortcut_until_discarded() {
    let ctx = egui::Context::default();
    let mut app = GlosynApp::for_test(ctx.clone());
    app.open_settings(&ctx);
    app.settings_ui.as_mut().unwrap().draft.glossary = "unsaved".into();
    app.open_settings(&ctx);
    assert_eq!(app.visible_settings().unwrap().draft.glossary, "unsaved");
    app.apply_hotkey(&ctx, HotkeyAction::Panel);
    assert_eq!(app.mode, Mode::Bubble);
    assert!(app.visible_settings().is_none());
    app.open_settings(&ctx);
    assert_eq!(app.visible_settings().unwrap().draft.glossary, "unsaved");
    app.close_settings(&ctx);
    assert!(app.settings_ui.is_none());
}

#[test]
fn truncated_model_stream_yields_failure_and_minimal_uses_the_other_service() {
    let mut app = GlosynApp::for_test(egui::Context::default());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    app.settings.history_enabled = false;
    app.settings.services.enabled.clear();
    let high = app.settings.services.add_custom();
    let low = app.settings.services.add_custom();
    for (idx, s) in app.settings.services.custom.iter_mut().enumerate() {
        s.api.base_url = format!("http://{addr}/v1");
        s.api.model = idx.to_string();
    }
    app.mode = Mode::Minimal;
    app.runtime = Some(runtime);
    app.start_translation("test phrase".into(), "en".into(), "fr".into());
    let rt = app.runtime.take().unwrap();
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async {
            let mut sockets = HashMap::new();
            for _ in 0..2 {
                let (socket, _, json) = receive_request(&listener).await;
                sockets.insert(json["model"].as_str().unwrap().to_owned(), socket);
            }
            let mut first = sockets.remove("0").unwrap();
            first.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n").await.unwrap();
            first.shutdown().await.unwrap();
            drop(first);
            while !app.bubble.cards[0].finished {
                let event = app.run_rx.recv().await.unwrap();
                app.handle_run_event(event);
            }
            assert_eq!(app.bubble.cards[0].service, high);
            assert!(app.bubble.cards[0].error.is_some());
            assert_eq!(app.bubble.cards[0].text, "partial");
            assert!(app.minimal.text.is_empty());
            let mut second = sockets.remove("1").unwrap();
            second.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"complete\"}}]}\n\ndata: [DONE]").await.unwrap();
            second.shutdown().await.unwrap();
            drop(second);
            while !app.bubble.cards[1].finished {
                let event = app.run_rx.recv().await.unwrap();
                app.handle_run_event(event);
            }
            assert!(app.bubble.cards[1].error.is_none());
            assert_eq!(app.minimal.service, Some(low));
            assert_eq!(app.minimal.text, "complete");
        }).await.unwrap();
    });
}

#[test]
fn custom_models_route_independent_requests_and_prefer_the_highest_ranked_result() {
    let mut app = GlosynApp::for_test(egui::Context::default());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = listener.local_addr().unwrap();
    app.runtime = Some(runtime);
    app.mode = Mode::Minimal;
    app.settings.history_enabled = false;
    app.settings.services.enabled.clear();
    let low = app.settings.services.add_custom();
    let high = app.settings.services.add_custom();
    for (i, service) in app.settings.services.custom.iter_mut().enumerate() {
        service.name = format!("translator {i}");
        service.api.base_url = format!("http://{address}/v1");
        service.api.model = format!("model-{i}");
    }
    app.settings.services.custom[1]
        .api
        .base_url
        .push_str("/chat/completions/");
    app.settings.services.move_service(&high.name(), 0);
    let edits = HashMap::from([(high.name(), "test-key".into())]);
    app.credentials = app.credentials.with_edits(&edits, &HashSet::new());
    app.start_translation("two words".into(), "en".into(), "zh-HANS".into());
    assert_eq!(
        app.bubble
            .cards
            .iter()
            .map(|c| c.service)
            .collect::<Vec<_>>(),
        [high, low]
    );
    let rt = app.runtime.take().unwrap();
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async {
            let mut sockets = HashMap::new();
            for _ in 0..2 {
                let (socket, headers, body) = receive_request(&listener).await;
                assert!(headers.starts_with("post /v1/chat/completions http/1.1"));
                let model = body["model"].as_str().unwrap();
                assert_eq!(body["messages"][1]["content"], "two words");
                assert_eq!(body["stream"], true);
                assert_eq!(headers.contains("authorization: bearer test-key"), model == "model-1");
                sockets.insert(model.to_owned(), socket);
            }
            for (model, service, text) in [("model-0", low, "lower"), ("model-1", high, "preferred")] {
                let mut socket = sockets.remove(model).unwrap();
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n");
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
                loop {
                    let event = app.run_rx.recv().await.unwrap();
                    let done = matches!(event, RunEvent::Done {service: s, ..} if s == service);
                    assert!(!matches!(event, RunEvent::Failed {..}), "{event:?}");
                    app.handle_run_event(event);
                    if done { break; }
                }
                assert_eq!(app.minimal.service, Some(service));
                assert_eq!(app.minimal.text, text);
            }
        }).await.expect("local models completed");
    });
}
