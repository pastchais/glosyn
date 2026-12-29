use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

fn offline_app() -> GlosynApp {
    let mut app = GlosynApp::for_test();
    app.runtime = Some(tokio::runtime::Runtime::new().unwrap());
    app.settings.history_enabled = false;
    app.settings.services.enabled = vec![Service::Dictionary.name()];
    app
}

#[test]
fn local_session_blocks_requests_and_writes_then_restores_the_next_query() {
    let mut app = offline_app();
    let runtime = app.runtime.as_ref().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    app.settings.services.enabled.clear();
    let service = app.settings.services.add_custom();
    app.settings.services.custom[0].api.base_url = format!("{endpoint}/v1");
    app.settings.services.custom[0].api.model = "loopback".into();
    app.settings.history_enabled = true;
    app.settings.disk_cache_enabled = true;
    app.settings.hedged_minimal_enabled = true;
    app.settings.online_pronunciation = true;
    app.settings.anki.enabled = true;
    app.settings.anki.endpoint = endpoint;
    let settings = app.settings.clone();
    let history = crate::history::history_path();
    let files = [
        crate::history::wal_path_for(&history),
        history,
        config::translation_cache_path(),
        config::settings_path(),
    ];
    let snapshot = || files.each_ref().map(|path| std::fs::read(path).ok());
    let before = snapshot();
    app.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::LocalSession(Some(
        uuid::Uuid::new_v4(),
    ))));
    app.mode = Mode::Minimal;
    app.prewarm_engines();
    app.start_translation("ephemeral".into(), "en".into(), "zh-HANS".into());
    let result = app.primary_card().unwrap();
    assert_eq!(result.service, Service::Dictionary);
    assert!(result.text.contains("短暂"));
    let run_id = result.run_id;
    assert!(!app.online_pronunciation());
    assert!(!app.has_deferred_services());
    app.expand_minimal_to_bubble();
    app.retry_card(service);
    app.refine_card(service, "改写".into());
    app.toggle_current_star();
    assert!(!app.save_result_term(Service::Dictionary, run_id, "ephemeral", "短暂"));
    app.test_anki_connection();
    app.sync_vocabulary_anki();
    app.check_updates();
    assert!(matches!(app.update_state, UpdateState::Idle));
    app.on_source_edited("private text".into());
    app.submit();
    assert!(
        app.bubble.cards[0]
            .error
            .as_ref()
            .unwrap()
            .contains("本机词典")
    );
    assert!(app.active_run.is_none() && app.translation_handles.is_empty());
    assert!(app.prewarm_handle.is_none() && app.lexical_handle.is_none());
    assert!(!app.translation_cache_loaded && !app.translation_cache.is_dirty());
    assert!(!app.anki_syncing && !app.anki_testing && !app.history_dirty);
    app.persist_translation_cache_on_exit();
    app.close_panel();
    assert!(!app.local_only() && app.online_pronunciation());
    assert!(app.bubble.source.is_empty() && app.bubble.cards.is_empty());
    assert_eq!(app.settings, settings);
    assert_eq!(snapshot(), before);
    app.runtime.as_ref().unwrap().block_on(async {
        assert!(
            tokio::time::timeout(Duration::from_millis(120), listener.accept())
                .await
                .is_err()
        );
    });
    app.start_translation("ordinary query".into(), "en".into(), "zh-HANS".into());
    app.runtime.as_ref().unwrap().block_on(async {
        let (_, _, request) =
            tokio::time::timeout(Duration::from_secs(4), receive_request(&listener))
                .await
                .unwrap();
        assert_eq!(request["messages"][1]["content"], "ordinary query");
    });
}

#[test]
fn local_session_keeps_unsaved_normal_history_separate_from_local_results() {
    let mut app = GlosynApp::for_test();
    app.settings.history_enabled = true;
    app.mode = Mode::Bubble;
    app.active_run = Some(TranslationRun::fixture(42, "previous", "en", "zh-HANS"));
    let mut card = CardState::new(Service::Google);
    card.run_id = 42;
    card.finished = true;
    card.text = "之前".into();
    app.bubble.cards.push(card);
    app.history_dirty = true;
    app.history_busy = true;
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    assert!(app.active_run.is_none() && app.bubble.cards.is_empty());
    app.history_busy = false;
    app.open_with_text("ephemeral".into(), false);
    assert!(app.primary_text().unwrap().contains("短暂"));
    assert!(app.history_writer.is_none());
    app.close_panel();
    app.flush_history().unwrap();
    assert_eq!(app.history.entries.len(), 1);
    assert_eq!(app.history.entries[0].source, "previous");
    assert_eq!(app.history.entries[0].translation, "之前");
}

#[test]
fn local_session_cancels_inflight_service_and_anki_network_tasks() {
    let mut app = offline_app();
    let runtime = app.runtime.as_ref().unwrap().handle().clone();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    app.settings.anki.enabled = true;
    app.settings.anki.endpoint = endpoint.clone();
    let service = app.settings.services.add_custom();
    app.settings.services.custom[0].api.base_url = format!("{endpoint}/v1");
    app.settings.services.custom[0].api.model = "loopback".into();
    app.open_settings();
    app.test_anki_connection();
    app.test_service(service);
    let mut sockets = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), async {
            let first = receive_request(&listener).await.0;
            let second = receive_request(&listener).await.0;
            [first, second]
        })
        .await
        .unwrap()
    });
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    assert!(!app.anki_testing && !app.anki_syncing);
    assert!(
        !app.settings_ui
            .as_ref()
            .unwrap()
            .tests
            .values()
            .any(|state| state.running)
    );
    runtime.block_on(async {
        for socket in &mut sockets {
            let mut buffer = [0u8; 1];
            let result =
                tokio::time::timeout(Duration::from_secs(2), socket.read(&mut buffer)).await;
            assert!(matches!(result, Ok(Ok(0) | Err(_))));
        }
    });
}

#[test]
fn local_session_does_not_discard_unfinished_bilingual_work() {
    let mut app = offline_app();
    app.open_with_text("ephemeral".into(), false);
    let left = app.bubble.cards[0].run_id;
    app.panel_blocker = Some("双语修改尚未复制。");
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    assert!(!app.local_only());
    assert_eq!(app.bubble.cards[0].run_id, left);
    assert!(app.notice.as_ref().unwrap().text.contains("双语修改"));
    app.panel_blocker = None;
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    assert!(app.local_only());
}

#[test]
fn local_session_rejects_cancelled_anki_completion_after_returning_online() {
    let mut app = offline_app();
    app.anki_syncing = true;
    let generation = app.anki_generation;
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    app.end_local_session();
    let previous = app.anki_status.clone();
    app.anki_syncing = true;
    app.anki_testing = true;
    app.handle_app_event(AppEvent::AnkiSynced {
        generation,
        result: Err("过期状态".into()),
    });
    app.handle_app_event(AppEvent::AnkiTested {
        generation,
        endpoint: String::new(),
        result: Err("过期测试".into()),
    });
    assert!(app.anki_syncing && app.anki_testing);
    assert_eq!(app.anki_status, previous);
}

#[test]
fn local_session_never_replays_queued_selection_into_an_ordinary_panel() {
    let mut app = offline_app();
    app.settings.pin_follow_selection = true;
    let resident = app.attach_test_resident();
    let receive = |app: &GlosynApp| app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let session = uuid::Uuid::new_v4();
    resident
        .send_resident(ResidentToUi::LocalSession(Some(session)))
        .unwrap();
    app.handle_app_event(receive(&app));
    assert!(app.local_only());
    let selection = |source: &str| ResidentToUi::FollowSelection {
        text: source.into(),
        source_hwnd: 0,
    };
    resident.send_resident(selection("private text")).unwrap();
    let late = receive(&app);
    app.end_local_session();
    app.show_bubble(Some("ordinary".into()));
    app.submit();
    app.bubble.pinned = true;
    assert!(app.pin_follow_active());
    app.handle_app_event(late);
    assert_eq!(app.bubble.source, "ordinary");
    resident
        .send_resident(ResidentToUi::LocalSession(None))
        .unwrap();
    app.handle_app_event(receive(&app));
    resident.send_resident(selection("example")).unwrap();
    app.handle_app_event(receive(&app));
    assert_eq!(app.bubble.source, "example");
}

#[test]
fn local_session_cancelled_selection_releases_private_capture_and_ends_session() {
    let mut app = GlosynApp::for_test();
    app.mode = Mode::Hidden;
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    app.selection_cancel = Some(selection::CaptureCancellation::default());
    app.handle_app_event(AppEvent::Selection {
        seq: app.capture_seq,
        result: Err(selection::CaptureError::Cancelled),
        target: None,
    });
    assert!(app.selection_cancel.is_none());
    assert!(!app.local_only());
    assert!(app.unfinished_work().is_none());
}

#[test]
fn local_session_clears_private_badge_in_single_process_mode() {
    let mut app = GlosynApp::for_test();
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    app.mode = Mode::Badge;
    app.badge = Some(BadgeState {
        selection: BadgeSelection::new(0, Some("private text".into())),
        frame: platform::NativeBadgeFrame::micro_for_test(0, 0, 30),
        expires: Instant::now() + BADGE_LIFETIME,
        anchor: (0, 0),
        scale: 1.0,
    });
    app.end_local_session();
    assert_eq!(app.mode, Mode::Hidden);
    assert!(app.badge.is_none());
}

#[test]
fn flashcard_command_loads_existing_history_only_on_normal_use() {
    let mut app = GlosynApp::for_test();
    app.settings.context_vocab_enabled = true;
    let mut stored = HistoryStore::default();
    stored.record(HistoryEntry {
        source: "ephemeral".into(),
        target_lang: "zh-HANS".into(),
        translation: "短暂".into(),
        starred: true,
        ..Default::default()
    });
    stored.save_to(&crate::history::history_path()).unwrap();
    app.history_loaded = false;
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    app.run_slash_action(crate::slash::SlashAction::Flash);
    assert!(!app.history_loaded && !app.bubble.pending_flashcard);
    app.end_local_session();
    app.show_bubble(None);
    app.run_slash_action(crate::slash::SlashAction::Flash);
    assert!(app.history_loaded && app.bubble.pending_flashcard);
    assert_eq!(app.flashcard_deck(1)[0].source, "ephemeral");
}

#[test]
fn disabled_learning_commands_target_their_switch_without_automatic_sync() {
    for (command, target) in [
        ("/flash", SettingsTarget::Vocabulary),
        ("/anki", SettingsTarget::Anki),
    ] {
        let mut app = GlosynApp::for_test();
        app.on_source_edited(command.into());
        app.submit();
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(app.mode, Mode::Settings);
        assert_eq!(ui.target, Some(target));
        assert!(!ui.draft.context_vocab_enabled && !ui.draft.anki.enabled);
        app.apply_instant_setting(|settings| match target {
            SettingsTarget::Vocabulary => settings.context_vocab_enabled = true,
            SettingsTarget::Anki => settings.anki.enabled = true,
            _ => unreachable!(),
        });
        app.close_settings();
        app.drain_events();
        assert_eq!(app.mode, Mode::Bubble);
        assert_eq!(
            app.bubble.source,
            if command == "/anki" { "" } else { command }
        );
        assert!(app.pending_translation().is_none());
        assert!(!app.anki_syncing && !app.anki_testing && !app.bubble.pending_flashcard);
        assert_ne!(
            app.settings.context_vocab_enabled,
            app.settings.anki.enabled
        );
    }
}

#[test]
fn local_session_covers_ocr_retries_and_cancels_late_capture() {
    let mut app = GlosynApp::for_test();
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    app.mode = Mode::Bubble;
    app.snip.text_only = true;
    let recognize = |seq| AppEvent::Ocr {
        seq,
        result: Ok("hello".into()),
    };
    app.handle_app_event(recognize(app.capture_seq));
    assert!(app.bubble.local_ocr && app.local_only());
    app.submit();
    assert_eq!(app.primary_card().unwrap().service, Service::Dictionary);
    app.hide_for_snip();
    assert!(app.local_only());
    app.snip.return_mode = Mode::Hidden;
    let stale = app.capture_seq;
    app.cancel_snip();
    app.handle_app_event(recognize(stale));
    assert!(!app.local_only());
    assert!(app.bubble.source.is_empty() && app.minimal.ocr_text.is_none());
    assert!(app.runtime.is_none());
}

fn test_cache_key(text: &str, service: Service, settings: &Settings) -> QueryKey {
    QueryKey::new(
        &Request {
            text: text.into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            translation_only: false,
            polish: false,
        },
        service,
        settings,
    )
}

#[test]
fn follow_selection_updates_minimal_source_without_unpinning_or_repositioning() {
    let mut app = offline_app();
    app.settings.pin_follow_selection = true;
    app.mode = Mode::Minimal;
    app.minimal.pinned = true;
    app.window_position = Some((80, 120));

    app.follow_selected_text("  hello  ".into(), 0);

    assert_eq!(app.bubble.source, "hello");
    assert!(app.minimal.pinned);
    assert_eq!(app.window_position, Some((80, 120)));
}

#[test]
fn follow_selection_skips_pending_duplicates_and_protects_edits_and_recovery() {
    let mut app = GlosynApp::for_test();
    app.runtime = Some(
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap(),
    );
    app.settings.history_enabled = false;
    app.settings.pin_follow_selection = true;
    app.settings.services.enabled = vec![Service::Google.name()];
    app.mode = Mode::Bubble;
    app.bubble.pinned = true;
    app.follow_selected_text("first".into(), 0);
    let next = app.next_run_id;
    app.follow_selected_text("  first ".into(), 0);
    assert_eq!(app.next_run_id, next);
    app.follow_selected_text("second".into(), 0);
    assert_eq!(app.next_run_id, next + 1);
    app.clipboard_restoring = true;
    app.follow_selected_text("third".into(), 0);
    assert_eq!(app.bubble.source, "second");
    app.clipboard_restoring = false;
    app.bubble.composing = true;
    app.follow_selected_text("third".into(), 0);
    assert_eq!(app.bubble.source, "second");
    app.bubble.composing = false;
    app.on_source_edited("manual".into());
    app.follow_selected_text("third".into(), 0);
    assert_eq!(app.bubble.source, "manual");
    assert!(app.bubble.dirty && app.bubble.pinned);
    assert_eq!(app.next_run_id, next + 1);
}

#[test]
fn follow_selection_skips_a_clean_duplicate_result() {
    let mut app = offline_app();
    app.settings.pin_follow_selection = true;
    app.mode = Mode::Bubble;
    app.bubble.pinned = true;
    app.bubble.source = "hello".into();
    let mut card = CardState::new(Service::Google);
    card.text = "你好".into();
    card.finished = true;
    app.bubble.cards.push(card);
    let next_run_id = app.next_run_id;

    app.follow_selected_text(" hello ".into(), 0);

    assert_eq!(app.next_run_id, next_run_id);
    assert_eq!(app.bubble.source, "hello");
}

#[test]
fn scene_target_keeps_the_language_pair_native_direction() {
    let mut app = offline_app();
    app.settings.language_pair = Some(crate::languages::LanguagePair {
        native: "zh-HANS".into(),
        foreign: "en".into(),
    });
    app.bubble.active_scene = Some(crate::translate::scene::AppScene {
        app_name: "custom.exe".into(),
        label: "custom".into(),
        llm_profile: None,
        target_language: Some("fr".into()),
        strip_code_comments: None,
        flatten_newlines: None,
        replacement_policy: crate::config::ReplacementPolicy::Auto,
        is_custom: true,
    });

    app.start_translation("你好".into(), "auto".into(), String::new());

    assert_eq!(app.bubble.target_lang, "en");
}

#[test]
fn minimal_mode_falls_through_when_the_first_online_service_fails() {
    let mut app = offline_app();
    app.settings.history_enabled = false;
    app.settings.services.enabled = vec![Service::Google.name(), Service::YoudaoWeb.name()];
    app.mode = Mode::Minimal;
    app.start_translation("hello".into(), "auto".into(), String::new());
    assert!(app.translation_handles.contains_key(&Service::Google));
    assert!(!app.translation_handles.contains_key(&Service::YoudaoWeb));
    assert!(app.has_deferred_services());
    assert!(app.minimal.loading);

    let run_id = app
        .bubble
        .cards
        .iter()
        .find(|card| card.service == Service::Google)
        .unwrap()
        .run_id;
    app.handle_run_event(RunEvent::Failed {
        run_id,
        service: Service::Google,
        message: "offline".into(),
        partial: String::new(),
    });
    assert!(app.translation_handles.contains_key(&Service::YoudaoWeb));
    assert!(!app.has_deferred_services());
    assert!(app.minimal.loading && app.minimal.error.is_none());
}

#[test]
fn minimal_mixed_echo_dispatches_the_next_deferred_service() {
    let mut app = offline_app();
    app.settings.history_enabled = false;
    app.settings.services.enabled = vec![Service::Google.name(), Service::YoudaoWeb.name()];
    app.mode = Mode::Minimal;
    app.start_translation("i need 爱你".into(), "auto".into(), String::new());
    let run_id = app
        .bubble
        .cards
        .iter()
        .find(|card| card.service == Service::Google)
        .unwrap()
        .run_id;
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::Google,
        result: Box::new(translate::ProviderResult {
            text: "i need 爱你".into(),
            detected_lang: "zh-HANS".into(),
            ..Default::default()
        }),
    });
    assert!(app.minimal.loading && app.minimal.error.is_none());
    assert!(app.primary_text().is_none());
    assert!(app.translation_handles.contains_key(&Service::YoudaoWeb));
}

#[test]
fn minimal_cache_hit_defers_uncached_services_until_the_panel_expands() {
    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.services.enabled = vec![Service::Google.name(), Service::YoudaoWeb.name()];
    let request = Request {
        text: "hello".into(),
        source_lang: "auto".into(),
        target_lang: "zh-HANS".into(),
        translation_only: false,
        polish: false,
    };
    let key = QueryKey::new(&request, Service::YoudaoWeb, &app.settings);
    app.translation_cache.insert(
        key,
        &translate::ProviderResult {
            text: "你好".into(),
            detected_lang: "en".into(),
            ..Default::default()
        },
    );
    app.mode = Mode::Minimal;
    app.start_translation("hello".into(), "auto".into(), String::new());
    assert_eq!(app.primary_text(), Some("你好"));
    assert!(!app.minimal.loading);
    assert!(!app.translation_handles.contains_key(&Service::Google));
    assert!(app.has_deferred_services());
    app.expand_minimal_to_bubble();
    assert!(app.translation_handles.contains_key(&Service::Google));
    assert!(!app.has_deferred_services());
}

#[test]
fn selected_minimal_translation_survives_compare_expand_and_collapse() {
    let mut app = offline_app();
    app.mode = Mode::Minimal;
    app.minimal.pinned = true;
    app.bubble.source = "hello".into();
    for (service, translation) in [(Service::Google, "你好"), (Service::IndexTranslate, "您好")]
    {
        let mut card = CardState::new(service);
        card.text = translation.into();
        card.finished = true;
        app.bubble.cards.push(card);
    }
    let next = app.next_run_id;
    app.choose_primary(Service::IndexTranslate);
    app.expand_minimal_to_bubble();
    assert!(app.bubble.pinned);
    assert_eq!(app.primary_text(), Some("您好"));
    app.collapse_bubble_to_minimal();
    assert!(app.minimal.pinned);
    assert_eq!(app.minimal_text(), "您好");
    assert_eq!(app.next_run_id, next);
    assert!(app.translation_handles.is_empty());
}

fn minimal_hedge_app(services: &[Service], history: bool) -> GlosynApp {
    let mut app = GlosynApp::for_test();
    app.runtime = Some(
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap(),
    );
    app.settings.history_enabled = history;
    app.settings.hedged_minimal_enabled = true;
    app.settings.services.enabled = services.iter().map(|service| service.name()).collect();
    app.settings.services.order = std::iter::once(Service::Dictionary)
        .chain(services.iter().copied())
        .map(|service| service.name())
        .collect();
    let edits = std::collections::HashMap::from([(
        crate::keys::DEEPL_KEY.to_owned(),
        "test-key".to_owned(),
    )]);
    app.credentials = app
        .credentials
        .with_edits(&edits, &std::collections::HashSet::new());
    app.mode = Mode::Minimal;
    app
}

fn minimal_hedge_run_id(app: &GlosynApp, service: Service) -> u64 {
    app.bubble
        .cards
        .iter()
        .find(|card| card.service == service)
        .unwrap()
        .run_id
}

fn hedge_card(app: &GlosynApp, service: Service) -> &CardState {
    app.bubble
        .cards
        .iter()
        .find(|card| card.service == service)
        .unwrap()
}

#[test]
fn minimal_hedge_dictionary_events_cannot_finish_the_online_race() {
    for success in [false, true] {
        let mut app = minimal_hedge_app(
            &[Service::Dictionary, Service::Google, Service::DeepL],
            false,
        );
        app.start_translation("hello".into(), "en".into(), "zh-HANS".into());
        let run_id = minimal_hedge_run_id(&app, Service::Google);
        assert_eq!(
            app.active_run
                .as_ref()
                .unwrap()
                .hedge
                .as_ref()
                .unwrap()
                .backup,
            Service::DeepL
        );
        let event = if success {
            RunEvent::Done {
                run_id,
                service: Service::Dictionary,
                result: Box::new(translate::ProviderResult {
                    text: "问候".into(),
                    ..Default::default()
                }),
            }
        } else {
            RunEvent::Failed {
                run_id,
                service: Service::Dictionary,
                message: String::new(),
                partial: String::new(),
            }
        };
        app.handle_run_event(event);
        assert!(!hedge_card(&app, Service::Google).is_terminal());
        app.handle_run_event(RunEvent::Done {
            run_id,
            service: Service::Google,
            result: Box::new(translate::ProviderResult {
                text: "你好".into(),
                ..Default::default()
            }),
        });
        assert_eq!(hedge_card(&app, Service::Google).text, "你好");
    }
}

#[test]
fn minimal_hedge_repeated_query_retains_a_routable_backup() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], false);
    for _ in 0..2 {
        app.start_translation("hello".into(), "en".into(), "zh-HANS".into());
    }
    let run_id = minimal_hedge_run_id(&app, Service::Google);
    assert_eq!(app.active_run.as_ref().unwrap().id, run_id);
    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::DeepL,
    });
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::DeepL,
        result: Box::new(translate::ProviderResult {
            text: "你好".into(),
            ..Default::default()
        }),
    });
    assert_eq!(app.primary_text(), Some("你好"));
    assert!(hedge_card(&app, Service::Google).is_terminal());
    assert!(!app.minimal.loading);
}

#[test]
fn minimal_hedge_expand_before_started_event_cannot_dispatch_backup_twice() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], false);
    app.start_translation("hello".into(), "en".into(), "zh-HANS".into());
    let run = app.active_run.as_ref().unwrap();
    let run_id = run.id;
    let control = run.hedge.as_ref().unwrap().control.clone();
    assert!(control.try_start_backup());
    app.expand_minimal_to_bubble();
    assert!(!app.translation_handles.contains_key(&Service::DeepL));
    assert!(!control.cancel_backup());
    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::DeepL,
    });
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::DeepL,
        result: Box::new(translate::ProviderResult {
            text: "你好".into(),
            ..Default::default()
        }),
    });
    assert!(hedge_card(&app, Service::Google).is_terminal());
    assert_eq!(app.primary_text(), Some("你好"));
}

#[test]
fn minimal_hedge_turning_off_during_delay_keeps_a_sequential_fallback() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], false);
    app.start_translation("hello".into(), "en".into(), "zh-HANS".into());
    let run = app.active_run.as_ref().unwrap();
    let control = run.hedge.as_ref().unwrap().control.clone();
    let run_id = run.id;
    app.settings.hedged_minimal_enabled = false;
    app.refresh_active_run_settings();
    assert!(!control.try_start_backup());
    assert!(!app.translation_handles.contains_key(&Service::DeepL));
    app.handle_run_event(RunEvent::Failed {
        run_id,
        service: Service::Google,
        message: "offline".into(),
        partial: String::new(),
    });
    assert!(app.translation_handles.contains_key(&Service::DeepL));
}

#[test]
fn minimal_hedge_disabled_backup_is_not_dispatched_on_expand() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], false);
    app.start_translation("hello".into(), "en".into(), "zh-HANS".into());
    let run_id = minimal_hedge_run_id(&app, Service::Google);
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::Google,
        result: Box::new(translate::ProviderResult {
            text: "你好".into(),
            ..Default::default()
        }),
    });
    app.settings.services.enabled = vec![Service::Google.name()];
    app.refresh_active_run_settings();
    app.expand_minimal_to_bubble();
    assert!(!app.translation_handles.contains_key(&Service::DeepL));
    assert!(
        !app.bubble
            .cards
            .iter()
            .any(|card| card.service == Service::DeepL)
    );
}

#[test]
fn minimal_hedge_expanded_in_flight_only_retires_the_other_candidate() {
    let mut app = minimal_hedge_app(
        &[Service::Google, Service::DeepL, Service::IndexTranslate],
        false,
    );
    app.start_translation("hello".into(), "en".into(), "zh-HANS".into());
    let run_id = minimal_hedge_run_id(&app, Service::Google);
    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::DeepL,
    });
    app.expand_minimal_to_bubble();
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::DeepL,
        result: Box::new(translate::ProviderResult {
            text: "你好".into(),
            ..Default::default()
        }),
    });
    assert!(hedge_card(&app, Service::Google).is_terminal());
    assert!(!hedge_card(&app, Service::IndexTranslate).is_terminal());
    assert!(hedge_card(&app, Service::DeepL).complete());
}

#[test]
fn enabling_history_during_a_query_does_not_persist_earlier_input() {
    config::isolate_data_dir();
    let mut app = offline_app();
    app.start_translation("hello".into(), "en".into(), "zh-HANS".into());
    let run_id = minimal_hedge_run_id(&app, Service::Dictionary);
    app.settings.history_enabled = true;
    app.refresh_active_run_settings();
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::Dictionary,
        result: Box::new(translate::ProviderResult {
            text: "你好".into(),
            ..Default::default()
        }),
    });
    app.flush_history().unwrap();
    assert!(app.history.entries.is_empty());
    assert!(app.translation_cache.is_empty());
}

#[test]
fn vocabulary_sync_during_a_history_edit_cannot_use_the_previous_snapshot() {
    let mut app = offline_app();
    app.settings.anki.enabled = true;
    app.history_busy = true;
    app.sync_vocabulary_anki();
    assert!(!app.anki_syncing);
    assert!(
        app.notice
            .as_ref()
            .is_some_and(|notice| notice.text.contains("历史"))
    );
}

#[test]
fn minimal_hedge_primary_fast_win_never_retries_backup_from_deferred() {
    let mut app = minimal_hedge_app(
        &[Service::Google, Service::DeepL, Service::IndexTranslate],
        false,
    );
    app.start_translation("hello".into(), "auto".into(), String::new());
    let run_id = minimal_hedge_run_id(&app, Service::Google);
    assert_eq!(
        app.active_run
            .as_ref()
            .unwrap()
            .hedge
            .as_ref()
            .unwrap()
            .backup,
        Service::DeepL
    );
    assert_eq!(
        app.active_run.as_ref().unwrap().deferred_services,
        vec![Service::IndexTranslate],
        "hedge backup must not remain in the normal deferred cascade"
    );
    assert!(!app.translation_handles.contains_key(&Service::DeepL));

    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::Google,
    });
    app.handle_run_event(RunEvent::Streaming {
        run_id,
        service: Service::Google,
        offset: 0,
        text: "你好".into(),
    });
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::Google,
        result: Box::new(translate::ProviderResult {
            text: "你好".into(),
            detected_lang: "en".into(),
            ..Default::default()
        }),
    });

    assert!(!app.translation_handles.contains_key(&Service::DeepL));
    assert!(
        !app.translation_handles
            .contains_key(&Service::IndexTranslate)
    );
    assert!(
        !app.bubble
            .cards
            .iter()
            .any(|card| card.service == Service::DeepL)
    );
    assert_eq!(app.minimal.service, Some(Service::Google));
    assert_eq!(
        app.active_run.as_ref().unwrap().deferred_services,
        vec![Service::IndexTranslate]
    );
}

#[test]
fn minimal_hedge_backup_started_does_not_suppress_later_primary_stream_winner() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], true);
    app.start_translation("hello".into(), "auto".into(), String::new());
    let run_id = minimal_hedge_run_id(&app, Service::Google);

    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::Google,
    });
    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::DeepL,
    });
    assert!(!hedge_card(&app, Service::Google).is_terminal());
    assert!(!hedge_card(&app, Service::DeepL).is_terminal());

    app.handle_run_event(RunEvent::Streaming {
        run_id,
        service: Service::Google,
        offset: 0,
        text: "主胜".into(),
    });
    assert!(!hedge_card(&app, Service::Google).is_terminal());
    assert_eq!(hedge_card(&app, Service::Google).text, "主胜");
    assert!(!hedge_card(&app, Service::Google).is_suppressed());
    assert!(hedge_card(&app, Service::DeepL).is_terminal());
    assert!(hedge_card(&app, Service::DeepL).is_suppressed());

    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::Google,
        result: Box::new(translate::ProviderResult {
            text: "主胜".into(),
            detected_lang: "en".into(),
            ..Default::default()
        }),
    });
    assert_eq!(app.minimal.service, Some(Service::Google));
    assert!(hedge_card(&app, Service::Google).complete());

    let request = app.active_run.as_ref().unwrap().request.clone();
    let settings = app.active_run.as_ref().unwrap().settings.clone();
    let winner_key = QueryKey::new(&request, Service::Google, &settings);
    let loser_key = QueryKey::new(&request, Service::DeepL, &settings);
    assert!(app.translation_cache.get(winner_key).is_some());
    assert!(app.translation_cache.get(loser_key).is_none());
}

#[test]
fn minimal_hedge_whitespace_primary_stream_keeps_backup_winner_visible() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], true);
    app.start_translation("hello".into(), "auto".into(), String::new());
    let run_id = minimal_hedge_run_id(&app, Service::Google);

    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::Google,
    });
    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::DeepL,
    });
    app.handle_run_event(RunEvent::Streaming {
        run_id,
        service: Service::Google,
        offset: 0,
        text: " \n".into(),
    });
    assert!(
        !hedge_card(&app, Service::Google).is_terminal(),
        "whitespace must not decide the hedge winner"
    );
    assert!(
        !hedge_card(&app, Service::DeepL).is_terminal(),
        "whitespace must not hide the still-running backup card"
    );

    app.handle_run_event(RunEvent::Streaming {
        run_id,
        service: Service::DeepL,
        offset: 0,
        text: "备选".into(),
    });
    assert!(hedge_card(&app, Service::Google).is_terminal());
    assert_eq!(hedge_card(&app, Service::DeepL).text, "备选");
    assert!(!hedge_card(&app, Service::DeepL).is_terminal());

    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::DeepL,
        result: Box::new(translate::ProviderResult {
            text: "备选".into(),
            detected_lang: "en".into(),
            ..Default::default()
        }),
    });
    let backup = hedge_card(&app, Service::DeepL);
    assert!(backup.complete() && !backup.is_suppressed());
    assert_eq!(backup.text, "备选");
    assert_eq!(app.minimal.service, Some(Service::DeepL));
    assert!(hedge_card(&app, Service::Google).is_suppressed());

    let request = app.active_run.as_ref().unwrap().request.clone();
    let settings = app.active_run.as_ref().unwrap().settings.clone();
    let winner_key = QueryKey::new(&request, Service::DeepL, &settings);
    let loser_key = QueryKey::new(&request, Service::Google, &settings);
    assert!(app.translation_cache.get(winner_key).is_some());
    assert!(app.translation_cache.get(loser_key).is_none());
}

#[test]
fn minimal_hedge_exhausted_failure_terminalizes_every_started_card() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], false);
    app.start_translation("hello".into(), "auto".into(), String::new());
    let run_id = minimal_hedge_run_id(&app, Service::Google);

    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::Google,
    });
    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::DeepL,
    });
    app.handle_run_event(RunEvent::Failed {
        run_id,
        service: Service::Google,
        message: "primary down".into(),
        partial: String::new(),
    });

    let primary = hedge_card(&app, Service::Google);
    assert!(primary.is_terminal() && !primary.streaming);
    assert_eq!(primary.error.as_deref(), Some("primary down"));
    let backup = hedge_card(&app, Service::DeepL);
    assert!(
        backup.is_terminal() && !backup.streaming,
        "started backup card must not remain streaming after hedge exhaustion"
    );
    assert!(backup.is_suppressed());
    assert!(!app.minimal.loading);
    assert!(!app.translation_handles.contains_key(&Service::DeepL));
}

#[test]
fn minimal_hedge_stop_backup_cancels_the_shared_supervisor() {
    let mut app = minimal_hedge_app(&[Service::Google, Service::DeepL], false);
    app.start_translation("hello".into(), "auto".into(), String::new());
    let run_id = minimal_hedge_run_id(&app, Service::Google);

    app.handle_run_event(RunEvent::Started {
        run_id,
        service: Service::DeepL,
    });
    app.handle_run_event(RunEvent::Streaming {
        run_id,
        service: Service::DeepL,
        offset: 0,
        text: "备选".into(),
    });
    assert!(app.translation_handles.contains_key(&Service::Google));
    app.stop_card(Service::DeepL);

    assert!(!app.translation_handles.contains_key(&Service::Google));
    assert!(!app.translation_handles.contains_key(&Service::DeepL));
    let backup = hedge_card(&app, Service::DeepL);
    assert!(backup.is_terminal() && !backup.streaming);
    assert_eq!(backup.error.as_deref(), Some("已停止生成"));
}

#[test]
fn hidden_dismiss_badge_command_keeps_ui_closed() {
    let mut app = offline_app();
    app.mode = Mode::Hidden;
    let revision = app.window_revision;
    app.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::DismissBadge));
    assert_eq!(app.mode, Mode::Hidden);
    assert_eq!(
        app.window_revision, revision,
        "hidden dismiss must not reveal a window"
    );
    assert!(app.whats_new.is_none());
}

fn finish_dictionary(app: &mut GlosynApp) {
    let job = app
        .translation_handles
        .remove(&Service::Dictionary)
        .unwrap();
    app.runtime.as_ref().unwrap().block_on(job).unwrap();
    while let Ok(event) = app.run_rx.try_recv() {
        app.handle_run_event(event);
    }
}

#[test]
fn retry_card_finishes_in_minimal_after_collapse() {
    let mut app = offline_app();
    app.open_with_text("hello".into(), false);
    finish_dictionary(&mut app);
    app.retry_card(Service::Dictionary);
    app.collapse_bubble_to_minimal();
    finish_dictionary(&mut app);
    assert!(!app.minimal.loading);
    assert_eq!(app.minimal.service, Some(Service::Dictionary));
    assert!(app.minimal.dictionary.is_some());
}

#[test]
fn regular_polish_retry_reuses_the_original_request_intent() {
    let mut app = GlosynApp::for_test();
    app.runtime = Some(tokio::runtime::Runtime::new().unwrap());
    app.settings.history_enabled = false;
    app.settings.services.enabled = vec![Service::IndexTranslate.name()];
    app.bubble.source = "/polish hello".into();
    app.bubble.dirty = true;

    app.submit();

    let initial = app.active_run.as_ref().unwrap().request.clone();
    assert!(initial.polish);
    app.retry_card(Service::IndexTranslate);

    let retried = &app.active_run.as_ref().unwrap().request;
    assert!(retried.polish);
    assert_eq!(retried.text, initial.text);
    assert_eq!(retried.source_lang, initial.source_lang);
    assert_eq!(retried.target_lang, initial.target_lang);
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(32))]

    #[test]
    fn unavailable_runtime_retry_preserves_saved_result_until_it_can_start(
        text in "[\\p{L}\\p{N}]{1,80}",
        minimal in proptest::prelude::any::<bool>(),
        retries in 1usize..8,
    ) {
        use proptest::prelude::*;
        let mut app = GlosynApp::for_test();
        app.settings.history_enabled = false;
        app.load_history_entry(HistoryEntry {
            source: "hello".into(), translation: text.clone(), service: "dictionary".into(),
            ..Default::default()
        });
        if minimal { app.collapse_bubble_to_minimal(); }
        for _ in 0..retries {
            app.retry_card(Service::Dictionary);
            prop_assert_eq!(&app.bubble.cards[0].text, &text);
            prop_assert!(app.bubble.cards[0].finished && !app.bubble.cards[0].streaming);
            prop_assert!(app.active_run.is_none() && !app.minimal.loading);
            prop_assert!(app.viewing_saved_translation());
            prop_assert!(app.notice.as_ref().is_some_and(|n| n.error && n.text.contains("异步运行时")));
        }
        app.runtime = Some(tokio::runtime::Runtime::new().unwrap());
        app.retry_card(Service::Dictionary);
        finish_dictionary(&mut app);
        prop_assert!(!app.bubble.cards[0].text.is_empty());
        prop_assert!(app.bubble.cards[0].finished && !app.bubble.cards[0].streaming);
        prop_assert!(!app.viewing_saved_translation());
    }
}

#[test]
fn explicit_card_retry_records_a_previously_deleted_translation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.history_writer =
        Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
    app.open_with_text("hello".into(), false);
    finish_dictionary(&mut app);
    assert!(
        app.edit_history_at(&path, |h| h.remove("hello", "zh-HANS"))
            .unwrap()
    );
    app.history_writer =
        Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
    app.retry_card(Service::Dictionary);
    finish_dictionary(&mut app);
    app.flush_history().unwrap();
    assert!(
        HistoryStore::try_load_from(&path)
            .unwrap()
            .lookup("hello", "zh-HANS")
            .is_some()
    );
}

#[test]
fn a_skipped_offline_sentence_has_a_terminal_message() {
    let mut app = offline_app();
    app.open_with_text("The motor is running at full speed.".into(), true);
    finish_dictionary(&mut app);
    assert!(app.bubble.cards[0].is_suppressed());
    assert!(!app.minimal.loading && app.minimal.error.is_some());
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(32))]

    #[test]
    fn dictionary_never_translates_fragments_of_a_long_non_dictionary_query(
        whitespace in proptest::sample::select(vec![" ", "\t", "\n", "\u{3000}"]),
        gap in 1_800usize..3_600,
        tail in proptest::sample::select(vec!["world", "unfindablewordxyz"]),
        minimal in proptest::prelude::any::<bool>(),
    ) {
        use proptest::prelude::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut app = offline_app();
        app.settings.history_enabled = true;
        app.history_writer = Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
        let source = format!("hello{}{tail}", whitespace.repeat(gap));
        app.open_with_text(source.clone(), minimal);
        finish_dictionary(&mut app);
        app.flush_history().unwrap();
        prop_assert!(app.bubble.cards[0].is_suppressed(), "a word fragment was presented as the full translation");
        prop_assert!(app.minimal_text().is_empty());
        prop_assert!(app.bubble.lexical.is_none() && app.minimal.dictionary.is_none());
        prop_assert!(HistoryStore::try_load_from(&path).unwrap().lookup(&source, "zh-HANS").is_none());

        app.history_writer = Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
        app.open_with_text("hello".into(), minimal);
        finish_dictionary(&mut app);
        app.flush_history().unwrap();
        prop_assert!(!app.bubble.cards[0].text.is_empty());
        prop_assert!(app.bubble.cards[0].dictionary.is_some());
        prop_assert!(HistoryStore::try_load_from(&path).unwrap().lookup("hello", "zh-HANS").is_some());
    }
}

#[test]
fn busy_updater_parks_an_expired_timer() {
    let mut app = offline_app();
    app.mode = Mode::Hidden;
    app.settings.update.auto_check = true;
    app.updates.as_mut().unwrap().expire_for_test();
    app.update_state = crate::updater::UpdateState::Checking;
    app.drain_events();
    assert!(app.next_deadline().is_none_or(|due| due > Instant::now()));
    app.update_state = crate::updater::UpdateState::Idle;
    assert!(app.next_deadline().is_some_and(|due| due <= Instant::now()));
}

#[test]
fn hidden_prewarm_does_not_consume_the_next_visible_update_notice() {
    let mut app = offline_app();
    app.mode = Mode::Hidden;
    app.settings.update.set_policy(config::UpdatePolicy::Notify);
    app.updates = Some(session::Session::new(&app.settings.update, |_| {
        panic!("unexpected network")
    }));
    let UpdateState::ReadyToRestart { info, .. } = ready_update_for_test() else {
        unreachable!()
    };
    let state = UpdateState::Available(info);
    app.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::UpdateState {
        feedback: app.updates.as_ref().unwrap().feedback(&state, false),
        state: Box::new(state.clone()),
    }));
    app.drain_events();
    assert!(app.notice.is_none());
    assert_eq!(
        app.updates.as_ref().unwrap().feedback(&state, false),
        session::Feedback::NewVersion
    );
    app.mode = Mode::Minimal;
    app.drain_events();
    assert!(app.notice.as_ref().unwrap().text.contains("v99.0.0"));
    assert_eq!(
        app.updates.as_ref().unwrap().feedback(&state, false),
        session::Feedback::Silent
    );
}

#[test]
fn automatic_update_notifies_visible_readers_without_interrupting_work() {
    for mode in [Mode::Minimal, Mode::Bubble, Mode::Settings] {
        let mut app = offline_app();
        app.mode = mode;
        app.settings.update.set_policy(config::UpdatePolicy::Notify);
        let mut resident =
            session::Session::new(&app.settings.update, |_| panic!("unexpected update task"));
        let UpdateState::ReadyToRestart { info, .. } = ready_update_for_test() else {
            unreachable!()
        };
        let pipe = app.attach_test_resident();
        let event = |resident: &session::Session| {
            let state = UpdateState::Available(info.clone());
            AppEvent::ResidentCommand(ResidentToUi::UpdateState {
                feedback: resident.feedback(&state, false),
                state: Box::new(state),
            })
        };
        app.handle_app_event(event(&resident));
        app.drain_events();
        assert_eq!(app.mode, mode);
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|notice| notice.text.contains(&info.tag))
        );
        let Some(UiToResident::UpdateNoticeShown(tag)) = pipe.receive().unwrap().1 else {
            panic!("expected the visible panel to acknowledge the update");
        };
        assert_eq!(tag, info.tag);
        resident.acknowledge_notice(tag);
        app.notice = None;
        app.handle_app_event(event(&resident));
        app.drain_events();
        assert!(app.notice.is_none());
        let mut reopened = offline_app();
        reopened.mode = mode;
        reopened
            .settings
            .update
            .set_policy(config::UpdatePolicy::Notify);
        reopened.handle_app_event(event(&resident));
        reopened.drain_events();
        assert!(reopened.notice.is_none());
        app.notify("未保存的修改".into(), true);
        app.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::UpdateState {
            state: Box::new(UpdateState::Available(info.clone())),
            feedback: session::Feedback::NewVersion,
        }));
        app.drain_events();
        assert_eq!(app.notice.as_ref().unwrap().text, "未保存的修改");
    }
}

#[test]
fn auto_check_failure_is_retained_until_next_check_and_ready_update_is_preserved() {
    use crate::updater::UpdateState;

    let mut app = offline_app();
    app.update_state = UpdateState::Checking;
    app.handle_app_event(AppEvent::Update(UpdateEvent::Checked {
        seq: 0,
        result: Err("网络不可达".into()),
    }));
    match &app.update_state {
        UpdateState::Failed { message, info, .. } => {
            assert_eq!(message, "网络不可达");
            assert!(info.is_none());
        }
        other => panic!("expected retained Failed state, got {other:?}"),
    }
    assert!(app.notice.is_none());

    // Subsequent check result overwrites retained error
    app.update_state = UpdateState::Checking;
    app.handle_app_event(AppEvent::Update(UpdateEvent::Checked {
        seq: 0,
        result: Ok(None),
    }));
    assert!(matches!(app.update_state, UpdateState::UpToDate { .. }));

    // ReadyToRestart must not be clobbered by a due automatic check timer
    app.settings.update.auto_check = true;
    app.updates.as_mut().unwrap().expire_for_test();
    app.update_state = ready_update_for_test();
    assert!(app.next_deadline().is_none_or(|due| due > Instant::now()));
    let UpdateState::ReadyToRestart { info, staged } = ready_update_for_test() else {
        unreachable!()
    };
    app.update_state = UpdateState::Failed {
        message: "安装失败".into(),
        info: Some(info),
        staged: Some(staged),
    };
    app.drain_events();
    assert!(matches!(
        app.update_state,
        UpdateState::Failed {
            staged: Some(_),
            ..
        }
    ));
    assert!(app.next_deadline().is_none_or(|due| due > Instant::now()));
}

#[test]
fn canceling_download_restores_available_and_ignores_stale_events() {
    use crate::updater::{DownloadPhase, DownloadProgress, ReleaseInfo, StagedUpdate, UpdateState};

    let mut app = offline_app();
    let info = ReleaseInfo {
        tag: "v99.0.0".into(),
        version: "99.0.0".into(),
        prerelease: false,
        published_at: String::new(),
        html_url: String::new(),
        notes: String::new(),
        asset_url: Some("https://example.invalid/Glosyn.zip".into()),
        asset_name: "Glosyn.zip".into(),
        asset_size: Some(8 * 1024 * 1024),
        sums_name: None,
        inline_asset_sha256: None,
        inline_exe_sha256: None,
        signed_manifest: None,
    };
    app.update_state = UpdateState::Downloading {
        info: info.clone(),
        progress: DownloadProgress::initial(info.asset_size),
    };

    app.cancel_update_download();
    assert!(matches!(app.update_state, UpdateState::Available(ref i) if i.tag == "v99.0.0"));

    app.handle_app_event(AppEvent::Update(UpdateEvent::Progress {
        seq: 0,
        progress: DownloadProgress {
            phase: DownloadPhase::Downloading,
            downloaded: 1024,
            total: info.asset_size,
            bytes_per_sec: Some(1024),
            source: "mirror".into(),
            attempt: 1,
            total_sources: 2,
        },
    }));
    app.handle_app_event(AppEvent::Update(UpdateEvent::Staged {
        seq: 0,
        result: Ok(StagedUpdate::invalid_for_test()),
    }));
    assert!(matches!(app.update_state, UpdateState::Available(ref i) if i.tag == "v99.0.0"));
}

#[test]
fn tray_download_progress_tracks_current_events_and_source_changes() {
    use crate::updater::{DownloadPhase, DownloadProgress, UpdateState};

    let mut app = offline_app();
    let UpdateState::ReadyToRestart { info, .. } = ready_update_for_test() else {
        unreachable!()
    };
    app.update_state = UpdateState::Downloading {
        info,
        progress: DownloadProgress::initial(Some(100)),
    };
    app.refresh_tray_state();
    assert_eq!(
        app.tray_menu_state.lock().unwrap().update_label.as_deref(),
        Some("正在下载 v99.0.0（0%）…")
    );

    for (seq, downloaded, total, label) in [
        (0, 75, Some(100), "正在下载 v99.0.0（75%）…"),
        (6, 90, Some(100), "正在下载 v99.0.0（75%）…"),
        (0, 80, None, "正在下载 v99.0.0…"),
        (0, 80, Some(0), "正在下载 v99.0.0…"),
        (0, 150, Some(100), "正在下载 v99.0.0（100%）…"),
        (0, 0, Some(200), "正在下载 v99.0.0（0%）…"),
        (0, 1, Some(200), "正在下载 v99.0.0（0%）…"),
    ] {
        app.handle_app_event(AppEvent::Update(UpdateEvent::Progress {
            seq,
            progress: DownloadProgress {
                phase: DownloadPhase::Downloading,
                downloaded,
                total,
                bytes_per_sec: Some(100),
                source: "mirror".into(),
                attempt: 1,
                total_sources: 2,
            },
        }));
        assert_eq!(
            app.tray_menu_state.lock().unwrap().update_label.as_deref(),
            Some(label),
            "seq={seq}, downloaded={downloaded}, total={total:?}"
        );
    }
}

fn start_test_ocr(app: &mut GlosynApp) {
    let monitor = screen::MonitorInfo {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
        work_x: 0,
        work_y: 0,
        work_width: 800,
        work_height: 600,
        scale: 1.,
        is_primary: true,
    };
    app.start_ocr_from_snip(
        image::RgbaImage::new(20, 20),
        gpui_kit::point(10., 10.),
        &monitor,
    );
}

#[test]
fn text_only_ocr_waits_for_explicit_translation_and_discards_previous_results() {
    let mut app = offline_app();
    app.settings.ocr_minimal = Some(false);
    app.open_with_text("hello".into(), true);
    finish_dictionary(&mut app);
    app.settings.history_enabled = true;
    app.snip.text_only = true;
    start_test_ocr(&mut app);
    assert_eq!(app.mode, Mode::Minimal);
    let next_run = app.next_run_id;
    app.handle_app_event(AppEvent::Ocr {
        seq: app.capture_seq,
        result: Ok("world".into()),
    });
    assert_eq!(app.minimal.ocr_text.as_deref(), Some("world"));
    assert!(!app.minimal.loading && !app.minimal.recognizing);
    assert!(app.active_run.is_none() && app.bubble.cards.is_empty());
    assert!(app.translation_handles.is_empty() && app.lexical_handle.is_none());
    assert!(app.bubble.source.is_empty() && app.bubble.last_edit.is_none());
    assert_eq!(app.next_run_id, next_run);
    assert!(!app.history_dirty && app.history.entries.is_empty() && app.history_writer.is_none());
    app.settings.history_enabled = false;
    app.translate_ocr_text();
    assert!(app.minimal.ocr_text.is_none());
    assert_eq!(app.next_run_id, next_run + 1);
    finish_dictionary(&mut app);
    assert_eq!(app.active_run.as_ref().unwrap().source, "world");
}

#[test]
fn text_only_ocr_expansion_cancellation_and_retry_never_start_a_translation() {
    for expand_first in [false, true] {
        let mut app = offline_app();
        app.snip.text_only = true;
        start_test_ocr(&mut app);
        let next_run = app.next_run_id;
        if expand_first {
            app.expand_minimal_to_bubble();
        }
        let text = "**Gate B12**\n09:35";
        app.handle_app_event(AppEvent::Ocr {
            seq: app.capture_seq,
            result: Ok(text.into()),
        });
        if !expand_first {
            app.expand_minimal_to_bubble();
        }
        assert_eq!(app.mode, Mode::Bubble);
        assert_eq!(app.bubble.source, text);
        assert!(app.translation_deadline().is_none());
        assert!(!app.bubble.dirty && app.bubble.last_edit.is_none());
        assert_eq!(app.next_run_id, next_run);
        assert!(app.active_run.is_none() && app.primary_card().is_none());
        app.on_source_edited("hello".into());
        app.set_source_language("en");
        app.set_target_language("zh-HANS");
        app.set_temp_llm_profile("formal");
        app.bubble.last_edit = Some(Instant::now() - Duration::from_secs(5));
        assert!(app.pending_translation().is_none());
        assert!(app.bubble.local_ocr && app.active_run.is_none());
        app.submit();
        finish_dictionary(&mut app);
        assert!(!app.bubble.local_ocr && app.primary_text().is_some());
    }
    let mut app = GlosynApp::for_test();
    app.snip.text_only = true;
    start_test_ocr(&mut app);
    let seq = app.capture_seq;
    app.handle_app_event(AppEvent::Ocr {
        seq,
        result: Err("OCR unavailable".into()),
    });
    app.retry_minimal();
    assert!(app.snip.text_only && app.snip.pending_capture.is_some());
    app.handle_app_event(AppEvent::Ocr {
        seq,
        result: Ok("late event".into()),
    });
    assert!(app.minimal.ocr_text.is_none() && app.active_run.is_none());
    app.begin_snip();
    assert!(!app.snip.text_only);
}

#[test]
fn minimal_retries_the_failed_operation_and_keeps_only_its_source() {
    let mut app = offline_app();
    app.settings.minimal_translation = true;
    app.open_with_text("hello".into(), true);
    finish_dictionary(&mut app);
    app.handle_app_event(AppEvent::Selection {
        seq: app.capture_seq,
        result: Err("selection unavailable".into()),
        target: None,
    });
    assert_eq!(app.minimal.retry, MinimalRetry::Selection);
    assert!(
        app.active_run.is_none() && app.bubble.source.is_empty() && app.minimal_text().is_empty()
    );

    app.open_with_text("hello".into(), true);
    start_test_ocr(&mut app);
    for result in [Ok(" ".into()), Err("OCR unavailable".into())] {
        app.handle_app_event(AppEvent::Ocr {
            seq: app.capture_seq,
            result,
        });
        assert_eq!(app.minimal.retry, MinimalRetry::Snip);
        assert!(
            app.minimal.error.is_some()
                && app.bubble.source.is_empty()
                && app.bubble.cards.is_empty()
        );
    }

    app.settings.services.enabled.clear();
    app.open_with_text("world".into(), true);
    assert_eq!(app.minimal.retry, MinimalRetry::Translate);
    assert!(app.minimal.error.is_some());
    app.settings
        .services
        .enabled
        .push(Service::Dictionary.name());
    app.retry_minimal();
    finish_dictionary(&mut app);
    assert_eq!(app.active_run.as_ref().unwrap().source, "world");
    assert!(!app.minimal_text().is_empty());
}

#[test]
fn cancelled_selection_never_opens_a_result_or_recovery_prompt() {
    let mut app = offline_app();
    let cancel = selection::CaptureCancellation::default();
    app.selection_cancel = Some(cancel.clone());
    let seq = app.capture_seq;
    app.request_hide();
    // Cancellation is checked before querying UIA or touching the clipboard.
    assert_eq!(
        selection::capture_selected_text_detailed(0, 0, &cancel),
        Err(selection::CaptureError::Cancelled)
    );
    assert_eq!(
        selection::capture_for_follow(0, 0, &cancel),
        Err(selection::CaptureError::Cancelled)
    );
    app.handle_app_event(AppEvent::Selection {
        seq,
        result: Ok("obsolete selection".into()),
        target: None,
    });
    app.handle_app_event(AppEvent::Selection {
        seq: app.capture_seq,
        result: Err(selection::CaptureError::Cancelled),
        target: None,
    });
    assert_eq!(app.mode, Mode::Hidden);
    assert!(app.bubble.source.is_empty());
    assert!(app.minimal.error.is_none());
}

#[test]
fn follow_capture_surfaces_clipboard_recovery_without_replacing_the_current_view() {
    let Some(mut clipboard) = selection::isolated_clipboard() else {
        return;
    };
    clipboard.set_text("synthetic latest clipboard").unwrap();
    let mut app = offline_app();
    app.settings.minimal_translation = true;
    app.mode = Mode::Bubble;
    app.bubble.source = "keep the current draft".into();
    let seq = app.capture_seq;

    app.handle_app_event(AppEvent::FollowCaptured {
        seq,
        source_hwnd: 0,
        result: Err(selection::prepare_recovery_for_test()),
    });

    assert_eq!(app.mode, Mode::Bubble);
    assert_eq!(app.bubble.source, "keep the current draft");
    assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
    assert!(selection::has_backup());
    app.discard_clipboard_backup();
    assert!(!selection::has_backup());

    app.request_hide();
    let seq = app.capture_seq;
    app.handle_app_event(AppEvent::FollowCaptured {
        seq,
        source_hwnd: 0,
        result: Err(selection::prepare_recovery_for_test()),
    });
    assert_eq!(app.mode, Mode::Minimal);
    assert_eq!(app.minimal.retry, MinimalRetry::Recovery);
    assert!(selection::has_backup());
    app.discard_clipboard_backup();
    assert!(!selection::has_backup());
}

#[test]
fn follow_capture_surfaces_recovery_after_successful_capture_warning() {
    let Some(mut clipboard) = selection::isolated_clipboard() else {
        return;
    };
    clipboard.set_text("synthetic latest clipboard").unwrap();
    let mut app = offline_app();
    app.settings.minimal_translation = true;
    app.mode = Mode::Bubble;
    app.bubble.source = "keep the current draft".into();
    let selection::CaptureError::RecoveryRequired(warning) = selection::prepare_recovery_for_test()
    else {
        panic!("expected a retained clipboard recovery backup");
    };
    let seq = app.capture_seq;

    app.handle_app_event(AppEvent::FollowCaptured {
        seq,
        source_hwnd: 0,
        result: Ok(selection::CaptureResult {
            text: "captured selection".into(),
            warning: Some(warning),
        }),
    });

    assert_eq!(app.mode, Mode::Bubble);
    assert_eq!(app.bubble.source, "keep the current draft");
    assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
    assert!(selection::has_backup());
    app.recover_clipboard();
    assert!(app.clipboard_restoring);
    let restored = app
        .event_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("visible follow panel should expose clipboard recovery");
    app.handle_app_event(restored);
    assert!(!selection::has_backup());

    app.mode = Mode::Hidden;
    let selection::CaptureError::RecoveryRequired(warning) = selection::prepare_recovery_for_test()
    else {
        panic!("expected a retained clipboard recovery backup");
    };
    let seq = app.capture_seq;
    app.handle_app_event(AppEvent::FollowCaptured {
        seq,
        source_hwnd: 0,
        result: Ok(selection::CaptureResult {
            text: "captured selection".into(),
            warning: Some(warning),
        }),
    });
    assert_eq!(app.mode, Mode::Minimal);
    assert_eq!(app.minimal.retry, MinimalRetry::Recovery);
    assert!(selection::has_backup());
    app.recover_clipboard();
    let restored = app
        .event_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("hidden follow should open a recovery action");
    app.handle_app_event(restored);
    assert!(!selection::has_backup());
    assert!(!app.clipboard_restoring);
}

#[test]
fn clipboard_recovery_does_not_disable_other_retry_operations() {
    let mut app = offline_app();
    app.minimal.retry = MinimalRetry::Recovery;
    assert!(!app.can_retry_minimal());
    let seq = app.capture_seq;
    app.retry_minimal();
    assert_eq!(app.capture_seq, seq);
    for retry in [MinimalRetry::Translate, MinimalRetry::Snip] {
        app.minimal.retry = retry;
        app.minimal.error = Some("unrelated failure".into());
        assert!(app.can_retry_minimal());
        app.handle_app_event(AppEvent::ClipboardRestored(Ok(())));
        assert_eq!(app.minimal.error.as_deref(), Some("unrelated failure"));
    }
}

#[test]
#[ignore = "opens a controlled copy-only window on an interactive Windows desktop"]
fn hidden_shortcut_captures_through_the_tray_clipboard_owner() {
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use windows::Win32::System::DataExchange::GetClipboardOwner;

    struct CopyWindow(Child);
    impl Drop for CopyWindow {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn pump_messages() {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    fn receive(app: &GlosynApp, timeout: Duration) -> AppEvent {
        let due = Instant::now() + timeout;
        loop {
            pump_messages();
            match app.event_rx.try_recv() {
                Ok(event) => return event,
                Err(std_mpsc::TryRecvError::Empty) => (),
                Err(err) => panic!("selection worker disconnected: {err}"),
            }
            assert!(Instant::now() < due, "selection event timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("hwnd");
    let previous = platform::foreground_window();
    let _clipboard_guard;
    let fixture = CopyWindow(Command::new("powershell.exe")
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW hides the helper's console.
        .args(["-NoProfile", "-STA", "-Command", r#"
            Add-Type -AssemblyName System.Windows.Forms
            $form = New-Object System.Windows.Forms.Form
            $form.Text = 'Glosyn clipboard regression'
            $form.KeyPreview = $true
            $other = New-Object System.Windows.Forms.Form
            $other.Text = 'Glosyn focus regression'
            $form.Add_Shown({
                $other.Show()
                $form.Activate()
                [IO.File]::WriteAllText($env:GLOSYN_TEST_HWND + '.other', $other.Handle.ToInt64().ToString())
                [IO.File]::WriteAllText($env:GLOSYN_TEST_HWND, $form.Handle.ToInt64().ToString())
            })
            $form.Add_KeyDown({ param($sender, $key)
                if ($key.Control -and $key.KeyCode -eq 'C') {
                    [IO.File]::WriteAllText($env:GLOSYN_TEST_HWND + '.copy', 'copy')
                    if ([IO.File]::Exists($env:GLOSYN_TEST_HWND + '.blur')) { $other.Activate() }
                    if (![IO.File]::Exists($env:GLOSYN_TEST_HWND + '.external')) {
                        if ([IO.File]::Exists($env:GLOSYN_TEST_HWND + '.delay')) {
                            $script:copyTimer = New-Object System.Windows.Forms.Timer
                            $script:copyTimer.Interval = 1500
                            $script:copyTimer.Add_Tick({
                                $script:copyTimer.Stop()
                                [Windows.Forms.Clipboard]::SetText('juice')
                                $script:copyTimer.Dispose()
                            })
                            $script:copyTimer.Start()
                        } else { [Windows.Forms.Clipboard]::SetText('juice') }
                    }
                    $key.Handled = $true
                }
            })
            [void]$form.ShowDialog()
        "#]).env("GLOSYN_TEST_HWND", &ready).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let hwnd = loop {
        if let Ok(s) = std::fs::read_to_string(&ready)
            && let Ok(hwnd) = s.parse::<isize>()
        {
            break hwnd;
        }
        assert!(Instant::now() < deadline, "copy-only window did not open");
        std::thread::sleep(Duration::from_millis(30));
    };

    _clipboard_guard = selection::preserve_clipboard_for_test(fixture.0.id());
    let other_hwnd = std::fs::read_to_string(ready.with_extension("other"))
        .unwrap()
        .parse::<isize>()
        .unwrap();
    let wait_for_copy = |app: &GlosynApp, scenario: &str| {
        let due = Instant::now() + Duration::from_secs(5);
        while !ready.with_extension("copy").exists() {
            pump_messages();
            if let Ok(AppEvent::Selection { result, .. }) = app.event_rx.try_recv() {
                panic!(
                    "{scenario}: capture completed before Ctrl+C: {:?}",
                    result.err()
                );
            }
            assert!(
                Instant::now() < due,
                "{scenario}: fixture did not receive Ctrl+C"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut app = offline_app();
    app.mode = Mode::Hidden;
    app.settings.minimal_translation = true;
    app.tray_popup_hwnd = platform::create_tray_popup_host();
    assert_ne!(app.tray_popup_hwnd, 0);
    assert_eq!(platform::main_window(), 0);
    assert_eq!(platform::window_process_id(hwnd), fixture.0.id());
    platform::focus_window(hwnd);
    assert_eq!(platform::foreground_window(), hwnd);
    assert!(selection::capture_via_uia_non_invasive(hwnd).is_none());
    let clipboard_text = || arboard::Clipboard::new().unwrap().get_text().ok();
    let before = clipboard_text();
    app.capture_selection();
    let event = receive(&app, Duration::from_secs(7));
    app.handle_app_event(event);
    assert_eq!(app.bubble.source, "juice");
    finish_dictionary(&mut app);
    assert!(
        app.minimal
            .dictionary
            .as_ref()
            .unwrap()
            .meanings
            .contains('汁')
    );
    assert_eq!(
        unsafe { GetClipboardOwner().unwrap() }.0 as isize,
        app.tray_popup_hwnd
    );
    assert!(
        clipboard_text() == before,
        "previous clipboard text was not restored"
    );
    std::fs::write(ready.with_extension("external"), "").unwrap();
    std::fs::remove_file(ready.with_extension("copy")).unwrap();
    assert!(platform::focus_window(hwnd));
    assert_eq!(platform::foreground_window(), hwnd);
    app.capture_selection();
    let due = Instant::now() + Duration::from_secs(5);
    while !ready.with_extension("copy").exists() {
        if let Ok(AppEvent::Selection { result, .. }) = app.event_rx.try_recv() {
            panic!("capture completed before the controlled copy: {result:?}");
        }
        assert!(Instant::now() < due, "fixture did not receive Ctrl+C");
        std::thread::sleep(Duration::from_millis(10));
    }
    let copied = |text: &str| arboard::Clipboard::new().unwrap().set_text(text).unwrap();
    copied("independent copy");
    let AppEvent::Selection {
        seq,
        result,
        target,
    } = receive(&app, Duration::from_secs(3))
    else {
        panic!("expected selection")
    };
    assert!(matches!(
        result,
        Err(selection::CaptureError::RecoveryRequired(_))
    ));
    assert!(selection::has_backup());
    assert_eq!(clipboard_text().as_deref(), Some("independent copy"));
    app.request_hide();
    app.handle_app_event(AppEvent::Selection {
        seq,
        result,
        target,
    });
    assert_eq!(
        app.mode,
        Mode::Minimal,
        "stale capture must still expose recovery"
    );
    assert_eq!(app.minimal.retry, MinimalRetry::Recovery);
    assert!(!app.can_retry_minimal());
    let seq = app.capture_seq;
    app.retry_minimal();
    assert_eq!(
        app.capture_seq, seq,
        "recovery must not start another capture"
    );
    app.activation_changed(true);
    app.activation_changed(false);
    assert_eq!(
        app.mode,
        Mode::Minimal,
        "recovery must survive loss of focus"
    );
    let previous_stamp = selection::ClipboardStamp::current();
    copied("newer independent copy");
    assert!(selection::recover_backup(app.tray_popup_hwnd, previous_stamp).is_err());
    assert_eq!(clipboard_text().as_deref(), Some("newer independent copy"));
    app.recover_clipboard();
    let restored = receive(&app, Duration::from_secs(3));
    app.handle_app_event(restored);
    assert!(!app.clipboard_restoring);
    assert!(!selection::has_backup());
    assert!(app.minimal.error.is_none());
    assert!(
        clipboard_text() == before,
        "original clipboard was not preserved"
    );

    // The fixture acknowledges Ctrl+C without changing the clipboard, just as
    // a window with no selection would. A timeout must not require recovery.
    assert!(platform::focus_window(hwnd));
    app.capture_selection();
    let AppEvent::Selection { result, .. } = receive(&app, Duration::from_secs(5)) else {
        panic!("expected selection timeout")
    };
    assert!(result.is_err());
    let left_backup = selection::has_backup();
    if left_backup {
        selection::discard_backup();
    }
    assert!(
        clipboard_text() == before,
        "original clipboard was not preserved"
    );
    assert!(
        !left_backup,
        "an unchanged clipboard must not block the next capture"
    );
    // Repeating a no-selection capture must fail normally, never at has_backup().
    assert!(platform::focus_window(hwnd));
    app.capture_selection();
    let AppEvent::Selection { result, .. } = receive(&app, Duration::from_secs(5)) else {
        panic!("expected repeated timeout")
    };
    assert!(matches!(result, Err(selection::CaptureError::Failed(_))));
    assert!(!selection::has_backup());

    // A gesture queued from a window that has since lost focus is ignored.
    assert!(platform::focus_window(other_hwnd));
    let seq = app.capture_seq;
    app.capture_selection_from(hwnd);
    assert_eq!(app.capture_seq, seq);
    assert!(platform::focus_window(hwnd));
    app.settings.hotkeys.excluded_apps = "powershell.exe".into();
    app.capture_selection_from(hwnd);
    assert_eq!(
        app.capture_seq, seq,
        "queued gestures must recheck exclusions"
    );
    app.settings.hotkeys.excluded_apps.clear();

    // Copies arriving after the text timeout still restore the original formats.
    std::fs::remove_file(ready.with_extension("external")).unwrap();
    std::fs::write(ready.with_extension("delay"), "").unwrap();
    for scenario in ["late", "cancel", "blur"] {
        std::fs::remove_file(ready.with_extension("copy")).unwrap();
        if scenario == "blur" {
            std::fs::write(ready.with_extension("blur"), "").unwrap();
        }
        assert!(platform::focus_window(hwnd));
        app.capture_selection_from(hwnd);
        wait_for_copy(&app, scenario);
        if scenario == "cancel" {
            app.request_hide();
        }
        let AppEvent::Selection {
            seq,
            result,
            target,
        } = receive(&app, Duration::from_secs(5))
        else {
            panic!("expected late-copy cleanup")
        };
        if scenario == "late" {
            assert!(
                matches!(result, Err(selection::CaptureError::Failed(_))),
                "late copy returned an unexpected result: {:?}",
                result.err()
            );
        } else {
            assert_eq!(result, Err(selection::CaptureError::Cancelled));
        }
        assert!(
            !selection::has_backup(),
            "{scenario} left a needless recovery"
        );
        assert!(
            clipboard_text() == before,
            "{scenario} lost the original clipboard"
        );
        app.handle_app_event(AppEvent::Selection {
            seq,
            result,
            target,
        });
        if scenario != "late" {
            assert_eq!(
                app.mode,
                Mode::Hidden,
                "cancelled captures must not reopen the panel"
            );
        }
    }
    std::fs::remove_file(ready.with_extension("delay")).unwrap();
    std::fs::remove_file(ready.with_extension("blur")).unwrap();

    // Cancellation after Ctrl+C without any clipboard change leaves no recovery.
    std::fs::write(ready.with_extension("external"), "").unwrap();
    std::fs::remove_file(ready.with_extension("copy")).unwrap();
    assert!(platform::focus_window(hwnd));
    app.capture_selection_from(hwnd);
    wait_for_copy(&app, "cancel without copy");
    app.request_hide();
    let event = receive(&app, Duration::from_secs(5));
    app.handle_app_event(event);
    assert_eq!(app.mode, Mode::Hidden);
    assert!(!selection::has_backup());
    assert!(
        clipboard_text() == before,
        "original clipboard was not preserved"
    );

    // Keeping a third-party copy clears recovery and permits the next capture.
    std::fs::remove_file(ready.with_extension("copy")).unwrap();
    assert!(platform::focus_window(hwnd));
    app.capture_selection_from(hwnd);
    wait_for_copy(&app, "keep external copy");
    app.request_hide();
    copied("keep this independent copy");
    let event = receive(&app, Duration::from_secs(3));
    app.handle_app_event(event);
    assert!(selection::has_backup());
    app.discard_clipboard_backup();
    assert!(!selection::has_backup());
    assert!(app.minimal.error.is_none());
    assert_eq!(
        clipboard_text().as_deref(),
        Some("keep this independent copy")
    );
    std::fs::remove_file(ready.with_extension("external")).unwrap();
    assert!(platform::focus_window(hwnd));
    app.capture_selection_from(hwnd);
    let event = receive(&app, Duration::from_secs(3));
    app.handle_app_event(event);
    assert_eq!(app.bubble.source, "juice");
    assert!(!selection::has_backup());
    assert_eq!(
        clipboard_text().as_deref(),
        Some("keep this independent copy")
    );
    finish_dictionary(&mut app);
    if previous != 0 && [hwnd, other_hwnd].contains(&platform::foreground_window()) {
        platform::focus_window(previous);
    }
}

fn finish_migration_lookup(app: &mut GlosynApp, source: &str) {
    let mut card = CardState::new(Service::Google);
    card.run_id = 42;
    card.finished = true;
    card.text = format!("译文 {source}");
    app.active_run = Some(TranslationRun::fixture(42, source, "en", "zh-HANS"));
    app.bubble.cards = vec![card];
    app.history_dirty = true;
    app.record_finished_history();
}

fn complete_history_task(app: &mut GlosynApp) {
    while app.history_busy {
        let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        app.handle_app_event(event);
    }
}

fn migrate_with_delayed_hotkey_confirmation(existing_writer: bool, fail: bool) {
    let mut app = GlosynApp::for_test();
    app.settings.history_enabled = true;
    app.settings.services.enabled.clear();
    let resident = app.attach_test_resident();
    let old = crate::history::history_path();
    let target = tempfile::tempdir().unwrap();
    let new = target.path().join("history.json");
    if fail {
        std::fs::write(&new, "{").unwrap();
    }
    config::save(&app.settings).unwrap();
    if existing_writer {
        finish_migration_lookup(&mut app, "before");
    }
    app.open_settings();
    let editor = app.settings_ui.as_mut().unwrap();
    editor.storage_draft.data_dir = target.path().display().to_string();
    editor.draft.hotkeys.panel = "Alt+F7".into();
    app.save_settings();
    complete_history_task(&mut app);
    assert!(matches!(
        resident.receive().unwrap().1,
        Some(UiToResident::PrepareHotkeys(_))
    ));
    finish_migration_lookup(&mut app, "during");
    app.finish_hotkey_change(Ok(()));
    complete_history_task(&mut app);
    assert_eq!(app.settings_ui.as_ref().unwrap().error.is_some(), fail);
    if fail {
        assert!(matches!(
            resident.receive().unwrap().1,
            Some(UiToResident::CancelHotkeys)
        ));
        assert_eq!(std::fs::read(&new).unwrap(), b"{");
    }
    finish_migration_lookup(&mut app, "after");
    app.flush_history().unwrap();
    drop(app);
    let restored = config::load().unwrap();
    assert_eq!(
        restored.hotkeys.panel,
        if fail { "Ctrl+Alt+A" } else { "Alt+F7" }
    );
    assert_eq!(
        &crate::history::history_path(),
        if fail { &old } else { &new }
    );
    let history = HistoryStore::load();
    assert_eq!(history.entries.len(), 2 + usize::from(existing_writer));
    for word in ["during", "after"] {
        assert_eq!(history.lookup(word, "zh-HANS").unwrap().lookup_count, 1);
    }
    if existing_writer {
        assert!(history.lookup("before", "zh-HANS").is_some());
    }
    if !fail {
        assert!(
            HistoryStore::try_load_from(&old)
                .unwrap()
                .lookup("after", "zh-HANS")
                .is_none()
        );
    }
}

#[test]
fn history_migration_includes_first_writer_created_during_hotkey_confirmation() {
    migrate_with_delayed_hotkey_confirmation(false, false);
}

#[test]
fn history_migration_rebinds_existing_writer_after_hotkey_confirmation() {
    migrate_with_delayed_hotkey_confirmation(true, false);
}

#[test]
fn history_migration_failure_releases_hotkeys_and_keeps_writing_old_directory() {
    migrate_with_delayed_hotkey_confirmation(true, true);
}

#[test]
fn history_migration_loads_unopened_history_before_moving_settings() {
    let mut app = GlosynApp::for_test();
    app.history_loaded = false;
    let mut saved = HistoryStore::default();
    saved.record(HistoryEntry {
        source: "saved".into(),
        translation: "保存".into(),
        starred: true,
        ..Default::default()
    });
    saved.save_to(&crate::history::history_path()).unwrap();
    let target = tempfile::tempdir().unwrap();
    app.open_settings();
    app.settings_ui.as_mut().unwrap().storage_draft.data_dir = target.path().display().to_string();
    app.save_and_close_settings();
    complete_history_task(&mut app);
    assert!(app.settings_ui.is_none());
    assert_eq!(config::data_dir(), target.path());
    assert!(
        HistoryStore::load()
            .lookup("saved", "zh-HANS")
            .unwrap()
            .starred
    );
}

#[test]
fn history_migration_releases_hotkeys_when_the_final_flush_fails() {
    let mut app = GlosynApp::for_test();
    let resident = app.attach_test_resident();
    app.settings.history_enabled = true;
    config::save(&app.settings).unwrap();
    let original = crate::history::history_path();
    let target = tempfile::tempdir().unwrap();
    app.open_settings();
    let editor = app.settings_ui.as_mut().unwrap();
    editor.draft.hotkeys.panel = "Alt+F7".into();
    editor.storage_draft.data_dir = target.path().display().to_string();
    app.save_and_close_settings();
    assert!(matches!(
        resident.receive().unwrap().1,
        Some(UiToResident::PrepareHotkeys(_))
    ));
    std::fs::create_dir(&original).unwrap();
    finish_migration_lookup(&mut app, "retry");
    app.finish_hotkey_change(Ok(()));
    complete_history_task(&mut app);
    assert!(app.settings_ui.as_ref().unwrap().error.is_some());
    assert!(matches!(
        resident.receive().unwrap().1,
        Some(UiToResident::CancelHotkeys)
    ));
    assert_eq!(crate::history::history_path(), original);
    assert!(!target.path().join("settings.json").exists());
    std::fs::remove_dir(&original).unwrap();
    app.flush_history().unwrap();
    assert!(HistoryStore::load().lookup("retry", "zh-HANS").is_some());
}

#[test]
fn history_writes_once_for_completed_and_interrupted_runs() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for outcome in ["finished", "interrupted", "deleted"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut app = offline_app();
        app.settings.history_enabled = true;
        let writes = Arc::new(AtomicUsize::new(0));
        let completed = writes.clone();
        app.history_writer = Some(
            HistoryWriter::new(path.clone(), app.history.clone(), move || {
                completed.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap(),
        );
        app.active_run = Some(TranslationRun::fixture(1, "sample", "en", "zh-HANS"));
        for service in [Service::Google, Service::IndexTranslate] {
            let mut card = CardState::new(service);
            card.run_id = 1;
            app.bubble.cards.push(card);
        }
        let done = |service, text: &str| RunEvent::Done {
            run_id: 1,
            service,
            result: Box::new(translate::ProviderResult {
                text: text.into(),
                ..Default::default()
            }),
        };
        app.handle_run_event(done(Service::IndexTranslate, "secondary"));
        assert!(app.history_dirty && !path.exists());
        if outcome == "deleted" {
            assert!(
                app.edit_history_at(&path, |h| h.remove("sample", "zh-HANS"))
                    .unwrap()
            );
            assert!(app.active_run.as_ref().unwrap().history_removed);
            // Keep test writes isolated even if a late completion is mistakenly queued.
            app.history_writer =
                Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
            app.handle_run_event(done(Service::Google, "late"));
            app.flush_history().unwrap();
            assert!(
                app.history.entries.is_empty()
                    && HistoryStore::try_load_from(&path)
                        .unwrap()
                        .entries
                        .is_empty()
            );
            continue;
        }
        let interrupted = outcome == "interrupted";
        if interrupted {
            app.on_source_edited("next".into());
        } else {
            app.lexical_handle = Some(app.runtime.as_ref().unwrap().spawn(async {}));
            app.handle_run_event(done(Service::Google, "preferred"));
            assert!(app.history_dirty && !path.exists());
            app.handle_app_event(AppEvent::Lexical {
                run_id: 1,
                card: None,
                result: Ok(Some(translate::DictionaryEntry {
                    phonetic: "ipa".into(),
                    ..Default::default()
                })),
            });
        }
        app.flush_history().unwrap();
        let stored = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(writes.load(Ordering::Relaxed), 1);
        assert_eq!(stored.entries.len(), 1);
        assert_eq!(stored.entries[0].translation, "secondary");
        assert_eq!(
            stored.entries[0].phonetic,
            if interrupted { "" } else { "ipa" }
        );
        assert_eq!(
            app.history.entries[0].translation,
            stored.entries[0].translation
        );
    }
}

#[test]
fn flashcard_review_survives_a_background_history_edit_snapshot() {
    let mut app = GlosynApp::for_test();
    let path = crate::history::history_path();
    let mut initial = HistoryStore::default();
    initial.record(HistoryEntry {
        source: "reviewed".into(),
        translation: "reviewed translation".into(),
        starred: true,
        review_count: 2,
        mastery: 1,
        last_reviewed_at: 10,
        stability: 2.0,
        difficulty: 5.0,
        next_review_at: 20,
        ..Default::default()
    });
    initial.record(HistoryEntry {
        source: "unstarred".into(),
        translation: "cleared translation".into(),
        ..Default::default()
    });
    initial.save_to(&path).unwrap();
    app.history = Arc::new(initial);
    app.history_writer =
        Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());

    let (cleared, wait_for_clear) = std_mpsc::channel();
    let (commit, wait_for_commit) = std_mpsc::channel();
    app.edit_history(move |snapshot| {
        snapshot.clear_unstarred();
        cleared.send(()).unwrap();
        wait_for_commit
            .recv_timeout(Duration::from_secs(5))
            .expect("release the background cleanup before it saves");
    });
    wait_for_clear
        .recv_timeout(Duration::from_secs(3))
        .expect("cleanup finished editing its snapshot");

    app.record_flashcard_review_grade("reviewed", "zh-HANS", crate::history::ReviewGrade::Good);
    app.record_flashcard_review_grade("reviewed", "zh-HANS", crate::history::ReviewGrade::Again);
    commit.send(()).unwrap();
    let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(
        &event,
        AppEvent::HistoryFinished {
            result: Ok(HistoryTaskOutcome::Edited),
            ..
        }
    ));
    app.handle_app_event(event);
    app.flush_history().unwrap();

    let saved = HistoryStore::try_load_from(&path).unwrap();
    for history in [&saved, app.history.as_ref()] {
        assert!(history.lookup("unstarred", "zh-HANS").is_none());
        let reviewed = history.lookup("reviewed", "zh-HANS").unwrap();
        assert!(reviewed.starred);
        assert_eq!(reviewed.review_count, 4);
        assert_eq!(reviewed.mastery, 0);
        assert_eq!(reviewed.stability, 0.5);
        assert!(reviewed.last_reviewed_at > 10);
        assert_eq!(reviewed.next_review_at, reviewed.last_reviewed_at + 600);
    }
}

#[test]
fn slow_history_save_keeps_exit_nonblocking_and_preserves_the_current_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let mut app = GlosynApp::for_test();
    app.settings.history_enabled = true;
    let (writer, release) = HistoryWriter::hold_after_first_write(
        path.clone(),
        app.history.clone(),
        HistoryEntry {
            source: "previous".into(),
            translation: "old".into(),
            ..Default::default()
        },
    );
    app.history_writer = Some(writer);
    app.active_run = Some(TranslationRun::fixture(1, "current", "en", "zh-HANS"));
    let mut card = CardState::new(Service::Google);
    card.run_id = 1;
    card.text = "complete".into();
    card.finished = true;
    app.bubble.cards = vec![card];
    app.history_dirty = true;
    app.quitting = true;
    let immediate_exit = app.finish_history_on_exit();
    let waited_in_background = app.history_busy && !app.quitting;
    app.start_translation("must not replace".into(), "en".into(), "zh-HANS".into());
    let kept_card = app.bubble.cards[0].text == "complete";
    release.send(()).unwrap();
    let result = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    app.handle_app_event(result);
    assert!(!immediate_exit && waited_in_background && kept_card);
    assert!(app.quitting && app.finish_history_on_exit());
    let saved = HistoryStore::try_load_from(&path).unwrap();
    assert!(saved.lookup("current", "zh-HANS").is_some());
    assert!(saved.lookup("previous", "zh-HANS").is_some());
}

#[test]
fn full_history_backlog_prevents_discarding_a_finished_run() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    HistoryStore::default().save_to(&path).unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let mut app = GlosynApp::for_test();
    app.settings.history_enabled = true;
    let writer = HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap();
    for i in 0..512 {
        writer
            .record(HistoryEntry {
                source: format!("pending{i}"),
                translation: "value".into(),
                ..Default::default()
            })
            .unwrap();
    }
    app.history_writer = Some(writer);
    app.active_run = Some(TranslationRun::fixture(1, "unsaved", "en", "zh-HANS"));
    let mut card = CardState::new(Service::Google);
    card.run_id = 1;
    card.finished = true;
    card.text = "keep this".into();
    app.bubble.cards = vec![card];
    app.history_dirty = true;
    app.start_translation("next".into(), "en".into(), "zh-HANS".into());
    let retained = app
        .active_run
        .as_ref()
        .is_some_and(|run| run.source == "unsaved")
        && app.history_dirty
        && app.bubble.cards[0].text == "keep this";
    app.mode = Mode::Hidden;
    app.quitting = true;
    assert!(!app.finish_history_on_exit());
    let exit_failure_visible = app.mode == Mode::Bubble && !app.quitting;
    drop(locked);
    app.history_writer
        .as_ref()
        .unwrap()
        .flush(&mut app.history)
        .unwrap();
    app.flush_history().unwrap();
    assert!(retained);
    assert!(
        exit_failure_visible,
        "exit must show the unsaved result when the backlog is full"
    );
    assert!(
        HistoryStore::try_load_from(&path)
            .unwrap()
            .lookup("unsaved", "zh-HANS")
            .is_some()
    );
}

#[test]
fn history_edit_failure_keeps_the_snapshot_and_can_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let mut store = HistoryStore::default();
    store.record(HistoryEntry {
        source: "hello".into(),
        translation: "你好".into(),
        ..Default::default()
    });
    store.save_to(&path).unwrap();
    let mut app = GlosynApp::for_test();
    app.history = Arc::new(store);
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let save_to = path.clone();
    app.begin_history_task(move |history| {
        let starred =
            Arc::make_mut(history).edit(&save_to, |h| h.toggle_star("hello", "zh-HANS", None))?;
        Ok(HistoryTaskOutcome::Starred(starred))
    });
    let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    app.handle_app_event(event);
    assert!(!app.history.is_starred("hello", "zh-HANS"));
    assert!(app.notice.as_ref().unwrap().error);
    drop(locked);
    let save_to = path.clone();
    app.begin_history_task(move |history| {
        let starred =
            Arc::make_mut(history).edit(&save_to, |h| h.toggle_star("hello", "zh-HANS", None))?;
        Ok(HistoryTaskOutcome::Starred(starred))
    });
    let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    app.handle_app_event(event);
    assert!(app.history.is_starred("hello", "zh-HANS"));
    assert!(
        HistoryStore::try_load_from(&path)
            .unwrap()
            .is_starred("hello", "zh-HANS")
    );
    assert!(!app.notice.as_ref().unwrap().error);
}

#[test]
fn failed_exit_save_reopens_a_visible_error_and_retries_without_losing_history() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    HistoryStore::default().save_to(&path).unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let mut app = GlosynApp::for_test();
    app.mode = Mode::Hidden;
    let writer = HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap();
    writer
        .record(HistoryEntry {
            source: "pending".into(),
            translation: "value".into(),
            ..Default::default()
        })
        .unwrap();
    app.history_writer = Some(writer);
    app.quitting = true;
    assert!(!app.finish_history_on_exit());
    let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    app.handle_app_event(event);
    assert!(!app.quitting && !app.history_busy);
    assert_eq!(app.mode, Mode::Bubble);
    assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
    drop(locked);
    assert!(!app.finish_history_on_exit());
    let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    app.handle_app_event(event);
    assert!(app.quitting && app.finish_history_on_exit());
    assert!(
        HistoryStore::try_load_from(&path)
            .unwrap()
            .lookup("pending", "zh-HANS")
            .is_some()
    );
}

fn stage_update_for_test(app: &mut GlosynApp) {
    let UpdateState::ReadyToRestart { info, .. } = ready_update_for_test() else {
        unreachable!()
    };
    app.update_state = UpdateState::Downloading {
        info,
        progress: crate::updater::DownloadProgress::initial(None),
    };
    app.handle_app_event(AppEvent::Update(UpdateEvent::Staged {
        seq: 0,
        result: Ok(crate::updater::StagedUpdate::invalid_for_test()),
    }));
    assert!(matches!(
        app.update_state,
        UpdateState::ReadyToRestart { .. }
    ));
}

pub(super) fn ready_update_for_test() -> crate::updater::UpdateState {
    use crate::updater::{ReleaseInfo, StagedInfo, UpdateState};
    UpdateState::ReadyToRestart {
        info: ReleaseInfo {
            tag: "v99.0.0".into(),
            version: "99.0.0".into(),
            prerelease: false,
            published_at: String::new(),
            html_url: String::new(),
            notes: String::new(),
            asset_url: None,
            asset_name: String::new(),
            asset_size: None,
            sums_name: None,
            inline_asset_sha256: None,
            inline_exe_sha256: None,
            signed_manifest: None,
        },
        staged: StagedInfo {
            needs_elevation: false,
        },
    }
}

#[test]
fn tray_update_actions_describe_the_current_stage_without_starting_a_request() {
    let UpdateState::ReadyToRestart { mut info, staged } = ready_update_for_test() else {
        unreachable!()
    };
    assert!(tray_update_label(&UpdateState::Idle).is_none());
    assert_eq!(
        tray_update_label(&UpdateState::Checking).as_deref(),
        Some("正在检查更新…")
    );
    assert_eq!(
        tray_update_label(&UpdateState::Available(info.clone())).as_deref(),
        Some("查看新版本 v99.0.0")
    );
    info.asset_url = Some("https://example.invalid/download".into());
    assert_eq!(
        tray_update_label(&UpdateState::Available(info.clone())).as_deref(),
        Some("下载更新 v99.0.0")
    );
    assert!(
        tray_update_label(&UpdateState::ReadyToRestart { info, staged })
            .unwrap()
            .contains("重启")
    );
    let mut app = GlosynApp::for_test();
    app.set_local_session(Some(uuid::Uuid::new_v4()));
    app.tray_update_action();
    assert!(matches!(app.update_state, UpdateState::Idle));
    assert!(app.settings_ui.is_none());
}

#[test]
fn tray_download_failure_identifies_the_retry_instead_of_offering_a_new_check() {
    let UpdateState::ReadyToRestart { mut info, .. } = ready_update_for_test() else {
        unreachable!()
    };
    info.asset_url = Some("https://example.invalid/glosyn.exe".into());
    let failure = UpdateState::Failed {
        message: "下载超时".into(),
        info: Some(info),
        staged: None,
    };
    assert_eq!(
        tray_update_label(&failure).as_deref(),
        Some("新版本 v99.0.0 下载失败（点击重试）")
    );
}

#[test]
fn update_does_not_install_on_hide_or_background_completion() {
    use crate::updater::UpdateState;
    for already_staged in [true, false] {
        let mut app = GlosynApp::for_test();
        app.mode = Mode::Bubble;
        app.settings.update.auto_check = true;
        app.settings.update.auto_update = true;
        app.update_state = ready_update_for_test();
        if already_staged {
            app.request_hide();
        } else {
            app.mode = Mode::Hidden;
            let UpdateState::ReadyToRestart { info, .. } = app.update_state.clone() else {
                unreachable!()
            };
            app.update_state = UpdateState::Downloading {
                progress: crate::updater::DownloadProgress::initial(None),
                info: info.clone(),
            };
            app.handle_app_event(AppEvent::Update(UpdateEvent::Staged {
                seq: 0,
                result: Ok(crate::updater::StagedUpdate::invalid_for_test()),
            }));
        }
        assert_eq!(app.mode, Mode::Hidden);
        assert!(matches!(
            app.update_state,
            UpdateState::ReadyToRestart { .. }
        ));
        assert!(!app.quitting);
    }
}

#[test]
fn local_session_never_forwards_install_even_after_retry_or_history_flush() {
    for action in [
        "settings",
        "restart",
        "tray",
        "retry",
        "exit",
        "offline_exit",
        "late",
    ] {
        let mut app = GlosynApp::for_test();
        let resident = app.attach_test_resident();
        app.settings
            .update
            .set_policy(config::UpdatePolicy::InstallOnExit);
        let UpdateState::ReadyToRestart { info, mut staged } = ready_update_for_test() else {
            unreachable!()
        };
        staged.needs_elevation = action != "offline_exit";
        let ready = UpdateState::ReadyToRestart {
            info: info.clone(),
            staged,
        };
        let expected = if action == "retry" {
            UpdateState::Failed {
                info: Some(info.clone()),
                message: "failed".into(),
                staged: Some(staged),
            }
        } else {
            ready
        };
        app.update_state = expected.clone();
        if action == "settings" {
            app.open_settings_about();
        }
        app.set_local_session(Some(uuid::Uuid::new_v4()));
        match action {
            "tray" => {
                app.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::OpenSettingsAbout))
            }
            "retry" => app.retry_install_update(),
            "exit" | "offline_exit" => app.request_exit(),
            "late" => {
                app.update_state = UpdateState::SavingHistory {
                    info,
                    staged,
                    on_exit: false,
                };
                app.poll_update_history();
            }
            _ => app.apply_ready_update(false),
        }
        app.send_resident(UiToResident::SelectionPaused(true));
        loop {
            let message = resident.receive().unwrap().1.unwrap();
            if message == UiToResident::SelectionPaused(true) {
                break;
            }
            assert!(
                !matches!(message, UiToResident::Update(_)),
                "{action}: {message:?}"
            );
        }
        assert_eq!(app.update_state, expected, "{action}");
        assert!(app.local_only());
        assert_eq!(app.quitting, matches!(action, "exit" | "offline_exit"));
        if action == "retry" {
            let id = app.local_session.unwrap();
            app.end_local_session();
            assert_eq!(app.update_state, expected);
            assert_eq!(
                resident.receive().unwrap().1,
                Some(UiToResident::HideToResident)
            );
            assert_eq!(
                resident.receive().unwrap().1,
                Some(UiToResident::EndLocalSession(id))
            );
            app.retry_install_update();
            assert_eq!(app.update_state, UpdateState::Installing);
            assert_eq!(
                resident.receive().unwrap().1,
                Some(UiToResident::Update(UpdateRequest::Install {
                    tag: "v99.0.0".into(),
                    intent: InstallIntent::Restart,
                }))
            );
        }
    }
}

#[test]
fn hosted_update_forwards_only_an_install_intent_and_preserves_dialog_edits() {
    for (on_exit, intent) in [(true, InstallIntent::Exit), (false, InstallIntent::Restart)] {
        let mut app = GlosynApp::for_test();
        let resident = app.attach_test_resident();
        app.settings
            .update
            .set_policy(config::UpdatePolicy::InstallOnExit);
        app.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::UpdateState {
            state: Box::new(ready_update_for_test()),
            feedback: session::Feedback::Silent,
        }));
        assert!(app.updates.is_none());
        app.panel_blocker = Some("请先完成或取消当前对话框。");
        app.request_exit();
        assert!(!app.quitting);
        assert!(app.notice.as_ref().unwrap().text.contains("对话框"));
        assert!(matches!(
            app.update_state,
            UpdateState::ReadyToRestart { .. }
        ));
        app.panel_blocker = None;
        if on_exit {
            app.request_exit();
        } else {
            app.apply_ready_update(false);
        }
        assert!(matches!(app.update_state, UpdateState::Installing));
        assert_eq!(
            resident.receive().unwrap().1,
            Some(UiToResident::Update(UpdateRequest::Install {
                tag: "v99.0.0".into(),
                intent,
            }))
        );
    }
}

#[test]
fn automatic_exit_never_elevates_or_installs_a_skipped_or_manual_release() {
    for (policy, elevation, skip) in [
        (config::UpdatePolicy::InstallOnExit, true, false),
        (config::UpdatePolicy::InstallOnExit, false, true),
        (config::UpdatePolicy::Notify, false, false),
        (config::UpdatePolicy::Manual, false, false),
    ] {
        let mut app = GlosynApp::for_test();
        app.settings.update.set_policy(policy);
        app.update_state = ready_update_for_test();
        if let UpdateState::ReadyToRestart {
            ref mut staged,
            ref info,
        } = app.update_state
        {
            staged.needs_elevation = elevation;
            if skip {
                app.settings.update.skipped_version = info.tag.clone();
            }
        }
        app.request_exit();
        assert!(app.quitting);
        assert!(matches!(
            app.update_state,
            UpdateState::ReadyToRestart { .. }
        ));
    }
}

#[test]
fn hidden_exit_reopens_the_original_draft_without_installing() {
    let mut app = GlosynApp::for_test();
    app.open_settings();
    let ui = app.settings_ui.as_mut().unwrap();
    ui.draft.glossary = "work=工作".to_owned();
    ui.tab = SettingsTab::Services;
    app.settings
        .update
        .set_policy(config::UpdatePolicy::InstallOnExit);
    app.update_state = ready_update_for_test();
    app.request_hide();
    app.request_exit();
    assert!(!app.quitting);
    assert_eq!(app.mode, Mode::Settings);
    let ui = app.settings_ui.as_ref().unwrap();
    assert_eq!(ui.tab, SettingsTab::Services);
    assert_eq!(ui.draft.glossary, "work=工作");
    assert!(ui.confirm_discard);
    assert!(app.notice.as_ref().unwrap().text.contains("草稿"));
    assert!(matches!(
        app.update_state,
        crate::updater::UpdateState::ReadyToRestart { .. }
    ));
}

#[test]
fn update_rejects_unsaved_edits_and_in_flight_operations() {
    use crate::updater::UpdateState;
    let mut app = GlosynApp::for_test();
    app.update_state = ready_update_for_test();
    app.open_settings();
    app.settings_ui.as_mut().unwrap().draft.glossary = "release=发布".into();
    app.apply_ready_update(false);
    assert!(matches!(
        app.update_state,
        UpdateState::ReadyToRestart { .. }
    ));
    app.settings_ui = None;
    app.snip.busy = true;
    app.apply_ready_update(false);
    assert!(app.snip.busy);
    assert!(matches!(
        app.update_state,
        UpdateState::ReadyToRestart { .. }
    ));
    app.snip.busy = false;
    app.bubble.source = "尚未提交".into();
    app.bubble.dirty = true;
    app.apply_ready_update(false);
    assert!(app.bubble.dirty);
    assert!(matches!(
        app.update_state,
        UpdateState::ReadyToRestart { .. }
    ));
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(24))]

    #[test]
    fn update_gate_rejects_new_work_and_installs_once_after_the_save_barrier(
        actions in proptest::collection::vec(0u8..6, 1..60),
        source in "[a-z]{1,30}",
    ) {
        use proptest::prelude::*;
        use crate::updater::UpdateState;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut app = GlosynApp::for_test();
        let (writer, release) = HistoryWriter::hold_after_first_write(
            path.clone(), app.history.clone(),
            HistoryEntry { source: "previous".into(), translation: "saved".into(), ..Default::default() },
        );
        app.history_writer = Some(writer);
        app.settings.history_enabled = true;
        app.active_run = Some(TranslationRun::fixture(1, &source, "en", "zh-HANS"));
        let mut card = CardState::new(Service::Google);
        card.run_id = 1;
        card.text = "saved".into();
        card.finished = true;
        app.bubble.cards.push(card);
        app.history_dirty = true;
        stage_update_for_test(&mut app);
        app.apply_ready_update(false);
        let mut blocked_all = matches!(app.update_state, UpdateState::SavingHistory { .. });
        for action in actions {
            match action {
                0 => app.apply_ready_update(false),
                1 => app.start_translation("new".into(), "en".into(), "zh-HANS".into()),
                2 => app.retry_card(Service::Google),
                3 => { blocked_all &= app.edit_history_at(&path, |store| store.clear_unstarred()).is_err(); }
                4 => { blocked_all &= !app.finish_history_on_exit(); }
                _ => app.drain_events(),
            }
            blocked_all &= matches!(app.update_state, UpdateState::SavingHistory { .. });
            blocked_all &= app.active_run.is_none() && !app.history_dirty;
        }
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(app.update_state, UpdateState::SavingHistory { .. }) && Instant::now() < deadline {
            app.poll_update_history();
            std::thread::yield_now();
        }
        let installing = matches!(app.update_state, UpdateState::Installing);
        for _ in 0..3 { app.apply_ready_update(false); }
        let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let one_install = matches!(&event, AppEvent::Update(UpdateEvent::Installed { result: Err(_), .. }));
        app.handle_app_event(event);
        let no_duplicate = app.event_rx.try_recv().is_err();
        prop_assert!(blocked_all);
        prop_assert!(installing && one_install && no_duplicate);
        prop_assert!(HistoryStore::try_load_from(&path).unwrap().lookup(&source, "zh-HANS").is_some());
    }
}

#[test]
fn deferred_flashcard_reviews_during_update_are_saved_in_order() {
    use crate::updater::UpdateState;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let mut initial = HistoryStore::default();
    initial.record(HistoryEntry {
        source: "reviewed".into(),
        translation: "reviewed translation".into(),
        starred: true,
        review_count: 2,
        mastery: 1,
        last_reviewed_at: 10,
        stability: 2.0,
        difficulty: 5.0,
        next_review_at: 20,
        ..Default::default()
    });
    initial.save_to(&path).unwrap();

    let mut app = GlosynApp::for_test();
    app.history = Arc::new(initial);
    let (started, waiting) = std_mpsc::channel();
    let (release, blocked) = std_mpsc::channel();
    let first = std::sync::atomic::AtomicBool::new(true);
    let writer = HistoryWriter::new(path.clone(), app.history.clone(), move || {
        if first.swap(false, std::sync::atomic::Ordering::Relaxed) {
            started.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    })
    .unwrap();
    writer
        .record(HistoryEntry {
            source: "reviewed".into(),
            translation: "updated translation".into(),
            ..Default::default()
        })
        .unwrap();
    app.history_writer = Some(writer);
    stage_update_for_test(&mut app);
    app.apply_ready_update(false);
    assert!(matches!(
        app.update_state,
        UpdateState::SavingHistory { .. }
    ));
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();

    app.record_flashcard_review_grade("reviewed", "zh-HANS", crate::history::ReviewGrade::Good);
    app.record_flashcard_review_grade("reviewed", "zh-HANS", crate::history::ReviewGrade::Again);
    release.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    while matches!(app.update_state, UpdateState::SavingHistory { .. }) && Instant::now() < deadline
    {
        app.poll_update_history();
        std::thread::yield_now();
    }
    assert!(matches!(app.update_state, UpdateState::Installing));

    let saved = HistoryStore::try_load_from(&path).unwrap();
    for history in [&saved, app.history.as_ref()] {
        let reviewed = history.lookup("reviewed", "zh-HANS").unwrap();
        assert!(reviewed.starred);
        assert_eq!(reviewed.review_count, 4);
        assert_eq!(reviewed.mastery, 0);
        assert_eq!(reviewed.stability, 0.5);
        assert!(reviewed.last_reviewed_at > 10);
        assert_eq!(reviewed.next_review_at, reviewed.last_reviewed_at + 600);
    }

    let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(
        &event,
        AppEvent::Update(UpdateEvent::Installed { result: Err(_), .. })
    ));
    app.handle_app_event(event);
}

#[test]
fn update_waits_for_history_and_failed_save_is_retryable() {
    use crate::updater::UpdateState;
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    HistoryStore::default().save_to(&path).unwrap();
    let original = std::fs::read(&path).unwrap();
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let mut app = GlosynApp::for_test();
    let writer = HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap();
    writer
        .record(HistoryEntry {
            source: "hello".into(),
            translation: "你好".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(writer.flush(&mut app.history).is_err());
    app.history_writer = Some(writer);
    stage_update_for_test(&mut app);
    app.apply_ready_update(false);
    let installed = matches!(app.update_state, UpdateState::Installing);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && app.update_state.is_busy() {
        app.drain_events();
        std::thread::sleep(Duration::from_millis(5));
    }
    let retryable = matches!(app.update_state, UpdateState::ReadyToRestart { .. });
    let warned = app.notice.as_ref().is_some_and(|n| n.error);
    let unchanged = std::fs::read(&path).unwrap() == original;
    drop(locked);
    app.apply_ready_update(false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && app.update_state.is_busy() {
        app.drain_events();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Drop must never show an error dialog even if this regression fails.
    if let Some(writer) = app.history_writer.take() {
        writer.stop().unwrap();
    }
    assert!(!installed, "installation began with unsaved history");
    assert!(retryable && warned && unchanged);
    // The deliberately invalid staged archive fails only after the retry saved history.
    assert!(matches!(app.update_state, UpdateState::Failed { .. }));
    assert!(
        HistoryStore::try_load_from(&path)
            .unwrap()
            .lookup("hello", "zh-HANS")
            .is_some()
    );
}

#[test]
fn streaming_across_chunks_reconciles_the_cleaned_prefix() {
    let mut app = offline_app();
    let rt = app.runtime.as_ref().unwrap();
    let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    app.settings.services.enabled.clear();
    app.settings.services.add_custom();
    let custom = app.settings.services.custom.last_mut().unwrap();
    custom.api.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    custom.api.model = "local".into();
    let server = rt.spawn(async move {
        for pieces in [vec!["\"one", "\""], vec!["二", "三"]] {
            let (mut socket, _, _) = receive_request(&listener).await;
            let mut reply = String::from(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for piece in pieces {
                let json = serde_json::json!({"choices":[{"delta":{"content":piece}}]});
                reply.push_str(&format!("data: {json}\n\n"));
            }
            reply.push_str("data: [DONE]\n\n");
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    app.mode = Mode::Minimal;
    app.start_translation("word ".repeat(400), "en".into(), "fr".into());
    let rt = app.runtime.take().unwrap();
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut previews = Vec::new();
            while !app.bubble.cards[0].finished {
                let event = app.run_rx.recv().await.unwrap();
                let streaming = matches!(event, RunEvent::Streaming { .. });
                app.handle_run_event(event);
                if streaming {
                    previews.push(app.minimal_text().to_owned());
                }
            }
            assert_eq!(previews, ["\"one", "\"one\"", "one", "one 二", "one 二三"]);
            assert_eq!(app.minimal_text(), "one 二三");
            server.await.unwrap();
        })
        .await
        .unwrap();
    });
}

pub(crate) async fn receive_request(
    listener: &TcpListener,
) -> (TcpStream, String, serde_json::Value) {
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

async fn write_json_response(stream: &mut TcpStream, result: serde_json::Value) {
    let body = serde_json::json!({"result": result, "error": null}).to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(48))]

    #[test]
    fn model_stream_preserves_unicode_across_sse_and_transport_boundaries(
        pieces in proptest::collection::vec("[\\p{L}\\p{N}😀]{1,12}", 1..6),
        newline in proptest::sample::select(vec!["\n", "\r\n", "\r"]),
        bom in proptest::prelude::any::<bool>(),
        multiline in proptest::prelude::any::<bool>(),
        packet in 1usize..64,
        metadata in proptest::prelude::any::<bool>(),
        typed in proptest::prelude::any::<bool>(),
        ending in 0u8..3,
    ) {
        use proptest::prelude::*;
        let mut app = offline_app();
        let rt = app.runtime.as_ref().unwrap();
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        app.settings.services.enabled.clear();
        app.settings.services.add_custom();
        let custom = app.settings.services.custom.last_mut().unwrap();
        custom.api.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        custom.api.model = "local".into();

        let mut body = if bom { "\u{feff}".to_owned() } else { String::new() };
        for piece in &pieces {
            let value = serde_json::json!({"choices":[{"delta":{"content":piece}}]});
            let json = if multiline {
                serde_json::to_string_pretty(&value).unwrap()
            } else {
                value.to_string()
            };
            if metadata {
                body.push_str(&format!(": heartbeat{newline}event: message{newline}"));
            }
            for line in json.lines() {
                body.push_str(&format!("data: {line}{newline}"));
            }
            body.push_str(newline);
        }
        match ending {
            0 => body.push_str(&format!("data: [DONE]{newline}{newline}")),
            1 => body.push_str("data: [DONE]"),
            _ => body.push_str(&format!("data: {{\"choices\":[{{\"finish_reason\":\"stop\"}}]}}{newline}{newline}")),
        }
        let server = rt.spawn(async move {
            let (mut socket, _, _) = receive_request(&listener).await;
            let content_type = if typed { "Content-Type: text/event-stream\r\n" } else { "" };
            let mut response = format!("HTTP/1.1 200 OK\r\n{content_type}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n").into_bytes();
            for part in body.as_bytes().chunks(packet) {
                response.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
                response.extend_from_slice(part);
                response.extend_from_slice(b"\r\n");
            }
            response.extend_from_slice(b"0\r\n\r\n");
            socket.write_all(&response).await
        });
        app.mode = Mode::Minimal;
        app.start_translation("test phrase".into(), "en".into(), "fr".into());
        let rt = app.runtime.take().unwrap();
        let mut previews = Vec::new();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !app.bubble.cards[0].finished {
                    let event = app.run_rx.recv().await.unwrap();
                    let streaming = matches!(event, RunEvent::Streaming { .. });
                    app.handle_run_event(event);
                    if streaming { previews.push(app.minimal_text().to_owned()); }
                }
                let delivered = server.await.unwrap();
                if app.bubble.cards[0].error.is_none() { delivered.unwrap(); }
            }).await.unwrap();
        });
        prop_assert!(app.bubble.cards[0].error.is_none(), "{:?}", app.bubble.cards[0].error);
        let expected = pieces.concat();
        prop_assert!(!previews.is_empty());
        prop_assert!(previews.len() <= pieces.len());
        let mut previous_len = 0;
        for preview in &previews {
            prop_assert!(expected.starts_with(preview));
            prop_assert!(preview.len() > previous_len);
            prop_assert!(std::str::from_utf8(preview.as_bytes()).is_ok());
            previous_len = preview.len();
        }
        prop_assert_eq!(app.minimal_text(), expected);
        prop_assert!(!app.minimal.loading && !app.minimal.streaming);
    }
}

#[test]
fn model_discovery_uses_the_draft_endpoint_and_key_and_rejects_stale_replies() {
    let mut app = GlosynApp::for_test();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let url = format!(
        "http://{}/proxy/v1/chat/completions/?region=local",
        listener.local_addr().unwrap()
    );
    app.open_settings();
    let ui = app.settings_ui.as_mut().unwrap();
    let service = ui.draft.services.add_custom();
    let custom = ui.draft.services.custom.last_mut().unwrap();
    custom.api.base_url = url;
    custom.api.model.clear();
    ui.creds.insert(service.name(), "draft-key".into());
    let server = runtime.spawn(async move {
        for (status, payload) in [
            ("200 OK", r#"{"data":[{"id":"z"},{"id":"a"},{"id":"z"}]}"#.to_owned()),
            ("401 Unauthorized", "{}".to_owned()),
            ("200 OK", r#"{"data":[]}"#.to_owned()),
            ("200 OK", "x".repeat(crate::http_body::JSON_LIMIT + 1)),
            ("200 OK", "not JSON".to_owned()),
            ("404 Not Found", "{}".to_owned()),
        ] {
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") { assert!(socket.read_line(&mut headers).await.unwrap() > 0); }
            assert!(headers.starts_with("GET /proxy/v1/models?region=local HTTP/1.1"));
            assert!(headers.to_ascii_lowercase().contains("authorization: bearer draft-key\r\n"));
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len());
            let _ = socket.get_mut().write_all(reply.as_bytes()).await;
        }
    });
    app.runtime = Some(runtime);
    for i in 0..6 {
        app.fetch_models(service);
        let ModelList::Loading(id) = app.settings_ui.as_ref().unwrap().model_lists[&service] else {
            panic!("model fetch did not start")
        };
        app.handle_app_event(AppEvent::ModelsLoaded {
            service,
            request_id: id.wrapping_sub(1),
            result: Ok(vec!["old".into()]),
        });
        assert!(matches!(
            app.settings_ui.as_ref().unwrap().model_lists[&service],
            ModelList::Loading(_)
        ));
        let result = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        app.handle_app_event(result);
        let state = &app.settings_ui.as_ref().unwrap().model_lists[&service];
        match i {
            0 => assert!(matches!(state, ModelList::Ready(ids) if ids.as_ref() == ["a", "z"])),
            1 => assert!(matches!(state, ModelList::Failed(error) if error.contains("凭据"))),
            2 => assert!(
                matches!(state, ModelList::Failed(error) if error.contains("未返回可用模型"))
            ),
            3 => assert!(matches!(state, ModelList::Failed(error) if error.contains("上限"))),
            4 => assert!(matches!(state, ModelList::Failed(error) if error.contains("JSON"))),
            _ => assert!(matches!(state, ModelList::Failed(error) if error.contains("手动填写"))),
        }
    }
    app.runtime.as_ref().unwrap().block_on(server).unwrap();
    assert!(app.settings.services.custom.is_empty());
    assert!(
        app.settings_ui.as_ref().unwrap().draft.services.custom[0]
            .api
            .model
            .is_empty()
    );
}

#[test]
fn stale_anki_connection_response_is_ignored_after_endpoint_changes() {
    let mut app = offline_app();
    let listener = app
        .runtime
        .as_ref()
        .unwrap()
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let requested_endpoint = format!("http://{}", listener.local_addr().unwrap());
    let changed_endpoint = "http://127.0.0.1:8766";
    app.open_settings();
    app.settings_ui.as_mut().unwrap().draft.anki.enabled = true;
    app.settings_ui.as_mut().unwrap().draft.anki.endpoint = requested_endpoint;
    let (request_received_tx, request_received_rx) = tokio::sync::oneshot::channel();
    let (release_response_tx, release_response_rx) = tokio::sync::oneshot::channel();

    let server = app.runtime.as_ref().unwrap().spawn(async move {
        let (mut socket, _, request) = receive_request(&listener).await;
        assert_eq!(request["action"], "version");
        request_received_tx.send(()).unwrap();
        release_response_rx.await.unwrap();
        write_json_response(&mut socket, serde_json::json!(6)).await;

        for (expected_action, result) in [
            ("deckNames", serde_json::json!(["Old endpoint deck"])),
            ("modelNames", serde_json::json!(["Old endpoint model"])),
        ] {
            let (mut socket, _, request) = receive_request(&listener).await;
            assert_eq!(request["action"], expected_action);
            write_json_response(&mut socket, result).await;
        }
    });

    app.test_anki_connection();
    app.runtime
        .as_ref()
        .unwrap()
        .block_on(request_received_rx)
        .unwrap();
    app.settings_ui.as_mut().unwrap().draft.anki.endpoint = changed_endpoint.into();
    release_response_tx.send(()).unwrap();
    let event = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    app.handle_app_event(event);

    assert_eq!(
        app.settings_ui.as_ref().unwrap().draft.anki.endpoint,
        changed_endpoint
    );
    assert!(app.anki_connection.is_none());
    assert!(app.anki_status.is_none());
    assert!(!app.anki_testing);
    app.runtime.as_ref().unwrap().block_on(server).unwrap();
}

#[test]
fn anki_sync_status_distinguishes_added_duplicate_and_unconfirmed_notes() {
    let mut app = offline_app();
    let listener = app
        .runtime
        .as_ref()
        .unwrap()
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    app.settings.anki.enabled = true;
    app.settings.anki.endpoint = format!("http://{}", listener.local_addr().unwrap());
    Arc::make_mut(&mut app.history).entries = ["one", "two", "three"]
        .map(|word| HistoryEntry {
            source: word.into(),
            translation: format!("{word} translation"),
            starred: true,
            ..Default::default()
        })
        .map(Arc::new)
        .into();

    let server = app.runtime.as_ref().unwrap().spawn(async move {
        for _ in 0..4 {
            let (mut socket, _, request) = receive_request(&listener).await;
            let result = match request["action"].as_str().unwrap() {
                "createDeck" => serde_json::json!(1),
                "modelFieldNames" => serde_json::json!(["Front", "Back"]),
                "canAddNotes" => serde_json::json!([true, true, false]),
                "addNotes" => serde_json::json!([999001, null]),
                _ => serde_json::Value::Null,
            };
            write_json_response(&mut socket, result).await;
        }
    });

    app.sync_vocabulary_anki();
    let event = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    app.handle_app_event(event);

    let (_, message) = app.anki_status.as_ref().unwrap();
    assert!(message.contains("新增 1 张"), "unexpected: {message}");
    assert!(message.contains("重复 1 张"), "unexpected: {message}");
    assert!(message.contains("未确认 1 张"), "unexpected: {message}");
    assert!(!message.contains("最新"), "unexpected: {message}");
    app.runtime.as_ref().unwrap().block_on(server).unwrap();
}

#[test]
fn changing_the_bubble_style_restarts_only_a_nonempty_changed_translation() {
    let mut app = GlosynApp::for_test();
    app.mode = Mode::Bubble;
    app.runtime = Some(tokio::runtime::Runtime::new().unwrap());
    app.settings.services.enabled = vec![Service::Dictionary.name()];
    app.bubble.source = "  ".into();
    app.set_temp_llm_profile("technical");
    assert!(app.active_run.is_none());

    app.bubble.source = "hello".into();
    app.set_temp_llm_profile("academic");
    let academic = app
        .active_run
        .as_ref()
        .expect("new style starts a translation")
        .id;
    app.set_temp_llm_profile("academic");
    assert_eq!(app.active_run.as_ref().unwrap().id, academic);
    app.reset_temp_llm_profile();
    let default = app.active_run.as_ref().unwrap().id;
    assert!(default > academic);
    assert_eq!(app.active_llm_profile(), app.settings.llm_profile);
    app.handle_run_event(RunEvent::Streaming {
        run_id: academic,
        service: Service::Dictionary,
        offset: 0,
        text: "stale".into(),
    });
    assert!(app.bubble.cards[0].text.is_empty());
    app.reset_temp_llm_profile();
    assert_eq!(app.active_run.as_ref().unwrap().id, default);
}

#[test]
fn editing_hiding_and_opening_settings_invalidate_previous_ocr() {
    for action in ["edit", "hide", "settings"] {
        let mut app = GlosynApp::for_test();
        app.bubble.source = "new text".into();
        app.snip.busy = true;
        app.bubble.recognizing = true;
        let seq = app.next_capture_seq();
        match action {
            "edit" => app.on_source_edited("new text".into()),
            "hide" => app.request_hide(),
            _ => app.open_settings(),
        }
        let mode = app.mode;
        app.handle_app_event(AppEvent::Ocr {
            seq,
            result: Ok("old result".into()),
        });
        assert_eq!(app.mode, mode);
        assert_eq!(app.bubble.source, "new text");
        assert!(!app.snip.busy);
    }
}

#[test]
fn settings_draft_survives_reopen_and_a_panel_shortcut_until_discarded() {
    let mut app = GlosynApp::for_test();
    app.open_settings();
    app.settings_ui.as_mut().unwrap().draft.glossary = "unsaved".into();
    app.open_settings();
    assert_eq!(app.visible_settings().unwrap().draft.glossary, "unsaved");
    app.apply_hotkey(HotkeyAction::Panel);
    assert_eq!(app.mode, Mode::Bubble);
    assert!(app.visible_settings().is_none());
    app.open_settings();
    assert_eq!(app.visible_settings().unwrap().draft.glossary, "unsaved");
    app.close_settings();
    assert!(app.settings_ui.is_none());
}

#[test]
fn saved_draft_preserves_panel_changes_and_the_current_translation_target() {
    config::isolate_data_dir();
    let mut app = offline_app();
    for key in config::KNOWN_HOTKEY_IDS {
        app.settings.hotkeys.set_enabled(key, false);
    }
    app.start_translation("配置".into(), "auto".into(), String::new());
    finish_dictionary(&mut app);
    let translated = app.bubble.cards[0].text.clone();
    assert!(!translated.is_empty());
    assert_eq!(app.bubble.target_lang, "en");
    app.settings
        .services
        .enabled
        .push(Service::IndexTranslate.name());
    app.open_settings();
    app.settings_ui.as_mut().unwrap().draft.glossary = "CPU".into();
    app.apply_hotkey(HotkeyAction::Panel);
    app.toggle_service_enabled(&Service::IndexTranslate.name());
    app.apply_hotkey(HotkeyAction::Minimal);
    app.open_settings();
    assert!(
        !app.visible_settings()
            .unwrap()
            .draft
            .service_enabled(&Service::IndexTranslate.name())
    );
    app.save_settings();
    assert!(app.visible_settings().unwrap().error.is_none());
    assert!(!app.visible_settings().unwrap().has_unsaved_changes());
    let saved = config::load_from(&config::settings_path())
        .unwrap()
        .unwrap();
    assert!(!saved.service_enabled(&Service::IndexTranslate.name()));
    assert!(saved.minimal_translation);
    assert_eq!(saved.glossary, "CPU");
    assert_eq!(app.bubble.target_lang, "en");
    assert_eq!(app.bubble.cards[0].text, translated);
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(24))]

    #[test]
    fn deferred_settings_save_never_commits_a_replaced_or_edited_draft(
        glossary in "[\\p{L}\\p{N}]{1,24}",
        reopen in proptest::prelude::any::<bool>(),
        edit in proptest::prelude::any::<bool>(),
    ) {
        use proptest::prelude::*;
        config::isolate_data_dir();
        let mut app = offline_app();
        for key in config::KNOWN_HOTKEY_IDS {
            app.settings.hotkeys.set_enabled(key, false);
        }
        app.settings.hotkeys.double_ctrl = false;
        app.settings.hotkeys.selection_badge = false;
        app.settings.history_enabled = true;
        config::save(&app.settings).unwrap();
        let initial = std::fs::read(config::settings_path()).unwrap();
        let path = crate::history::history_path();
        let (writer, release) = HistoryWriter::hold_after_first_write(
            path.clone(), app.history.clone(),
            HistoryEntry { source: "pending".into(), translation: "saved".into(), ..Default::default() },
        );
        app.history_writer = Some(writer);
        app.open_settings();
        let ui = app.settings_ui.as_mut().unwrap();
        ui.draft.history_enabled = false;
        ui.draft.glossary = glossary.clone();
        let requested = ui.draft.clone();
        app.save_and_close_settings();
        let saving = app.history_busy;
        // Discarding and reopening is a new editing session, even with identical values.
        if reopen || !edit {
            app.close_settings();
            app.open_settings();
            app.settings_ui.as_mut().unwrap().draft = requested;
        }
        if edit {
            app.settings_ui.as_mut().unwrap().draft.glossary.push_str(" unsaved");
        }
        let current = app.settings_ui.as_ref().unwrap().draft.clone();
        release.send(()).unwrap();
        let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        app.handle_app_event(event);
        prop_assert!(saving && !app.history_busy);
        prop_assert!(std::fs::read(config::settings_path()).unwrap() == initial, "the cancelled save changed settings.json");
        prop_assert_eq!(app.mode, Mode::Settings);
        let ui = app.settings_ui.as_ref().unwrap();
        prop_assert_eq!(&ui.draft, &current);
        prop_assert!(ui.has_unsaved_changes());
        prop_assert!(HistoryStore::try_load_from(&path).unwrap().lookup("pending", "zh-HANS").is_some());
        app.save_settings();
        prop_assert!(app.settings_ui.as_ref().unwrap().error.is_none());
        prop_assert_eq!(config::load_from(&config::settings_path()).unwrap().unwrap(), current);
    }

    #[test]
    fn deferred_settings_save_commits_the_unchanged_draft_after_history_is_saved(
        glossary in "[\\p{L}\\p{N}]{1,24}",
        repeated_saves in 0usize..6,
    ) {
        use proptest::prelude::*;
        config::isolate_data_dir();
        let mut app = offline_app();
        for key in config::KNOWN_HOTKEY_IDS {
            app.settings.hotkeys.set_enabled(key, false);
        }
        app.settings.hotkeys.double_ctrl = false;
        app.settings.hotkeys.selection_badge = false;
        app.settings.history_enabled = true;
        config::save(&app.settings).unwrap();
        let initial = std::fs::read(config::settings_path()).unwrap();
        let path = crate::history::history_path();
        let writer = HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap();
        writer.record(HistoryEntry {
            source: "pending".into(), translation: "saved".into(), ..Default::default()
        }).unwrap();
        app.history_writer = Some(writer);
        app.open_settings();
        let ui = app.settings_ui.as_mut().unwrap();
        ui.draft.history_enabled = false;
        ui.draft.glossary = glossary;
        let requested = ui.draft.clone();
        app.save_and_close_settings();
        for _ in 0..repeated_saves { app.save_settings(); }
        prop_assert!(app.history_busy);
        prop_assert!(std::fs::read(config::settings_path()).unwrap() == initial);
        let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        app.handle_app_event(event);
        prop_assert!(!app.history_busy && app.settings_ui.is_none());
        prop_assert_eq!(app.mode, Mode::Bubble);
        prop_assert_eq!(config::load_from(&config::settings_path()).unwrap().unwrap(), requested);
        prop_assert!(HistoryStore::try_load_from(&path).unwrap().lookup("pending", "zh-HANS").is_some());
        prop_assert!(app.event_rx.try_recv().is_err());
    }
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(32))]

    #[test]
    fn blocked_translation_actions_preserve_the_displayed_result_and_can_retry(
        text in "[\\p{L}\\p{N}]{1,40}",
        minimal in proptest::prelude::any::<bool>(),
        actions in proptest::collection::vec(0u8..8, 1..24),
    ) {
        use proptest::prelude::*;
        let mut app = offline_app();
        app.load_history_entry(HistoryEntry {
            source: "previous".into(), translation: text.clone(), service: "dictionary".into(),
            source_lang: "en".into(), target_lang: "zh-HANS".into(), ..Default::default()
        });
        if minimal { app.collapse_bubble_to_minimal(); }
        app.bubble.llm_profile_override = Some("academic".into());
        let mode = app.mode;
        let selected = app.minimal.service;
        let revision = app.window_revision;
        let (started, running) = std_mpsc::channel();
        let (release, wait) = std_mpsc::channel();
        app.begin_history_task(move |_| {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(HistoryTaskOutcome::Edited)
        });
        running.recv_timeout(Duration::from_secs(3)).unwrap();
        let mut unchanged = true;
        for action in actions {
            match action {
                0 => app.open_with_text("hello".into(), false),
                1 => app.open_with_text("hello".into(), true),
                2 => { app.swap_languages(); }
                3 => app.on_source_edited("hello".into()),
                4 => app.set_source_language("fr"),
                5 => app.set_target_language("fr"),
                6 => app.set_temp_llm_profile("technical"),
                _ => app.reset_temp_llm_profile(),
            }
            unchanged &= app.mode == mode && app.window_revision == revision
                && app.bubble.source == "previous"
                && app.bubble.source_lang == "en" && app.bubble.target_lang == "zh-HANS"
                && app.bubble.llm_profile_override.as_deref() == Some("academic")
                && app.bubble.target_lang_manual && app.bubble.cards.len() == 1
                && app.bubble.cards[0].text == text && app.bubble.cards[0].finished
                && !app.bubble.cards[0].streaming && !app.minimal.loading
                && app.minimal.service == selected && app.active_run.is_none();
        }
        release.send(()).unwrap();
        let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        app.handle_app_event(event);
        prop_assert!(unchanged, "a blocked action changed the result before a translation could start");
        app.open_with_text("hello".into(), minimal);
        finish_dictionary(&mut app);
        prop_assert_eq!(&app.bubble.source, "hello");
        prop_assert!(!app.bubble.cards[0].text.is_empty());
        prop_assert!(!app.minimal.loading);
        app.set_source_language("fr");
        finish_dictionary(&mut app);
        prop_assert_eq!(&app.bubble.source_lang, "fr");
        prop_assert!(app.bubble.cards[0].is_suppressed());
        app.set_source_language("en");
        finish_dictionary(&mut app);
        app.set_target_language("fr");
        finish_dictionary(&mut app);
        prop_assert_eq!(&app.bubble.target_lang, "fr");
        prop_assert!(app.bubble.cards[0].is_suppressed());
        app.set_target_language("zh-HANS");
        finish_dictionary(&mut app);
        prop_assert!(!app.bubble.cards[0].text.is_empty());
        app.set_temp_llm_profile("technical");
        if !minimal { finish_dictionary(&mut app); }
        prop_assert_eq!(app.active_llm_profile(), "technical");
    }
}

#[test]
fn failed_minimal_shortcut_preserves_disk_mode_and_error() {
    config::isolate_data_dir();
    let mut app = offline_app();
    app.open_with_text("hello".into(), false);
    finish_dictionary(&mut app);
    config::save(&app.settings).unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(config::settings_path())
        .unwrap();
    app.apply_hotkey(HotkeyAction::Minimal);
    drop(locked);
    assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
    assert!(!app.settings.minimal_translation);
    assert_eq!(app.mode, Mode::Bubble);
    assert!(
        !config::load_from(&config::settings_path())
            .unwrap()
            .unwrap()
            .minimal_translation
    );
}

#[test]
fn in_place_ocr_result_hides_on_first_blur_in_both_modes() {
    for minimal in [false, true] {
        let mut app = offline_app();
        app.settings.ocr_minimal = Some(minimal);
        app.set_mode(if minimal { Mode::Minimal } else { Mode::Bubble });
        app.snip.busy = true;
        app.snip.anchor_in_place = true;
        app.activation_changed(true);
        let revision = app.window_revision;
        app.handle_app_event(AppEvent::Ocr {
            seq: app.capture_seq,
            result: Ok("hello".into()),
        });
        assert_eq!(app.window_revision, revision);
        app.activation_changed(false);
        assert_eq!(app.mode, Mode::Hidden);
    }
}

#[test]
fn panel_shortcut_releases_capture_pixels_and_selection() {
    let mut app = GlosynApp::for_test();
    let monitor = screen::MonitorInfo {
        x: 0,
        y: 0,
        width: 100,
        height: 100,
        work_x: 0,
        work_y: 0,
        work_width: 100,
        work_height: 100,
        scale: 1.,
        is_primary: true,
    };
    app.snip.screenshot = Some(screen::Screenshot {
        image: image::RgbaImage::new(100, 100),
        monitor,
    });
    app.snip.start = Some(gpui_kit::point(1., 1.));
    app.snip.current = Some(gpui_kit::point(10., 10.));
    app.set_mode(Mode::Snip);
    app.apply_hotkey(HotkeyAction::Panel);
    app.apply_hotkey(HotkeyAction::Panel);
    assert_eq!(app.mode, Mode::Hidden);
    assert!(
        app.snip.screenshot.is_none() && app.snip.start.is_none() && app.snip.current.is_none()
    );
}

#[test]
fn truncated_model_stream_yields_failure_and_minimal_uses_the_other_service() {
    let mut app = GlosynApp::for_test();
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
            let (mut first, _, json) = receive_request(&listener).await;
            assert_eq!(json["model"], "0");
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
            assert!(app.minimal_text().is_empty());
            assert!(app.minimal.loading);
            let (mut second, _, json) = receive_request(&listener).await;
            assert_eq!(json["model"], "1");
            second.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"complete\"}}]}\n\ndata: [DONE]").await.unwrap();
            second.shutdown().await.unwrap();
            drop(second);
            while !app.bubble.cards[1].finished {
                let event = app.run_rx.recv().await.unwrap();
                app.handle_run_event(event);
            }
            assert_eq!(app.minimal.service, Some(low));
            assert_eq!(app.minimal_text(), "complete");
        }).await.unwrap();
    });
}

#[test]
fn replacement_preview_keeps_manual_direction_and_ignores_cancelled_events() {
    let mut app = offline_app();
    let capture = || selection::replacement::Captured {
        text: "hello".into(),
        target: None,
        warning: None,
    };
    app.settings.direct_replacement = true;
    app.preview_replacement(capture());
    let first = app.capture_seq;
    let pair = app.suggested_pair().unwrap().clone();
    app.set_target_language("fr");
    app.accept_suggested_pair();
    assert_eq!(app.settings.language_pair.as_ref(), Some(&pair));
    assert_eq!(
        config::load_from(&config::settings_path())
            .unwrap()
            .unwrap()
            .language_pair,
        Some(pair)
    );
    assert_eq!(app.bubble.target_lang, "fr");
    assert!(app.replacing() && app.suggested_pair().is_none());
    assert_eq!(app.mode, Mode::Minimal);
    app.set_target_language("zh-HANS");
    finish_dictionary(&mut app);
    assert!(app.primary_text().is_some() && !app.can_replace());
    app.confirm_replacement();
    assert!(!app.replacement_writing());
    app.close_panel();
    app.handle_app_event(AppEvent::ReplacementCaptured {
        seq: first,
        intent: SelectionIntent::Replace,
        result: Ok(capture()),
    });
    app.handle_app_event(AppEvent::ReplacementFinished {
        seq: first,
        result: Ok(selection::replacement::WriteResult { warning: None }),
    });
    assert!(!app.replacing());
    assert_eq!(app.mode, Mode::Hidden);
}

#[test]
fn replacement_key_upgrade_respects_existing_bindings_and_user_disabling() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    for (key, active) in [("Alt+Ctrl+R", false), ("Ctrl+Alt+S", true)] {
        std::fs::write(&path, format!(r#"{{"hotkeys":{{"ocr":"{key}"}}}}"#)).unwrap();
        let mut settings = config::load_from(&path).unwrap().unwrap();
        assert!(!settings.direct_replacement);
        assert_eq!(settings.hotkeys.active_combo(config::HK_OCR), Some(key));
        assert_eq!(
            settings.hotkeys.active_combo(config::HK_REPLACE),
            active.then_some("Ctrl+Alt+R")
        );
        validate_hotkeys(&settings).unwrap();
        settings.hotkeys.set_enabled(config::HK_REPLACE, true);
        assert_eq!(validate_hotkeys(&settings).is_ok(), active);
        settings.hotkeys.replace.clear();
        settings.normalize();
        assert!(settings.hotkeys.active_combo(config::HK_REPLACE).is_none());
    }
}

#[test]
fn language_preferences_survive_upgrade_and_control_translation_and_retry() {
    let mut app = offline_app();
    let path = config::settings_path();
    std::fs::write(&path, r#"{"targetLanguage":"ja"}"#).unwrap();
    app.settings = config::load_from(&path).unwrap().unwrap();
    assert!(app.settings.language_pair.is_none());
    assert_eq!(app.settings.translation_target("ja", ""), "zh-HANS");
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "ja".into(),
        foreign: "fr".into(),
    });
    config::save_to(&app.settings, &path).unwrap();
    app.settings = config::load_from(&path).unwrap().unwrap();
    app.settings.history_enabled = false;
    app.settings.services.enabled = vec![Service::Dictionary.name()];
    app.open_with_text("日本語です".into(), true);
    assert_eq!(app.bubble.target_lang, "fr");
    app.set_target_language("de");
    assert_eq!(app.bubble.target_lang, "de");
    app.retry_card(Service::Dictionary);
    assert_eq!(app.bubble.target_lang, "de");
    app.open_with_text("hello".into(), false);
    assert_eq!(app.bubble.target_lang, "ja");
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "en".into(),
        foreign: "de".into(),
    });
    app.open_with_text("This is an English sentence.".into(), false);
    assert_eq!(app.bubble.target_lang, "de");
    app.open_with_text("你好".into(), false);
    assert_eq!(app.bubble.target_lang, "en");
}

#[test]
fn composer_direction_rejects_empty_mixed_and_unknown_swaps() {
    let mut app = offline_app();
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "fr".into(),
        foreign: "ja".into(),
    });
    app.show_bubble(None);
    assert!(app.bubble.focus_composer);
    app.set_source_language("fr");
    assert!(!app.swap_languages());
    app.set_source_language("auto");
    for source in ["12345", "fix 这个 bug"] {
        app.on_source_edited(source.into());
        app.submit();
        assert!(!app.swap_languages());
    }
    app.on_source_edited(
        "La langue française est parlée dans de nombreuses régions du monde.".into(),
    );
    app.submit();
    assert_eq!(app.bubble.detected, "fr");
    assert_eq!(app.bubble.target_lang, "ja");
    app.on_source_edited("hello".into());
    app.submit();
    assert_eq!(app.bubble.target_lang, "fr");
    app.set_target_language("de");
    app.bubble.detected = "de".into();
    assert!(!app.maybe_reroute_same_language());
    assert_eq!(app.bubble.target_lang, "de");
}

#[test]
fn composer_suggestion_completion_cancels_debounce_and_never_runs_actions() {
    let mut app = offline_app();
    app.settings.auto_translate_ms = 250;
    app.on_source_edited("/anki".into());
    app.bubble.last_edit = Some(Instant::now() - Duration::from_secs(2));
    app.drain_events();
    assert!(!app.anki_syncing && app.settings_ui.is_none());
    app.on_source_edited("/te".into());
    app.apply_slash_suggestion("/tech", true);
    assert_eq!(app.bubble.source, "/tech ");
    assert!(app.pending_translation().is_none());
    assert!(app.bubble.focus_composer);
}

#[test]
fn automatic_submission_obeys_delay_ime_and_manual_override() {
    let mut app = offline_app();
    app.on_source_edited("hello".into());
    app.bubble.last_edit = Some(Instant::now() - Duration::from_secs(2));
    app.bubble.composing = true;
    app.drain_events();
    assert!(app.active_run.is_none() && app.pending_translation().is_none());
    app.bubble.composing = false;
    app.settings.auto_translate_ms = 0;
    app.drain_events();
    assert!(app.active_run.is_none() && app.pending_translation().is_none());
    assert!(app.bubble.cards.is_empty() && app.translation_handles.is_empty());
    app.settings.auto_translate_ms = 350;
    let edit = Instant::now() - LOCAL_PREVIEW_DELAY;
    app.bubble.last_edit = Some(edit);
    let submit = edit + Duration::from_millis(350);
    assert_eq!(app.translation_deadline(), Some(submit));
    assert_eq!(app.next_deadline(), Some(edit + LOCAL_PREVIEW_DELAY));
    app.drain_events();
    assert!(app.bubble.dirty);
    assert_eq!(app.next_deadline(), Some(submit));
    finish_dictionary(&mut app);
    let lookup = app.bubble.cards[0].run_id;
    let definition = app.primary_text().unwrap().to_owned();
    app.collapse_bubble_to_minimal();
    assert_eq!(app.mode, Mode::Bubble);
    assert_eq!(app.next_deadline(), Some(submit));
    app.submit();
    let id = app.active_run.as_ref().unwrap().id;
    app.drain_events();
    assert!(app.pending_translation().is_none() && app.translation_handles.is_empty());
    assert_eq!(app.active_run.as_ref().unwrap().id, id);
    assert_eq!(app.bubble.cards[0].run_id, lookup);
    assert_eq!(app.primary_text(), Some(definition.as_str()));
}

#[test]
fn automatic_submission_parses_slash_chain_like_manual_submit() {
    let mut manual = GlosynApp::for_test();
    manual.runtime = Some(tokio::runtime::Runtime::new().unwrap());
    manual.settings.history_enabled = false;
    manual.settings.services.enabled = vec![Service::Dictionary.name()];
    manual.bubble.source = "/ja /tech hello".into();
    manual.bubble.dirty = true;
    manual.submit();

    let mut automatic = GlosynApp::for_test();
    automatic.runtime = Some(tokio::runtime::Runtime::new().unwrap());
    automatic.settings.history_enabled = false;
    automatic.settings.services.enabled = vec![Service::Dictionary.name()];
    automatic.settings.auto_translate_ms = 100;
    automatic.bubble.source = "/ja /tech hello".into();
    automatic.bubble.dirty = true;
    automatic.bubble.last_edit = Some(Instant::now() - Duration::from_secs(1));
    automatic.drain_events();

    let manual_run = manual.active_run.as_ref().unwrap();
    let automatic_run = automatic.active_run.as_ref().unwrap();
    assert_eq!(automatic.bubble.source, manual.bubble.source);
    assert_eq!(automatic.bubble.target_lang, manual.bubble.target_lang);
    assert_eq!(
        automatic.bubble.llm_profile_override,
        manual.bubble.llm_profile_override
    );
    assert_eq!(automatic_run.request.text, manual_run.request.text);
    assert_eq!(
        automatic_run.request.target_lang,
        manual_run.request.target_lang
    );
    assert_eq!(
        automatic_run.settings.llm_profile,
        manual_run.settings.llm_profile
    );
}

#[test]
fn invalid_slash_command_is_not_retried_automatically_after_notice() {
    let mut app = offline_app();
    app.settings.auto_translate_ms = 100;
    app.bubble.source = "/polish".into();
    app.bubble.dirty = true;
    app.bubble.last_edit = Some(Instant::now() - Duration::from_secs(1));
    app.drain_events();
    assert!(app.active_run.is_none());
    assert!(app.notice.as_ref().is_some_and(|n| n.error));
    assert!(app.pending_translation().is_none());

    app.on_source_edited("/polish hello".into());
    assert!(app.pending_translation().is_some());
}

#[test]
fn typed_cache_preview_defers_network_reroute_and_history_until_submit() {
    let mut app = offline_app();
    app.settings.auto_translate_ms = 5000;
    app.settings.history_enabled = true;
    app.settings.services.enabled = vec![Service::Google.name(), Service::IndexTranslate.name()];
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "fr".into(),
        foreign: "en".into(),
    });
    let request = Request {
        text: "bonjour".into(),
        source_lang: "auto".into(),
        target_lang: "fr".into(),
        translation_only: false,
        polish: false,
    };
    let key = QueryKey::new(&request, Service::Google, &app.settings);
    app.translation_cache.insert(
        key,
        &translate::ProviderResult {
            text: request.text.clone(),
            detected_lang: "fr".into(),
            ..Default::default()
        },
    );
    app.on_source_edited(request.text.clone());
    app.bubble.last_edit = Some(Instant::now() - LOCAL_PREVIEW_DELAY);
    app.drain_events();
    assert_eq!(app.primary_text(), Some("bonjour"));
    assert_eq!(app.bubble.target_lang, "fr");
    assert!(app.bubble.dirty && !app.bubble.auto_rerouted);
    assert!(app.translation_handles.is_empty() && app.lexical_handle.is_none());
    assert_eq!(app.next_deadline(), app.translation_deadline());
    app.choose_primary(Service::Google);
    assert!(!app.history_dirty && app.history_writer.is_none());
    app.on_source_edited("next".into());
    assert!(app.primary_text().is_none() && app.history_writer.is_none());
    app.settings.glossary = "bonjour = hello".into();
    app.on_source_edited(request.text);
    app.bubble.last_edit = Some(Instant::now() - LOCAL_PREVIEW_DELAY);
    app.drain_events();
    assert_eq!(app.primary_text(), Some("bonjour"));
    assert!(!app.bubble.cards.is_empty() && app.translation_handles.is_empty());
    assert_eq!(app.next_deadline(), app.translation_deadline());
}

#[test]
fn typed_offline_preview_only_records_the_committed_word() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.auto_translate_ms = 5000;
    app.history_writer =
        Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
    for word in ["hello", "world"] {
        app.on_source_edited(word.into());
        app.bubble.last_edit = Some(Instant::now() - LOCAL_PREVIEW_DELAY);
        app.drain_events();
        finish_dictionary(&mut app);
        assert!(app.primary_text().is_some() && !app.history_dirty);
    }
    app.bubble.last_edit = Some(Instant::now() - Duration::from_secs(6));
    app.drain_events();
    assert!(!app.bubble.dirty && app.translation_handles.is_empty());
    app.flush_history().unwrap();
    let history = HistoryStore::try_load_from(&path).unwrap();
    assert_eq!(history.entries.len(), 1);
    assert_eq!(history.entries[0].source, "world");
}

#[test]
fn typed_preview_keeps_a_history_deletion_when_the_debounce_expires() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.auto_translate_ms = 5000;
    app.history_writer =
        Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
    app.open_with_text("hello".into(), false);
    finish_dictionary(&mut app);
    app.on_source_edited("hello".into());
    app.bubble.last_edit = Some(Instant::now() - LOCAL_PREVIEW_DELAY);
    app.drain_events();
    assert!(app.bubble.dirty && app.primary_text().is_some());
    assert!(
        app.edit_history_at(&path, |h| h.remove("hello", "zh-HANS"))
            .unwrap()
    );
    app.history_writer =
        Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
    app.bubble.last_edit = Some(Instant::now() - Duration::from_secs(6));
    app.drain_events();
    assert!(!app.bubble.dirty && app.primary_text().is_some());
    app.flush_history().unwrap();
    assert!(
        HistoryStore::try_load_from(&path)
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn ready_result_is_copyable_while_only_the_slow_and_failed_cards_change() {
    let Some(mut clipboard) = selection::isolated_clipboard() else {
        return;
    };
    let mut app = offline_app();
    app.settings.services.enabled.clear();
    let [fast, slow, failed] = std::array::from_fn(|_| app.settings.services.add_custom());
    app.bubble.source = "three engines".into();
    app.bubble.cards = vec![
        CardState::new(fast),
        CardState::new(slow),
        CardState::new(failed),
    ];
    app.bubble.cards[0].text = "即时结果".into();
    app.bubble.cards[0].finished = true;
    app.bubble.cards[1].streaming = true;
    app.bubble.cards[2].error = Some("超时".into());
    app.bubble.cards[2].finished = true;
    let copy = app
        .settings
        .hotkeys
        .active_combo(config::HK_APP_COPY_PRIMARY)
        .unwrap()
        .to_owned();
    assert_eq!(crate::ui::user_hotkey(&mut app, &copy), Some(true));
    assert_eq!(clipboard.get_text().unwrap(), "即时结果");
    app.stop_card(slow);
    assert!(app.bubble.cards.iter().all(CardState::is_terminal));
    let next = app.next_run_id;
    app.retry_card(failed);
    assert_eq!(app.next_run_id, next + 1);
    assert_eq!(app.bubble.cards[2].run_id, next);
    assert!(app.bubble.cards[2].streaming);
    assert_eq!(app.bubble.cards[1].error.as_deref(), Some("已停止生成"));
    assert_eq!(app.primary_text(), Some("即时结果"));
    assert_eq!(app.bubble.cards[0].run_id, 0);
    assert_eq!(app.bubble.cards[1].run_id, 0);
}

#[test]
fn one_refresh_uses_priority_and_retry_failure_saves_remaining_result() {
    for stopped in [false, true] {
        let mut app = offline_app();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        app.settings.history_enabled = true;
        app.history_writer =
            Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
        app.settings.services.enabled.clear();
        let first = app.settings.services.add_custom();
        let second = app.settings.services.add_custom();
        app.bubble.source = "two words".into();
        app.active_run = Some(TranslationRun::fixture(
            0,
            &app.bubble.source,
            "en",
            "zh-HANS",
        ));
        app.bubble.cards = vec![CardState::new(first), CardState::new(second)];
        app.run_tx
            .send(RunEvent::Started {
                run_id: 0,
                service: second,
            })
            .unwrap();
        app.run_tx
            .send(RunEvent::Streaming {
                run_id: 0,
                service: second,
                offset: 0,
                text: "预览".into(),
            })
            .unwrap();
        app.drain_events();
        assert_eq!(app.minimal_text(), "预览");
        for (service, text) in [(second, "乙"), (first, "甲")] {
            app.run_tx
                .send(RunEvent::Done {
                    run_id: 0,
                    service,
                    result: Box::new(translate::ProviderResult {
                        text: text.into(),
                        ..Default::default()
                    }),
                })
                .unwrap();
        }
        app.drain_events();
        assert_eq!(app.primary_text(), Some("甲"));
        app.retry_card(first);
        if stopped {
            app.stop_card(first);
        } else {
            app.handle_run_event(RunEvent::Failed {
                run_id: app.bubble.cards[0].run_id,
                service: first,
                message: "超时".into(),
                partial: "半句".into(),
            });
        }
        app.flush_history().unwrap();
        assert_eq!(app.primary_text(), Some("乙"));
        assert_eq!(
            HistoryStore::try_load_from(&path).unwrap().entries[0].translation,
            "乙"
        );
        app.history_writer =
            Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
        app.bubble.cards[0].service = Service::Dictionary;
        app.bubble.cards[0].text = "释义".into();
        app.bubble.cards[0].error = None;
        app.retry_card(second);
        assert!(app.primary_card().is_none());
        if stopped {
            app.stop_card(second);
        } else {
            app.handle_run_event(RunEvent::Failed {
                run_id: app.bubble.cards[1].run_id,
                service: second,
                message: "超时".into(),
                partial: String::new(),
            });
        }
        app.flush_history().unwrap();
        assert_eq!(app.primary_text(), Some("释义"));
        assert_eq!(
            HistoryStore::try_load_from(&path).unwrap().entries[0].translation,
            "释义"
        );
    }
}

#[test]
fn cache_hit_retry_disable_and_config_change_reach_the_correct_service() {
    let mut app = offline_app();
    let dir = tempfile::tempdir().unwrap();
    app.history_writer = Some(
        HistoryWriter::new(dir.path().join("history.json"), app.history.clone(), || {}).unwrap(),
    );
    app.settings.history_enabled = true;
    app.open_with_text("hello".into(), false);
    finish_dictionary(&mut app);
    let expected = app.primary_text().unwrap().to_owned();
    app.open_with_text("hello".into(), false);
    assert_eq!(app.primary_text(), Some(expected.as_str()));
    assert!(app.translation_handles.is_empty());
    app.submit();
    finish_dictionary(&mut app);
    app.settings.glossary = "hello = 您好".into();
    app.open_with_text("hello".into(), false);
    assert_eq!(app.primary_text(), Some(expected.as_str()));
    assert!(app.translation_handles.is_empty());
    app.settings.history_enabled = false;
    app.open_with_text("hello".into(), false);
    finish_dictionary(&mut app);
    app.flush_history().unwrap();
}

#[test]
fn primary_copy_and_preview_skip_partial_and_failed_text() {
    let mut app = GlosynApp::for_test();
    let mut a = CardState::new(Service::IndexTranslate);
    a.streaming = true;
    a.text = "半句".into();
    let mut b = CardState::new(Service::Google);
    b.text = "完整译文".into();
    b.finished = true;
    app.bubble.cards = vec![a, b];
    for mode in [Mode::Bubble, Mode::Minimal] {
        app.mode = mode;
        app.minimal.select_result(&app.bubble.cards);
        assert_eq!(app.primary_text(), Some("完整译文"));
        app.stop_card(Service::IndexTranslate);
        assert_eq!(app.primary_text(), Some("完整译文"));
    }
    app.stop_card(Service::Google);
    assert_eq!(app.primary_text(), None);
}

#[test]
#[ignore = "manual request count and latency benchmark"]
fn measure_translation_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let mut app = GlosynApp::for_test();
    app.history_writer = Some(
        HistoryWriter::new(dir.path().join("history.json"), app.history.clone(), || {}).unwrap(),
    );
    app.settings.services.enabled.clear();
    app.settings.services.add_custom();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let api = &mut app.settings.services.custom[0].api;
    api.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    api.model = "local".into();
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let server = runtime.spawn(async move {
        loop {
            let (mut socket, _, body) = receive_request(&listener).await;
            let burst = body["messages"][1]["content"] == "burst sample";
            counter.fetch_add(1, Ordering::Relaxed);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(if burst { 800 } else { 25 })).await;
                let response = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"完整译文\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                // Replaced requests can already have closed their connection.
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    app.runtime = Some(runtime);
    for scenario in ["unique", "repeat", "burst"] {
        let mut elapsed = Vec::new();
        let mut preview = Vec::new();
        let before = requests.load(Ordering::Relaxed);
        let samples = if scenario == "burst" { 1 } else { 50 };
        for i in 0..samples {
            let start = Instant::now();
            let raw = match scenario {
                "unique" => format!("sample text {i}"),
                "repeat" => "sample text 49".into(),
                _ => "burst sample".into(),
            };
            for n in 0..if scenario == "burst" { 10 } else { 1 } {
                app.start_translation(raw.clone(), "en".into(), "zh-HANS".into());
                if n < 9 && scenario == "burst" {
                    if n == 0 {
                        while requests.load(Ordering::Relaxed) == before {
                            assert!(start.elapsed() < Duration::from_secs(2));
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(45));
                }
            }
            let mut first = None;
            loop {
                if !app.bubble.cards[0].text.is_empty() {
                    first.get_or_insert_with(|| start.elapsed().as_micros());
                }
                if app.bubble.cards[0].is_terminal() {
                    break;
                }
                let event = app.runtime.as_ref().unwrap().block_on(async {
                    tokio::time::timeout(Duration::from_secs(3), app.run_rx.recv())
                        .await
                        .unwrap()
                        .unwrap()
                });
                app.handle_run_event(event);
            }
            assert_eq!(app.bubble.cards[0].text, "完整译文");
            preview.push(first.unwrap());
            elapsed.push(start.elapsed().as_micros());
        }
        elapsed.sort();
        preview.sort();
        let count = requests.load(Ordering::Relaxed) - before;
        let p95 = samples * 95_usize / 100;
        eprintln!(
            "{scenario} n={samples} requests={count} preview_p50/p95={}/{}us complete_p50/p95={}/{}us",
            preview[samples / 2],
            preview[p95],
            elapsed[samples / 2],
            elapsed[p95]
        );
    }
    // Include the real input debounce in the time to a copyable cached result.
    app.bubble.target_lang_manual = true;
    let before = requests.load(Ordering::Relaxed);
    let mut typed = Vec::new();
    for _ in 0..50 {
        let start = Instant::now();
        app.on_source_edited("sample text 49".into());
        while app.primary_text().is_none() {
            assert!(start.elapsed() < Duration::from_secs(2));
            let due = app.next_deadline().unwrap();
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            app.drain_events();
        }
        typed.push(start.elapsed().as_micros());
        assert_eq!(app.primary_text(), Some("完整译文"));
        assert!(app.bubble.dirty && app.translation_handles.is_empty());
    }
    typed.sort();
    let count = requests.load(Ordering::Relaxed) - before;
    assert_eq!(count, 0);
    eprintln!(
        "typed_cache n=50 requests={count} copyable_p50/p95={}/{}us",
        typed[25], typed[47]
    );
    server.abort();
}

#[test]
fn glossary_badge_matches_the_prompts_sent_to_each_chunk() {
    let mut app = GlosynApp::for_test();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    app.runtime = Some(runtime);
    app.settings.history_enabled = false;
    app.settings.glossary = "machine learning=机器学习".into();
    app.settings.services.enabled.clear();
    app.settings.services.add_custom();
    let api = &mut app.settings.services.custom[0].api;
    api.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    api.model = "split".into();
    app.start_translation(
        format!("{} machine learning", "x".repeat(1791)),
        "en".into(),
        "zh-HANS".into(),
    );
    let runtime = app.runtime.take().unwrap();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(6), async {
            for suffix in ["machine", "learning"] {
                let (mut socket, _, body) = receive_request(&listener).await;
                assert!(body["messages"][1]["content"].as_str().unwrap().ends_with(suffix));
                assert!(!body["messages"][0]["content"].as_str().unwrap().contains("机器学习"));
                let content = serde_json::json!({"choices":[{"delta":{"content":"结果"},"finish_reason":"stop"}]});
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {content}\n\ndata: [DONE]\n\n");
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            loop {
                let event = app.run_rx.recv().await.unwrap();
                assert!(!matches!(event, RunEvent::Failed { .. }), "{event:?}");
                let done = matches!(event, RunEvent::Done { .. });
                app.handle_run_event(event);
                if done {
                    break;
                }
            }
        }).await.unwrap();
    });
    let card = app.primary_card().unwrap();
    assert!(card.complete());
    assert_eq!(card.glossary_matches, 0);
}

#[test]
fn custom_models_route_independent_requests_and_keep_the_first_complete_result() {
    let mut app = GlosynApp::for_test();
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
        [high]
    );
    app.dispatch_deferred_services();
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
                assert_eq!(app.minimal.service, Some(low));
                assert_eq!(app.minimal_text(), "lower");
                assert_eq!(app.bubble.cards.iter().find(|c| c.service == service).unwrap().text, text);
            }
            app.choose_primary(high);
            assert_eq!(app.primary_text(), Some("preferred"));
            app.expand_minimal_to_bubble();
            app.collapse_bubble_to_minimal();
            assert_eq!(app.minimal_text(), "preferred");
        }).await.expect("local models completed");
    });
}

#[test]
fn mixed_language_replacement_is_not_blocked_and_respects_user_language_pair() {
    let mut app = offline_app();
    app.settings.services.enabled = vec![Service::Google.name()];
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "zh-HANS".into(),
        foreign: "en".into(),
    });
    let target = selection::replacement::Target::browser_for_test();
    assert!(target.supports_direct());
    app.preview_replacement(selection::replacement::Captured {
        text: "i need 爱你".into(),
        target: Some(target),
        warning: None,
    });
    assert!(app.bubble.source_mixed);
    assert!(app.bubble.detected.is_empty());
    assert_eq!(app.bubble.target_lang, "zh-HANS");

    let run_id = app.active_run.as_ref().unwrap().id;
    // Simulate provider translating mixed text to Chinese and reporting detected_lang = zh-HANS
    app.handle_run_event(RunEvent::Done {
        run_id,
        service: Service::Google,
        result: Box::new(translate::ProviderResult {
            text: "我需要爱你".into(),
            detected_lang: "zh-HANS".into(),
            ..Default::default()
        }),
    });
    // Mixed text must keep detected empty, must NOT be blocked, and must allow Replace
    assert!(app.bubble.detected.is_empty());
    assert_eq!(app.replacement_issue(), None);
    assert!(app.can_replace());

    // Quick-toggle switches between native and foreign in user's language_pair
    assert_eq!(app.alternate_replacement_target().as_deref(), Some("en"));
    app.toggle_replacement_target();
    assert_eq!(app.bubble.target_lang, "en");
    assert_eq!(
        app.alternate_replacement_target().as_deref(),
        Some("zh-HANS")
    );

    // Non-Chinese native language_pair is respected (no hardcoded Chinese assumption)
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "en".into(),
        foreign: "ja".into(),
    });
    app.bubble.target_lang = "en".into();
    assert_eq!(app.alternate_replacement_target().as_deref(), Some("ja"));
    app.toggle_replacement_target();
    assert_eq!(app.bubble.target_lang, "ja");
    assert_eq!(app.alternate_replacement_target().as_deref(), Some("en"));
}

#[test]
fn cached_native_language_reroute_keeps_replacement() {
    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.services.enabled = vec![Service::Google.name()];
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "fr".into(),
        foreign: "en".into(),
    });
    for (target, text) in [("fr", "bonjour"), ("en", "hello")] {
        let request = Request {
            text: "bonjour".into(),
            source_lang: "auto".into(),
            target_lang: target.into(),
            translation_only: true,
            polish: false,
        };
        let key = QueryKey::new(&request, Service::Google, &app.settings);
        app.translation_cache.insert(
            key,
            &translate::ProviderResult {
                text: text.into(),
                detected_lang: "fr".into(),
                ..Default::default()
            },
        );
    }
    app.preview_replacement(selection::replacement::Captured {
        text: "bonjour".into(),
        target: Some(selection::replacement::Target::browser_for_test()),
        warning: None,
    });
    assert_eq!(app.primary_text(), Some("hello"));
    assert_eq!(app.bubble.target_lang, "en");
    assert!(app.replacing());
    assert!(app.can_replace());
}

#[test]
fn monolingual_same_language_result_auto_reroutes_once_without_looping() {
    let mut app = offline_app();
    app.settings.services.enabled = vec![Service::Google.name()];
    app.settings.language_pair = Some(languages::LanguagePair {
        native: "fr".into(),
        foreign: "en".into(),
    });
    app.preview_replacement(selection::replacement::Captured {
        text: "bonjour".into(),
        target: Some(selection::replacement::Target::browser_for_test()),
        warning: None,
    });
    // Local script detection only sees "latin", so target initially picks native ("fr")
    assert_eq!(app.bubble.target_lang, "fr");
    assert!(!app.bubble.source_mixed);
    assert!(!app.bubble.auto_rerouted);

    let first_run = app.active_run.as_ref().unwrap().id;
    app.handle_run_event(RunEvent::Done {
        run_id: first_run,
        service: Service::Google,
        result: Box::new(translate::ProviderResult {
            text: "bonjour".into(),
            detected_lang: "fr".into(),
            ..Default::default()
        }),
    });
    // Should auto-reroute to foreign ("en"), preserve replacement preview, and set auto_rerouted
    assert!(app.bubble.auto_rerouted);
    assert!(app.replacing());
    assert_eq!(app.bubble.target_lang, "en");
    let second_run = app.active_run.as_ref().unwrap().id;
    assert_ne!(second_run, first_run);

    // A second identical response must not reroute again
    app.handle_run_event(RunEvent::Done {
        run_id: second_run,
        service: Service::Google,
        result: Box::new(translate::ProviderResult {
            text: "bonjour".into(),
            detected_lang: "en".into(),
            ..Default::default()
        }),
    });
    assert_eq!(app.active_run.as_ref().unwrap().id, second_run);
}

#[test]
fn failed_update_install_retains_staged_artifact_for_retry() {
    use crate::updater::UpdateState;

    let mut app = offline_app();
    let UpdateState::ReadyToRestart { info, .. } = ready_update_for_test() else {
        unreachable!()
    };
    stage_update_for_test(&mut app);
    app.update_state = UpdateState::Installing;
    app.handle_app_event(AppEvent::Update(UpdateEvent::Installed {
        info: info.clone(),
        result: Err("file locked by antivirus".into()),
    }));
    match &app.update_state {
        UpdateState::Failed {
            message,
            info: Some(i),
            staged: Some(_),
        } => {
            assert_eq!(message, "file locked by antivirus");
            assert_eq!(i.tag, info.tag);
        }
        other => panic!("expected Failed with retained staged update, got {other:?}"),
    }
    assert_eq!(
        app.tray_menu_state.lock().unwrap().update_label.as_deref(),
        Some("新版本 v99.0.0 安装失败（点击重试）")
    );
}

#[test]
fn minimal_temp_style_retranslates_without_mutating_saved_default_or_replacement_and_ocr() {
    config::isolate_data_dir();
    let mut app = offline_app();
    config::save(&app.settings).unwrap();
    let saved_before = std::fs::read(config::settings_path()).unwrap();
    app.mode = Mode::Minimal;
    app.bubble.source = "hello".into();
    app.minimal.ocr_text = None;
    app.set_temp_llm_profile("technical");
    assert!(
        app.active_run.is_some(),
        "Minimal style change starts a new run"
    );
    assert_eq!(app.active_llm_profile(), "technical");
    assert_eq!(app.settings.llm_profile, "standard");
    assert_eq!(
        std::fs::read(config::settings_path()).unwrap(),
        saved_before
    );

    let mut app = offline_app();
    app.preview_replacement(selection::replacement::Captured {
        text: "hello".into(),
        target: Some(selection::replacement::Target::browser_for_test()),
        warning: None,
    });
    assert!(app.replacing());
    let run_id = app
        .active_run
        .as_ref()
        .expect("replacement preview starts")
        .id;
    let next_run = app.next_run_id;
    app.set_temp_llm_profile("technical");
    assert_eq!(app.active_run.as_ref().unwrap().id, run_id);
    assert_eq!(app.next_run_id, next_run);

    let mut app = offline_app();
    app.snip.text_only = true;
    start_test_ocr(&mut app);
    app.handle_app_event(AppEvent::Ocr {
        seq: app.capture_seq,
        result: Ok("world".into()),
    });
    assert_eq!(app.mode, Mode::Minimal);
    assert_eq!(app.minimal.ocr_text.as_deref(), Some("world"));
    let next_run = app.next_run_id;
    app.set_temp_llm_profile("technical");
    assert!(app.active_run.is_none());
    assert_eq!(app.next_run_id, next_run);
    assert!(app.bubble.cards.is_empty());
    // Even if a source is present, OCR-only mode must not re-translate on style keys.
    app.bubble.source = "hello".into();
    app.set_temp_llm_profile("academic");
    assert!(app.active_run.is_none());
    assert_eq!(app.next_run_id, next_run);
}

#[test]
fn flashcard_reviews_persist_fsrs_schedule_and_context_through_history_writer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let future = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 30 * 86_400;
    let mut store = HistoryStore::default();
    store.entries = [
        HistoryEntry {
            source: "alpha".into(),
            translation: "甲".into(),
            target_lang: "zh-HANS".into(),
            starred: true,
            mastery: 1,
            context_sentence: "Alpha appears in this sentence.".into(),
            ..Default::default()
        },
        HistoryEntry {
            source: "beta".into(),
            translation: "乙".into(),
            target_lang: "zh-HANS".into(),
            starred: true,
            mastery: 0,
            stability: 3.5,
            difficulty: 6.5,
            next_review_at: future,
            context_sentence: "Beta appears in this sentence.".into(),
            ..Default::default()
        },
        HistoryEntry {
            source: "gamma".into(),
            translation: "丙".into(),
            target_lang: "zh-HANS".into(),
            starred: true,
            mastery: 2,
            context_sentence: "Gamma appears in this sentence.".into(),
            ..Default::default()
        },
    ]
    .map(Arc::new)
    .into();
    store.save_to(&path).unwrap();
    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.history = Arc::new(store);
    app.history_writer =
        Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
    let deck_before: Vec<String> = app
        .flashcard_deck(10)
        .into_iter()
        .map(|entry| entry.source)
        .collect();
    assert_eq!(deck_before, ["alpha", "gamma", "beta"]);

    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    app.record_flashcard_review("alpha", "zh-HANS", true);
    app.record_flashcard_review("gamma", "zh-HANS", false);
    app.flush_history().unwrap();
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let disk = HistoryStore::try_load_from(&path).unwrap();
    let alpha = disk.lookup("alpha", "zh-HANS").unwrap();
    assert_eq!(alpha.review_count, 1);
    assert_eq!(alpha.mastery, 2);
    assert!((alpha.stability - 1.0).abs() < 1e-5);
    assert!((alpha.difficulty - 4.7).abs() < 1e-4);
    assert!(alpha.last_reviewed_at >= before && alpha.last_reviewed_at <= after);
    assert_eq!(alpha.next_review_at, alpha.last_reviewed_at + 86_400);
    assert_eq!(alpha.context_sentence, "Alpha appears in this sentence.");

    let gamma = disk.lookup("gamma", "zh-HANS").unwrap();
    assert_eq!(gamma.review_count, 1);
    assert_eq!(gamma.mastery, 0);
    assert!((gamma.stability - 0.5).abs() < 1e-5);
    assert!((gamma.difficulty - 5.8).abs() < 1e-4);
    assert!(gamma.last_reviewed_at >= before && gamma.last_reviewed_at <= after);
    assert_eq!(gamma.next_review_at, gamma.last_reviewed_at + 600);
    assert_eq!(gamma.context_sentence, "Gamma appears in this sentence.");

    let beta = disk.lookup("beta", "zh-HANS").unwrap();
    assert_eq!(beta.review_count, 0);
    assert_eq!(beta.mastery, 0);
    assert!((beta.stability - 3.5).abs() < 1e-5);
    assert!((beta.difficulty - 6.5).abs() < 1e-4);
    assert_eq!(beta.next_review_at, future);
    assert_eq!(beta.context_sentence, "Beta appears in this sentence.");

    let deck_after: Vec<String> = app
        .flashcard_deck(10)
        .into_iter()
        .map(|entry| entry.source)
        .collect();
    assert_eq!(deck_after, ["gamma", "beta", "alpha"]);
}

#[test]
fn history_search_handles_pinyin_fuzzy_dedup_capacity_and_removal() {
    fn hit_sources(store: &HistoryStore, query: &str, starred_only: bool) -> Vec<String> {
        store
            .search_indices(query, starred_only)
            .into_iter()
            .map(|index| store.entries[index].source.clone())
            .collect()
    }

    let mut store = HistoryStore::default();
    for (source, translation, starred, context) in [
        ("翻译", "translate", false, "请翻译这段文字。"),
        ("用户配置", "user configuration", true, "打开用户配置面板。"),
        ("设置", "settings", true, "修改设置并保存。"),
        ("数据", "data", false, "同步数据到云端。"),
        ("ephemeral", "短暂的", false, "The joy was ephemeral."),
        ("config", "配置", false, "Load the config first."),
        (
            "retry_interval_ms",
            "重试间隔",
            false,
            "Tune retry_interval_ms carefully.",
        ),
    ] {
        store.record(HistoryEntry {
            source: source.into(),
            translation: translation.into(),
            target_lang: "zh-HANS".into(),
            starred,
            context_sentence: context.into(),
            ..Default::default()
        });
    }

    assert_eq!(hit_sources(&store, "fy", false), ["翻译"]);
    assert_eq!(hit_sources(&store, "fy", true), Vec::<String>::new());
    assert_eq!(hit_sources(&store, "yhpz", false), ["用户配置"]);
    let pz = hit_sources(&store, "pz", true);
    assert_eq!(pz.first().map(String::as_str), Some("用户配置"));
    let sj = hit_sources(&store, "sj", false);
    assert!(sj.iter().any(|source| source == "数据"), "{sj:?}");
    assert!(sj.iter().any(|source| source == "设置"), "{sj:?}");
    assert_eq!(hit_sources(&store, "ephml", false), ["ephemeral"]);
    let confgi = hit_sources(&store, "confgi", false);
    assert_eq!(confgi.first().map(String::as_str), Some("config"));
    assert!(
        hit_sources(&store, "rtry", false)
            .iter()
            .any(|source| source == "retry_interval_ms")
    );
    assert!(
        hit_sources(&store, "fy translate", false)
            .iter()
            .any(|source| source == "翻译")
    );
    assert_eq!(hit_sources(&store, "yhpz 配置", true), ["用户配置"]);

    // Deduplicating a lookup keeps the star, context, and searchability.
    let count_before = store.entries.len();
    store.record(HistoryEntry {
        source: "用户配置".into(),
        translation: "user settings".into(),
        target_lang: "zh-HANS".into(),
        ..Default::default()
    });
    assert_eq!(store.entries.len(), count_before);
    let deduped = store.lookup("用户配置", "zh-HANS").unwrap();
    assert!(deduped.starred);
    assert_eq!(deduped.context_sentence, "打开用户配置面板。");
    assert!(deduped.lookup_count >= 2);
    assert_eq!(hit_sources(&store, "yhpz", false), ["用户配置"]);

    // Capacity trimming evicts oldest unstarred lookups but keeps starred vocabulary searchable.
    for index in 0..(crate::history::MAX_UNSTARRED + 25) {
        store.record(HistoryEntry {
            source: format!("词{index}"),
            translation: format!("filler {index}"),
            target_lang: "zh-HANS".into(),
            ..Default::default()
        });
    }
    assert_eq!(store.starred_count(), 2);
    assert_eq!(store.unstarred_count(), crate::history::MAX_UNSTARRED);
    assert_eq!(store.entries.len(), crate::history::MAX_UNSTARRED + 2);
    assert!(store.lookup("翻译", "zh-HANS").is_none());
    assert_eq!(hit_sources(&store, "yhpz", false), ["用户配置"]);
    assert_eq!(hit_sources(&store, "fy", false), Vec::<String>::new());
    for index in store.search_indices("filler", false) {
        assert!(index < store.entries.len());
    }

    assert!(store.remove("用户配置", "zh-HANS"));
    assert!(store.search_indices("yhpz", true).is_empty());
    assert_eq!(store.starred_count(), 1);
    store.clear_unstarred();
    assert_eq!(store.entries.len(), 1);
    assert_eq!(store.entries[0].source, "设置");
    assert!(
        store
            .search_indices("sj", false)
            .iter()
            .all(|&index| index < store.entries.len())
    );

    store.record(HistoryEntry {
        source: "翻译".into(),
        translation: "translate".into(),
        target_lang: "zh-HANS".into(),
        starred: true,
        context_sentence: "第二次语境".into(),
        ..Default::default()
    });
    assert_eq!(hit_sources(&store, "fy", true), ["翻译"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    store.save_to(&path).unwrap();
    let reloaded = HistoryStore::try_load_from(&path).unwrap();
    assert_eq!(hit_sources(&reloaded, "fy", true), ["翻译"]);
    assert_eq!(hit_sources(&reloaded, "sz", false), ["设置"]);
}

#[test]
fn legacy_v051_settings_and_history_upgrade_with_wave2_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let settings_path = dir.path().join("settings.json");
    std::fs::write(
        &settings_path,
        r#"{
            "targetLanguage": "ja",
            "historyEnabled": false,
            "glossary": "legacy = 旧版",
            "uiScale": 1.1,
            "services": { "enabled": ["dictionary"], "order": ["dictionary"] },
            "hotkeys": { "panel": "Alt+Space" }
        }"#,
    )
    .unwrap();
    let mut settings = config::load_from(&settings_path).unwrap().unwrap();
    assert_eq!(settings.target_language, "ja");
    assert!(!settings.history_enabled);
    assert_eq!(settings.glossary, "legacy = 旧版");
    assert_eq!(settings.hotkeys.panel, "Alt+Space");
    assert_eq!(settings.backdrop_style, config::BackdropStyle::Solid);
    assert!(settings.merge_dictionary_cards);
    assert!(!settings.onboarding_dismissed);

    settings.backdrop_style = config::BackdropStyle::Acrylic;
    settings.merge_dictionary_cards = false;
    settings.onboarding_dismissed = true;
    config::save_to(&settings, &settings_path).unwrap();
    let raw = std::fs::read_to_string(&settings_path).unwrap();
    assert!(raw.contains("\"backdropStyle\": \"acrylic\""), "{raw}");
    assert!(raw.contains("\"mergeDictionaryCards\": false"), "{raw}");
    assert!(raw.contains("\"onboardingDismissed\": true"), "{raw}");
    let restored = config::load_from(&settings_path).unwrap().unwrap();
    assert_eq!(restored, settings);
    assert_eq!(restored.backdrop_style, config::BackdropStyle::Acrylic);
    assert!(!restored.merge_dictionary_cards);
    assert!(restored.onboarding_dismissed);

    let history_path = dir.path().join("history.json");
    std::fs::write(
        &history_path,
        r#"{"entries":[{"source":"hello","translation":"你好","starred":true,"sourceLang":"en","targetLang":"zh-HANS","service":"dictionary"}]}"#,
    )
    .unwrap();
    let mut history = HistoryStore::try_load_from(&history_path).unwrap();
    let legacy = history.lookup("hello", "zh-HANS").unwrap();
    assert!(legacy.starred);
    assert_eq!(legacy.lookup_count, 1);
    assert_eq!(legacy.context_sentence, "");
    assert_eq!(legacy.review_count, 0);
    assert_eq!(legacy.mastery, 0);
    assert_eq!(legacy.stability, 0.0);
    assert_eq!(legacy.difficulty, 0.0);
    assert_eq!(legacy.next_review_at, 0);

    history.record(HistoryEntry {
        source: "翻译".into(),
        translation: "translate".into(),
        starred: true,
        context_sentence: "请翻译这段文字。".into(),
        stability: 2.0,
        difficulty: 4.7,
        next_review_at: 1234,
        ..Default::default()
    });
    history.save_to(&history_path).unwrap();
    let reloaded = HistoryStore::try_load_from(&history_path).unwrap();
    let old = reloaded.lookup("hello", "zh-HANS").unwrap();
    assert!(old.starred && old.context_sentence.is_empty());
    assert_eq!(old.stability, 0.0);
    assert_eq!(old.next_review_at, 0);
    let new = reloaded.lookup("翻译", "zh-HANS").unwrap();
    assert_eq!(new.context_sentence, "请翻译这段文字。");
    assert_eq!(new.stability, 2.0);
    assert_eq!(new.difficulty, 4.7);
    assert_eq!(new.next_review_at, 1234);
    assert!(reloaded.search_indices("fy", true).iter().any(|&index| {
        reloaded
            .entries
            .get(index)
            .is_some_and(|entry| entry.source == "翻译")
    }));
}

fn start_dictionary_cache_query(app: &mut GlosynApp, text: &str) {
    app.open_with_text(text.into(), false);
    // Keep the history writer out of cache tests; history_enabled still gates the cache.
    app.bubble.dirty = true;
}

#[test]
fn disk_translation_cache_loads_on_first_query_and_reuses_across_instances() {
    config::isolate_data_dir();
    let path = config::translation_cache_path();
    let mut first = offline_app();
    first.settings.history_enabled = true;
    first.settings.disk_cache_enabled = true;
    assert!(!first.translation_cache_loaded);
    assert!(first.translation_cache.is_empty());
    assert!(!path.exists());

    start_dictionary_cache_query(&mut first, "hello");
    assert!(first.translation_cache_loaded);
    finish_dictionary(&mut first);
    let expected = first.primary_text().expect("dictionary result").to_owned();
    assert!(first.translation_cache.is_dirty());
    assert!(
        !path.exists(),
        "the cache is written when exiting, not on Done"
    );
    assert!(first.finish_history_on_exit());
    assert!(path.exists());
    assert!(!first.translation_cache.is_dirty());

    let mut second = offline_app();
    second.settings.history_enabled = true;
    second.settings.disk_cache_enabled = true;
    assert!(!second.translation_cache_loaded);
    assert!(second.translation_cache.is_empty());
    assert!(
        path.exists(),
        "constructing the app must not touch the cache file"
    );

    second.open_with_text("hello".into(), false);
    assert!(second.translation_cache_loaded);
    assert_eq!(second.primary_text(), Some(expected.as_str()));
    assert!(
        second.translation_handles.is_empty(),
        "the disk entry must satisfy the first query without launching a provider"
    );
    second.flush_history().unwrap();
    assert!(second.finish_history_on_exit());
}

#[test]
fn clearing_translation_cache_deletes_disk_and_blocks_in_flight_refill() {
    config::isolate_data_dir();
    let path = config::translation_cache_path();
    let mut first = offline_app();
    first.settings.history_enabled = true;
    first.settings.disk_cache_enabled = true;
    start_dictionary_cache_query(&mut first, "hello");
    finish_dictionary(&mut first);
    assert!(first.finish_history_on_exit());
    assert!(path.exists());

    let mut second = offline_app();
    second.settings.history_enabled = true;
    second.settings.disk_cache_enabled = true;
    start_dictionary_cache_query(&mut second, "world");
    assert!(second.translation_cache_loaded);
    assert!(
        !second.translation_cache.is_empty(),
        "the first query loads the persisted entries"
    );
    assert!(
        second
            .bubble
            .cards
            .iter()
            .any(|card| card.query.is_some() && card.service == Service::Dictionary),
        "the new query is still in flight"
    );

    second.clear_translation_cache().unwrap();
    assert!(second.translation_cache.is_empty());
    assert!(!path.exists());
    assert!(second.bubble.cards.iter().all(|card| card.query.is_none()));
    assert!(
        second
            .translation_handles
            .contains_key(&Service::Dictionary)
    );

    finish_dictionary(&mut second);
    assert!(
        second.translation_cache.is_empty(),
        "a request started before the clear must not refill the cache"
    );
    assert!(second.finish_history_on_exit());
    assert!(!path.exists(), "exit must not write the cleared cache back");
}

#[test]
fn disabling_disk_cache_removes_saved_cache_and_stops_exit_writes() {
    config::isolate_data_dir();
    let path = config::translation_cache_path();
    let mut first = offline_app();
    first.settings.history_enabled = true;
    first.settings.disk_cache_enabled = true;
    start_dictionary_cache_query(&mut first, "hello");
    finish_dictionary(&mut first);
    assert!(first.finish_history_on_exit());
    assert!(path.exists());

    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.disk_cache_enabled = true;
    app.apply_instant_setting(|settings| settings.disk_cache_enabled = false);
    assert!(!app.settings.disk_cache_enabled);
    assert!(
        !path.exists(),
        "turning disk cache off removes persisted entries"
    );
    assert!(app.translation_cache.is_empty());
    assert!(app.translation_cache_loaded);
    assert!(app.notice.as_ref().is_none_or(|notice| !notice.error));

    start_dictionary_cache_query(&mut app, "hello");
    finish_dictionary(&mut app);
    assert!(
        !app.translation_cache.is_empty(),
        "history still enables the in-memory cache"
    );
    assert!(!path.exists());
    assert!(app.finish_history_on_exit());
    assert!(
        !path.exists(),
        "a disabled disk cache must not save on exit"
    );

    app.apply_instant_setting(|settings| settings.disk_cache_enabled = true);
    assert!(app.settings.disk_cache_enabled);
    assert!(app.translation_cache.is_empty());
    assert!(app.translation_cache_loaded);
    assert!(!path.exists());
    start_dictionary_cache_query(&mut app, "hello");
    assert!(
        app.translation_handles.contains_key(&Service::Dictionary),
        "re-enabling disk cache must not restore entries deleted earlier in the session"
    );
    finish_dictionary(&mut app);
    assert!(app.finish_history_on_exit());
    assert!(
        path.exists(),
        "re-enabled disk cache saves on the next exit"
    );
}

#[test]
fn disabling_history_clears_cache_and_prevents_restoration() {
    config::isolate_data_dir();
    let path = config::translation_cache_path();
    let mut first = offline_app();
    first.settings.history_enabled = true;
    first.settings.disk_cache_enabled = true;
    start_dictionary_cache_query(&mut first, "hello");
    finish_dictionary(&mut first);
    assert!(first.finish_history_on_exit());
    assert!(path.exists());

    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.disk_cache_enabled = true;
    app.apply_instant_setting(|settings| settings.history_enabled = false);
    assert!(!app.settings.history_enabled);
    assert!(!path.exists());
    assert!(app.translation_cache.is_empty());
    assert!(app.translation_cache_loaded);

    start_dictionary_cache_query(&mut app, "hello");
    finish_dictionary(&mut app);
    assert!(app.translation_cache.is_empty());
    assert!(app.finish_history_on_exit());
    assert!(!path.exists());

    app.apply_instant_setting(|settings| settings.history_enabled = true);
    assert!(app.settings.history_enabled);
    assert!(app.translation_cache.is_empty());
    assert!(app.translation_cache_loaded);
    start_dictionary_cache_query(&mut app, "hello");
    assert!(
        app.translation_handles.contains_key(&Service::Dictionary),
        "re-enabling history must not reload old disk entries"
    );
    finish_dictionary(&mut app);
    assert!(!app.translation_cache.is_empty());
}

#[test]
fn exit_cache_save_failure_is_visible_and_does_not_block_exit() {
    config::isolate_data_dir();
    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.disk_cache_enabled = true;
    start_dictionary_cache_query(&mut app, "hello");
    finish_dictionary(&mut app);
    assert!(app.translation_cache.is_dirty());
    let path = config::translation_cache_path();
    assert!(!path.exists());
    std::fs::create_dir_all(&path).unwrap();

    assert!(
        app.finish_history_on_exit(),
        "a failed cache write must not block exit"
    );
    let notice = app.notice.as_ref().expect("cache failure must be visible");
    assert!(notice.error);
    assert!(notice.text.contains("保存翻译缓存失败"), "{}", notice.text);
    assert!(!app.translation_cache.is_dirty());
    assert!(path.is_dir(), "the cache destination was left untouched");
}

fn purge_fixture() -> GlosynApp {
    let mut app = GlosynApp::for_test();
    for (index, word) in ["alpha", "beta", "gamma", "delta", "unique"]
        .into_iter()
        .enumerate()
    {
        Arc::make_mut(&mut app.history).record(HistoryEntry {
            source: word.into(),
            target_lang: "zh-HANS".into(),
            translation: "测试".into(),
            starred: index < 2,
            ..Default::default()
        });
    }
    app.history
        .save_to(&crate::history::history_path())
        .unwrap();
    app.bubble.history_query = "unique".into();
    app.translation_cache.insert(
        test_cache_key("memory-entry", Service::Google, &app.settings),
        &translate::ProviderResult {
            text: "测试译文".into(),
            ..Default::default()
        },
    );
    app.translation_cache
        .save_to(&config::translation_cache_path())
        .unwrap();
    app
}

#[test]
fn cache_cleanup_and_history_draft_keep_history_and_stars() {
    let mut app = purge_fixture();
    let history = crate::history::history_path();
    let before = std::fs::read(&history).unwrap();
    let cache = config::translation_cache_path();
    app.settings.history_enabled = true;
    app.settings.disk_cache_enabled = true;
    app.open_settings();
    app.settings_ui.as_mut().unwrap().draft.history_enabled = false;
    assert!(cache.exists() && !app.translation_cache.is_empty());
    app.close_settings();
    assert!(cache.exists() && app.settings.history_enabled);
    app.clear_translation_cache().unwrap();
    assert_eq!(app.history.starred_count(), 2);
    assert_eq!(std::fs::read(&history).unwrap(), before);
    assert!(!cache.exists() && app.translation_cache.is_empty());

    let mut app = purge_fixture();
    app.settings.history_enabled = true;
    app.settings.disk_cache_enabled = true;
    app.open_settings();
    app.settings_ui.as_mut().unwrap().draft.history_enabled = false;
    app.save_settings();
    assert!(!app.settings.history_enabled);
    assert!(!cache.exists() && app.translation_cache.is_empty());
    assert_eq!(app.history.entries.len(), 5);
    assert_eq!(app.history.starred_count(), 2);
    app.settings_ui.as_mut().unwrap().draft.history_enabled = true;
    app.save_settings();
    assert!(app.settings.history_enabled && app.settings.disk_cache_enabled);
    assert!(!cache.exists() && app.translation_cache.is_empty());
}

#[test]
fn history_delete_undo_restores_the_complete_record_after_copy() {
    let Some(mut clipboard) = selection::isolated_clipboard() else {
        return;
    };
    let mut app = purge_fixture();
    let path = crate::history::history_path();
    let store = Arc::make_mut(&mut app.history);
    let entry = Arc::make_mut(&mut store.entries[3]);
    entry.source_app = "sample.exe".into();
    entry.context_sentence = "A sample sentence.".into();
    entry.review_count = 8;
    entry.stability = 12.5;
    entry.next_review_at = 9999;
    store.save_to(&path).unwrap();
    let before = serde_json::to_value(&store.entries).unwrap();
    let words = [store.entries[0].clone(), store.entries[3].clone()];
    let next = app.next_run_id;
    for word in words {
        app.delete_history_entry(&word);
        assert!(app.pending_history_delete().is_none());
        complete_history_task(&mut app);
        assert_eq!(app.pending_history_delete(), Some(word.source.as_str()));
        assert_eq!(app.history.entries.len(), 4);
        assert!(app.copy_text("another result", Some("history-copy")));
        app.undo_history_delete();
        complete_history_task(&mut app);
        assert!(app.pending_history_delete().is_none());
        let reopened = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(serde_json::to_value(&reopened.entries).unwrap(), before);
        assert_eq!(clipboard.get_text().unwrap(), "another result");
        assert_eq!(app.next_run_id, next);
    }
}

#[test]
fn history_delete_failure_and_undo_never_overwrite_a_new_lookup() {
    use std::os::windows::fs::OpenOptionsExt;
    let mut app = purge_fixture();
    let path = crate::history::history_path();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let entry = app.history.entries[0].clone();
    app.delete_history_entry(&entry);
    complete_history_task(&mut app);
    assert!(app.notice.as_ref().unwrap().error);
    assert!(app.pending_history_delete().is_none());
    assert_eq!(app.history.entries.len(), 5);
    drop(lock);
    app.delete_history_entry(&entry);
    complete_history_task(&mut app);
    let mut newer = entry.as_ref().clone();
    newer.translation = "新的查询".into();
    Arc::make_mut(&mut app.history)
        .edit(&path, |store| store.record(newer))
        .unwrap();
    app.undo_history_delete();
    complete_history_task(&mut app);
    assert!(app.notice.as_ref().unwrap().text.contains("同一词条"));
    assert_eq!(app.history.entries.len(), 5);
    assert_eq!(app.history.entries[0].translation, "新的查询");
    app.deleted_history.as_mut().unwrap().expires = Instant::now();
    app.drain_events();
    assert!(app.pending_history_delete().is_none());
}

#[test]
fn offline_vocabulary_export_has_no_anki_dependency() {
    let mut app = purge_fixture();
    app.settings.anki.enabled = false;
    app.export_vocabulary_anki();
    complete_history_task(&mut app);
    let tsv = std::fs::read_to_string(crate::history::vocabulary_anki_export_path()).unwrap();
    assert!(tsv.contains("alpha") && tsv.contains("beta") && !tsv.contains("gamma"));
    assert!(!app.anki_testing && !app.anki_syncing && app.anki_status.is_none());
    assert!(app.runtime.is_none());
}

#[test]
fn purge_request_uses_all_history_and_cancel_preserves_both_caches() {
    let mut app = purge_fixture();
    assert_eq!(
        app.history
            .search_indices(&app.bubble.history_query, false)
            .len(),
        1
    );
    let history = crate::history::history_path();
    let cache = config::translation_cache_path();
    let before = [
        std::fs::read(&history).unwrap(),
        std::fs::read(&cache).unwrap(),
    ];
    app.bubble.show_history = true;
    let scope = app.history_purge_scope().unwrap();
    assert_eq!(
        scope.confirmation(),
        "清除全部历史中的 3 条未收藏记录，保留 2 条收藏。同时清除内存和磁盘翻译缓存。此操作无法撤销。"
    );
    app.bubble.history_starred_only = true;
    assert_eq!(app.history_purge_scope(), Some(scope));
    app.mode = Mode::Settings;
    assert_eq!(app.history_purge_scope(), Some(scope));
    assert!(!app.history_busy && app.history_purge.is_none());
    assert_eq!(app.history.entries.len(), 5);
    assert!(!app.translation_cache.is_empty());
    assert_eq!(
        before,
        [
            std::fs::read(history).unwrap(),
            std::fs::read(cache).unwrap()
        ]
    );
}

#[test]
fn purge_reports_history_and_disk_cache_failures_independently_after_completion() {
    use std::os::windows::fs::OpenOptionsExt;
    for (history_locked, cache_locked) in
        [(false, true), (true, false), (true, true), (false, false)]
    {
        let mut app = purge_fixture();
        let history = crate::history::history_path();
        let cache = config::translation_cache_path();
        let lock = |path: &std::path::Path| {
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(path)
                .unwrap()
        };
        let history_guard = history_locked.then(|| lock(&history));
        let cache_guard = cache_locked.then(|| lock(&cache));
        let scope = app.history_purge_scope().unwrap();
        app.clear_unstarred_history(scope);
        assert!(app.history_busy && app.notice.is_none());
        assert!(app.history_purge_scope().is_none());
        assert!(matches!(
            app.history_purge,
            Some(HistoryPurge::Running { .. })
        ));
        complete_history_task(&mut app);
        drop((history_guard, cache_guard));
        let Some(HistoryPurge::Finished(notice)) = &app.history_purge else {
            panic!("缺少清理结果");
        };
        assert_eq!(notice.error, history_locked || cache_locked);
        assert!(
            notice.text.contains(if history_locked {
                "历史清除失败"
            } else {
                "已清除 3 条未收藏历史"
            }),
            "{}",
            notice.text
        );
        assert!(
            notice.text.contains(if history_locked {
                "未清除翻译缓存，因为历史清理未完成"
            } else if cache_locked {
                "磁盘翻译缓存清除失败"
            } else {
                "已清除内存和磁盘翻译缓存"
            }),
            "{}",
            notice.text
        );
        assert_eq!(app.translation_cache.is_empty(), !history_locked);
        assert!(app.translation_cache_loaded || history_locked);
        assert_eq!(cache.exists(), history_locked || cache_locked);
        let saved = HistoryStore::try_load_from(&history).unwrap();
        assert_eq!(saved.starred_count(), 2);
        assert_eq!(saved.unstarred_count(), if history_locked { 3 } else { 0 });
        assert_eq!(app.history.entries.len(), saved.entries.len());
        assert_eq!(app.bubble.history_query, "unique");
        if history_locked {
            app.clear_unstarred_history(app.history_purge_scope().unwrap());
            complete_history_task(&mut app);
            assert!(
                matches!(app.history_purge, Some(HistoryPurge::Finished(ref notice)) if !notice.error)
            );
            assert_eq!(app.history.entries.len(), 2);
            assert!(!cache.exists());
        }
    }
}

#[test]
fn purge_rejects_stale_confirmation_and_busy_history_before_touching_cache() {
    let mut app = purge_fixture();
    let scope = app.history_purge_scope().unwrap();
    app.history_busy = true;
    app.clear_unstarred_history(scope);
    assert!(app.history_purge.is_none());
    app.history_busy = false;
    Arc::make_mut(&mut app.history).toggle_star("unique", "zh-HANS", None);
    app.clear_unstarred_history(scope);
    assert!(!app.history_busy && app.history_purge.is_none());
    assert_eq!(app.history.entries.len(), 5);
    assert!(!app.translation_cache.is_empty());
    assert!(config::translation_cache_path().exists());
    assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
}

#[test]
fn purge_flushes_history_queue_before_clearing_cache() {
    let mut app = purge_fixture();
    let history_path = crate::history::history_path();
    let cache_path = config::translation_cache_path();
    let cache_before = std::fs::read(&cache_path).unwrap();
    let (writer, release) = HistoryWriter::hold_after_first_write(
        history_path.clone(),
        app.history.clone(),
        HistoryEntry {
            source: "queued-new-entry".into(),
            target_lang: "zh-HANS".into(),
            translation: "排队中的新记录".into(),
            ..Default::default()
        },
    );
    app.history_writer = Some(writer);

    let confirmed_scope = app.history_purge_scope().unwrap();
    assert_eq!(confirmed_scope.remove, 3);
    assert_eq!(confirmed_scope.keep, 2);
    app.clear_unstarred_history(confirmed_scope);
    release.send(()).unwrap();
    complete_history_task(&mut app);

    assert_eq!(app.history.entries.len(), 6);
    assert_eq!(app.history.starred_count(), 2);
    assert_eq!(app.history.unstarred_count(), 4);
    assert!(!app.translation_cache.is_empty());
    assert_eq!(std::fs::read(&cache_path).unwrap(), cache_before);
    let saved = HistoryStore::try_load_from(&history_path).unwrap();
    assert_eq!(saved.entries.len(), 6);
    assert!(matches!(
        &app.history_purge,
        Some(HistoryPurge::Finished(notice))
            if notice.error && notice.text.contains("数量已变化")
                && notice.text.contains("未清除翻译缓存")
    ));

    let refreshed_scope = app.history_purge_scope().unwrap();
    assert_eq!(refreshed_scope.remove, 4);
    assert_eq!(refreshed_scope.keep, 2);
    app.clear_unstarred_history(refreshed_scope);
    complete_history_task(&mut app);
    assert_eq!(app.history.entries.len(), 2);
    assert_eq!(app.history.starred_count(), 2);
    assert!(app.translation_cache.is_empty());
    assert!(!cache_path.exists());
}

#[test]
fn clearing_history_removes_translation_cache_and_prevents_restore() {
    config::isolate_data_dir();
    let path = config::translation_cache_path();
    let mut first = offline_app();
    first.settings.history_enabled = true;
    first.settings.disk_cache_enabled = true;
    start_dictionary_cache_query(&mut first, "hello");
    finish_dictionary(&mut first);
    assert!(first.finish_history_on_exit());
    assert!(path.exists());

    let mut app = offline_app();
    app.settings.history_enabled = true;
    app.settings.disk_cache_enabled = true;
    app.translation_cache.insert(
        test_cache_key("memory-entry", Service::Google, &app.settings),
        &translate::ProviderResult {
            text: "内存译文".into(),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut app.history).record(HistoryEntry {
        source: "hello".into(),
        translation: "你好".into(),
        ..Default::default()
    });
    app.clear_unstarred_history(app.history_purge_scope().unwrap());
    let event = app.event_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(
        &event,
        AppEvent::HistoryFinished {
            result: Ok(HistoryTaskOutcome::Edited),
            ..
        }
    ));
    app.handle_app_event(event);
    assert!(!path.exists());
    assert!(app.translation_cache.is_empty());
    assert!(app.translation_cache_loaded);

    start_dictionary_cache_query(&mut app, "hello");
    assert!(
        app.translation_handles.contains_key(&Service::Dictionary),
        "clearing history must prevent the old disk cache from being restored"
    );
    finish_dictionary(&mut app);
    assert!(app.finish_history_on_exit());
}

#[test]
fn cache_clear_removes_previous_directory_file_and_surfaces_disk_errors() {
    config::isolate_data_dir();
    let mut app = offline_app();
    app.settings.history_enabled = true;
    let current = config::translation_cache_path();
    let old_dir = tempfile::tempdir().unwrap();
    let old_path = old_dir.path().join(config::TRANSLATION_CACHE_FILE);
    app.translation_cache.insert(
        test_cache_key("secret-entry", Service::Google, &app.settings),
        &translate::ProviderResult {
            text: "秘密译文".into(),
            ..Default::default()
        },
    );
    app.translation_cache.save_to(&current).unwrap();
    app.translation_cache.save_to(&old_path).unwrap();

    app.clear_translation_cache_files(std::slice::from_ref(&old_path))
        .unwrap();
    assert!(!current.exists());
    assert!(!old_path.exists());
    assert!(app.translation_cache.is_empty());
    assert!(app.translation_cache_loaded);

    app.translation_cache.insert(
        test_cache_key("second-entry", Service::Google, &app.settings),
        &translate::ProviderResult {
            text: "另一条".into(),
            ..Default::default()
        },
    );
    app.translation_cache.save_to(&current).unwrap();
    let blocked = tempfile::tempdir().unwrap();
    let blocked_dir = blocked.path().join("cache-dir");
    std::fs::create_dir_all(&blocked_dir).unwrap();
    app.reset_translation_cache(std::slice::from_ref(&blocked_dir));
    assert!(!current.exists());
    assert!(app.translation_cache.is_empty());
    assert!(blocked_dir.is_dir());
    let notice = app.notice.as_ref().expect("disk errors must be visible");
    assert!(notice.error);
    assert!(notice.text.contains("清空翻译缓存失败"), "{}", notice.text);
}

#[test]
fn credential_changes_are_detected_for_cache_invalidation() {
    let empty = Credentials::default();
    let edits = HashMap::from([(crate::keys::DEEPL_KEY.to_owned(), "one".to_owned())]);
    let one = empty.with_edits(&edits, &HashSet::new());
    assert!(!credentials_changed(&empty, &empty));
    assert!(credentials_changed(&empty, &one));
    assert!(!credentials_changed(&one, &one.clone()));

    let changed = HashMap::from([(crate::keys::DEEPL_KEY.to_owned(), "two".to_owned())]);
    let two = empty.with_edits(&changed, &HashSet::new());
    assert!(credentials_changed(&one, &two));
    let cleared = HashSet::from([crate::keys::DEEPL_KEY.to_owned()]);
    let removed = one.with_edits(&HashMap::new(), &cleared);
    assert!(credentials_changed(&one, &removed));
    assert!(!credentials_changed(&removed, &empty));
}

#[test]
fn disabling_minimal_hedge_keeps_normal_fallback_and_minimal_transitions() {
    let mut app = minimal_hedge_app(
        &[Service::Google, Service::DeepL, Service::IndexTranslate],
        false,
    );
    app.settings.hedged_minimal_enabled = false;
    app.start_translation("hello".into(), "auto".into(), String::new());

    let run = app.active_run.as_ref().unwrap();
    assert!(run.hedge.is_none());
    assert_eq!(
        run.deferred_services,
        vec![Service::DeepL, Service::IndexTranslate]
    );
    assert!(app.translation_handles.contains_key(&Service::Google));
    assert!(!app.translation_handles.contains_key(&Service::DeepL));
    assert_eq!(app.mode, Mode::Minimal);

    let run_id = minimal_hedge_run_id(&app, Service::Google);
    app.handle_run_event(RunEvent::Failed {
        run_id,
        service: Service::Google,
        message: "offline".into(),
        partial: String::new(),
    });
    assert!(app.translation_handles.contains_key(&Service::DeepL));
    assert!(
        !app.translation_handles
            .contains_key(&Service::IndexTranslate)
    );
    assert_eq!(
        app.active_run.as_ref().unwrap().deferred_services,
        vec![Service::IndexTranslate]
    );
    assert!(app.minimal.loading);

    app.expand_minimal_to_bubble();
    assert_eq!(app.mode, Mode::Bubble);
    assert!(
        app.translation_handles
            .contains_key(&Service::IndexTranslate)
    );
    assert!(
        app.active_run
            .as_ref()
            .unwrap()
            .deferred_services
            .is_empty()
    );
    app.collapse_bubble_to_minimal();
    assert_eq!(app.mode, Mode::Minimal);
}

#[test]
fn thinking_is_shown_but_isolated_from_translation_copy_history_and_cache() {
    let mut app = GlosynApp::for_test();
    app.settings.history_enabled = true;
    app.bubble.source = "hello".into();
    app.bubble.source_lang = "en".into();
    app.bubble.target_lang = "zh-HANS".into();
    app.bubble.dirty = true;
    let service = Service::OpenAI;
    let run = TranslationRun::fixture(1, "hello", "en", "zh-HANS");
    let key = QueryKey::new(&run.request, service, &run.settings);
    app.active_run = Some(run);
    let mut card = CardState::new(service);
    card.run_id = 1;
    card.query = Some(key);
    card.streaming = true;
    app.bubble.cards.push(card);

    app.handle_run_event(RunEvent::Done {
        run_id: 1,
        service,
        result: Box::new(translate::ProviderResult {
            text: "你好".into(),
            detected_lang: "en".into(),
            dictionary: None,
            thinking: Some("先确认语气，再翻译。".into()),
        }),
    });
    let card = app
        .bubble
        .cards
        .iter()
        .find(|card| card.service == service)
        .unwrap();
    assert_eq!(card.text, "你好");
    assert_eq!(card.thinking.as_deref(), Some("先确认语气，再翻译。"));
    assert_eq!(card.thinking_expanded, None);
    assert_eq!(app.primary_text(), Some("你好"));
    assert_eq!(app.minimal_text(), "你好");
    let entry = app.current_entry("hello", "en", "zh-HANS").unwrap();
    assert_eq!(entry.translation, "你好");
    assert!(!entry.translation.contains("语气"));
    let cached = app.translation_cache.get(key).unwrap();
    assert_eq!(cached.text, "你好");
    assert!(cached.thinking.is_none());

    app.settings.collapse_llm_thinking = true;
    app.toggle_thinking(service);
    assert_eq!(app.bubble.cards[0].thinking_expanded, Some(true));
    app.toggle_thinking(service);
    assert_eq!(app.bubble.cards[0].thinking_expanded, Some(false));
    app.bubble.cards[0].thinking_expanded = None;
    app.settings.collapse_llm_thinking = false;
    app.toggle_thinking(service);
    assert_eq!(app.bubble.cards[0].thinking_expanded, Some(false));
    app.toggle_thinking(service);
    assert_eq!(app.bubble.cards[0].thinking_expanded, Some(true));

    app.toggle_thinking(Service::Google);
    assert!(app.bubble.cards[0].thinking_expanded.is_some());
}

#[test]
fn failed_retry_and_switch_do_not_reuse_previous_thinking() {
    let mut app = offline_app();
    let mut failed = CardState::new(Service::Google);
    failed.run_id = 1;
    failed.streaming = true;
    failed.thinking = Some("上一轮思考".into());
    failed.thinking_expanded = Some(true);
    app.active_run = Some(TranslationRun::fixture(1, "hello", "en", "zh-HANS"));
    app.bubble.cards.push(failed);
    app.handle_run_event(RunEvent::Failed {
        run_id: 1,
        service: Service::Google,
        message: "失败".into(),
        partial: "半句".into(),
    });
    let failed = app
        .bubble
        .cards
        .iter()
        .find(|card| card.service == Service::Google)
        .unwrap();
    assert_eq!(failed.text, "半句");
    assert!(failed.thinking.is_none());
    assert!(failed.thinking_expanded.is_none());

    let mut retry = offline_app();
    start_dictionary_cache_query(&mut retry, "hello");
    finish_dictionary(&mut retry);
    let old = retry
        .bubble
        .cards
        .iter_mut()
        .find(|card| card.service == Service::Dictionary)
        .unwrap();
    old.thinking = Some("旧词典思考".into());
    old.thinking_expanded = Some(true);
    retry.retry_card(Service::Dictionary);
    let reset = retry
        .bubble
        .cards
        .iter()
        .find(|card| card.service == Service::Dictionary)
        .unwrap();
    assert!(reset.thinking.is_none());
    assert!(reset.thinking_expanded.is_none());
    finish_dictionary(&mut retry);
    let finished = retry
        .bubble
        .cards
        .iter()
        .find(|card| card.service == Service::Dictionary)
        .unwrap();
    assert!(finished.thinking.is_none());

    let mut switched = offline_app();
    let mut openai = CardState::new(Service::OpenAI);
    openai.text = "模型译文".into();
    openai.finished = true;
    openai.thinking = Some("模型思考".into());
    openai.thinking_expanded = Some(true);
    let mut google = CardState::new(Service::Google);
    google.text = "谷歌译文".into();
    google.finished = true;
    switched.bubble.cards = vec![openai, google];
    switched.minimal.service = Some(Service::OpenAI);
    switched.choose_primary(Service::Google);
    let selected = switched.primary_card().unwrap();
    assert_eq!(selected.service, Service::Google);
    assert!(selected.thinking.is_none());
    assert_eq!(switched.primary_text(), Some("谷歌译文"));
    assert_eq!(switched.minimal_text(), "谷歌译文");
    switched.choose_primary(Service::OpenAI);
    let selected = switched.primary_card().unwrap();
    assert_eq!(selected.service, Service::OpenAI);
    assert_eq!(selected.thinking.as_deref(), Some("模型思考"));
    assert_eq!(switched.primary_text(), Some("模型译文"));
}

#[test]
fn refinement_thinking_is_isolated_from_cache_and_resets_expansion() {
    let mut app = offline_app();
    app.settings.history_enabled = true;
    let service = Service::OpenAI;
    let mut card = CardState::new(service);
    card.run_id = 7;
    card.streaming = true;
    card.thinking = Some("旧思考".into());
    card.thinking_expanded = Some(true);
    card.refinement = Some(translate::RefineRequest {
        source: "hello".into(),
        current_translation: "旧译文".into(),
        source_lang: "en".into(),
        target_lang: "zh-HANS".into(),
        instruction: "更自然".into(),
    });
    app.bubble.cards.push(card);
    let handle = app.runtime.as_ref().unwrap().spawn(async {});
    app.translation_handles.insert(service, handle);
    app.handle_run_event(RunEvent::Done {
        run_id: 7,
        service,
        result: Box::new(translate::ProviderResult {
            text: "新译文".into(),
            thinking: Some("新思考".into()),
            ..Default::default()
        }),
    });
    let card = app
        .bubble
        .cards
        .iter()
        .find(|card| card.service == service)
        .unwrap();
    assert_eq!(card.text, "新译文");
    assert_eq!(card.thinking.as_deref(), Some("新思考"));
    assert_eq!(card.thinking_expanded, None);
    assert!(app.translation_cache.is_empty());
}

#[test]
fn retry_query_loads_disk_cache_before_invalidating_its_key() {
    config::isolate_data_dir();
    let path = config::translation_cache_path();
    let mut first = offline_app();
    first.settings.history_enabled = true;
    first.settings.disk_cache_enabled = true;
    start_dictionary_cache_query(&mut first, "hello");
    finish_dictionary(&mut first);
    let expected = first.primary_text().unwrap().to_owned();
    assert!(first.finish_history_on_exit());
    assert!(path.exists());

    let mut second = offline_app();
    second.settings.history_enabled = true;
    second.settings.disk_cache_enabled = true;
    assert!(!second.translation_cache_loaded);
    second.load_history_entry(HistoryEntry {
        source: "hello".into(),
        translation: "旧结果".into(),
        source_lang: "auto".into(),
        target_lang: "zh-HANS".into(),
        service: "dictionary".into(),
        ..Default::default()
    });
    second.retry_card(Service::Dictionary);
    assert!(second.translation_cache_loaded);
    second.bubble.dirty = true;
    finish_dictionary(&mut second);
    assert_eq!(second.bubble.cards[0].text, expected);
}

#[test]
fn bilingual_segment_operations_send_only_the_target_segment_to_the_selected_provider() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let mut settings = Settings::default();
    settings.identifier.strip_markdown = true;
    settings.services.enabled.clear();
    settings.services.add_custom();
    let custom = settings.services.custom.last_mut().unwrap();
    custom.api.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    custom.api.model = "local".into();
    let service = Service::Custom(custom.id);
    let credentials = Credentials::default();
    let server = runtime.spawn(async move {
        let (mut socket, _, body) = receive_request(&listener).await;
        let messages = body["messages"].to_string();
        assert!(messages.contains("First paragraph."), "{messages}");
        assert!(!messages.contains("Second paragraph."), "{messages}");
        assert!(!messages.contains("private.invalid"), "{messages}");
        let content = serde_json::json!({"choices":[{"delta":{"content":"重译后的第一段。"}}]});
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {content}\n\ndata: [DONE]\n\n"
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();

        let (mut socket, _, body) = receive_request(&listener).await;
        let messages = body["messages"].to_string();
        assert!(messages.contains("Second paragraph."), "{messages}");
        assert!(messages.contains("第二段。"), "{messages}");
        assert!(messages.contains("更简洁"), "{messages}");
        assert!(!messages.contains("First paragraph."), "{messages}");
        assert!(!messages.contains("private.invalid"), "{messages}");
        let content = serde_json::json!({"choices":[{"delta":{"content":"更简洁的第二段。"}}]});
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {content}\n\ndata: [DONE]\n\n"
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
    });
    runtime.block_on(async {
        let key = translate::bilingual::DocKey {
            run_id: 7,
            service,
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
            source: "[First paragraph.](https://private.invalid/one)\n\n[Second paragraph.](https://private.invalid/two)".into(),
            base_translation: "第一段。\n\n第二段。".into(),
        };
        let retranslated = translate::bilingual::run_segment_operation(
            &settings,
            &credentials,
            &key,
            &translate::bilingual::BilingualSegment {
                id: 0,
                source: "[First paragraph.](https://private.invalid/one)".into(),
                translation: "第一段。".into(),
            },
            translate::bilingual::SegmentOperation::Retranslate,
        )
        .await
        .unwrap();
        assert_eq!(retranslated, "重译后的第一段。");
        let refined = translate::bilingual::run_segment_operation(
            &settings,
            &credentials,
            &key,
            &translate::bilingual::BilingualSegment {
                id: 1,
                source: "[Second paragraph.](https://private.invalid/two)".into(),
                translation: "第二段。".into(),
            },
            translate::bilingual::SegmentOperation::Refine {
                instruction: "更简洁".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(refined, "更简洁的第二段。");
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        settings.services.enabled.clear();
        let segment = translate::bilingual::align_segments(&key.source, &key.base_translation);
        let error = translate::bilingual::run_segment_operation(
            &settings,
            &credentials,
            &key,
            &segment[0],
            translate::bilingual::SegmentOperation::Retranslate,
        )
        .await
        .unwrap_err();
        assert!(error.contains("已停用"), "{error}");
    });
}

#[test]
fn anki_disabled_starts_no_requests_and_unconfirmed_writes_are_not_successes() {
    let mut app = GlosynApp::for_test();
    assert!(!app.settings.anki.enabled);
    let entry = HistoryEntry {
        source: "alpha".into(),
        translation: "阿尔法".into(),
        starred: true,
        ..Default::default()
    };
    app.settings.anki.endpoint = "http://127.0.0.1:0".into();
    app.send_entry_to_anki(entry.clone());
    app.update_entry_in_anki(entry);
    app.sync_vocabulary_anki();
    app.test_anki_connection();
    assert!(!app.anki_syncing && !app.anki_testing);
    app.handle_app_event(AppEvent::AnkiSynced {
        generation: app.anki_generation,
        result: Ok(crate::anki::AnkiSyncSummary {
            total: 2,
            added: 1,
            skipped: 0,
            updated: 0,
            unconfirmed: 1,
        }),
    });
    let (success, message) = app.anki_status.as_ref().unwrap();
    assert!(!success && app.notice.as_ref().unwrap().error);
    assert!(message.contains("未确认 1 张") && !message.contains("已同步"));
    assert!(message.contains("先在 Anki 核对"));
}

#[test]
fn anki_explicit_entry_update_reaches_confirmed_status_without_touching_other_cards() {
    let mut app = offline_app();
    let listener = app
        .runtime
        .as_ref()
        .unwrap()
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    app.settings.anki.enabled = true;
    app.settings.anki.endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = app.runtime.as_ref().unwrap().spawn(async move {
        let mut fields = serde_json::json!({
            "Front": {"value": "alpha", "order": 0},
            "Back": {"value": "旧释义", "order": 1},
            "Example": {"value": "保留已有例句", "order": 2},
            "Personal": {"value": "保留我的笔记", "order": 3},
            "IPA": {"value": "保留音标", "order": 4}
        });
        for _ in 0..5 {
            let (mut socket, _, request) = receive_request(&listener).await;
            let result = match request["action"].as_str().unwrap() {
                "findNotes" => serde_json::json!([42]),
                "notesInfo" => serde_json::json!([{
                    "noteId": 42,
                    "modelName": "Basic",
                    "fields": fields,
                    "cards": [7],
                    "tags": ["glosyn", crate::anki::note_binding(&HistoryEntry { source: "alpha".into(), ..Default::default() },
                        &["Front".into(), "Back".into(), "Example".into(), "Personal".into(), "IPA".into()])]
                }]),
                "cardsInfo" => serde_json::json!([{"cardId": 7, "note": 42, "deckName": "Glosyn"}]),
                "updateNoteFields" => {
                    let planned = request.pointer("/params/note/fields").unwrap();
                    assert_eq!(planned, &serde_json::json!({"Back": "阿尔法"}));
                    fields["Back"]["value"] = planned["Back"].clone();
                    serde_json::Value::Null
                }
                other => panic!("unexpected Anki action {other}"),
            };
            write_json_response(&mut socket, result).await;
        }
    });
    let entry = HistoryEntry {
        source: "alpha".into(),
        translation: "阿尔法".into(),
        context_sentence: "不要同步此句".into(),
        starred: true,
        ..Default::default()
    };
    app.update_entry_in_anki(entry);
    assert!(app.anki_syncing);
    let event = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    app.handle_app_event(event);
    assert!(!app.anki_syncing);
    let (ok, message) = app.anki_status.as_ref().unwrap();
    assert!(*ok, "unexpected error: {message}");
    assert!(message.contains("更新 1 张"), "{message}");
    assert!(message.contains("未确认 0 张"), "{message}");
    assert_eq!(app.notice.as_ref().unwrap().text, *message);
    app.runtime.as_ref().unwrap().block_on(server).unwrap();
}
