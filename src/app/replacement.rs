use super::*;
use selection::replacement::{Captured, Target};

pub(super) struct Replacement {
    run_id: u64,
    target: Option<Target>,
    suggested_pair: Option<languages::LanguagePair>,
    source_expanded: bool,
    // An identical in-flight query can be reused across runs. A per-service retry
    // gets a new event id even if the enclosing translation run stays the same.
    texts: HashMap<Service, (u64, String)>,
    direct: bool,
    writing: bool,
    issue: Option<&'static str>,
    polish: bool,
}

impl GlosynApp {
    pub(super) fn capture_replacement(&mut self) {
        let root = platform::foreground_window();
        if self.replacement_writing()
            || !trigger::window_allowed(&build_trigger_config(&self.settings), root)
        {
            return;
        }
        self.suspend_settings();
        self.previous_foreground = root;
        self.restore_focus = false;
        if self.mode != Mode::Hidden {
            self.set_mode(Mode::Hidden);
        }
        let seq = self.next_capture_seq();
        let cancelled = selection::CaptureCancellation::default();
        self.selection_cancel = Some(cancelled.clone());
        let owner = self.tray_popup_hwnd;
        let epoch = trigger::foreground_epoch();
        let tx = self.event_sender();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let result = selection::replacement::capture(root, owner, epoch, &cancelled);
            let _ = tx.send(AppEvent::ReplacementCaptured { seq, result });
            wake.send();
        });
    }

    pub(super) fn preview_replacement(&mut self, captured: Captured) {
        if captured.text.trim().is_empty() {
            return;
        }
        let suggested_pair = (self.settings.language_pair.is_none() && self.settings_ui.is_none())
            .then(|| languages::LanguagePair::suggested(&self.settings.target_language));
        let first_run = self.next_run_id;
        let warning = captured.warning;
        let default_issue = (captured.target.is_none() && warning.is_none())
            .then_some("选区只读或无法验证，请复制译文。");
        // Replacement previews require translation-only queries; keep the marker
        // in place so the initial query and any cached reroute see it.
        let previous = self.replacement.replace(Replacement {
            run_id: first_run,
            target: captured.target,
            suggested_pair,
            source_expanded: false,
            texts: HashMap::new(),
            direct: false,
            writing: false,
            issue: default_issue,
            polish: false,
        });
        self.open_with_text(captured.text, true);
        let policy = self
            .settings
            .app_scene_presets
            .then_some(self.bubble.active_scene.as_ref())
            .flatten()
            .map_or(config::ReplacementPolicy::Auto, |scene| {
                scene.replacement_policy
            });
        let copy_only = policy == config::ReplacementPolicy::CopyOnly;
        // Cache hits can finish and start another run before open_with_text returns.
        let Some(run_id) = self
            .active_run
            .as_ref()
            .filter(|run| run.id >= first_run)
            .map(|run| run.id)
        else {
            self.replacement = previous;
            return;
        };
        if let Some(replacement) = &mut self.replacement {
            replacement.run_id = run_id;
            if copy_only {
                replacement.target = None;
                replacement.issue = Some("已按当前应用规则设为仅复制，请复制译文。");
            }
        }
        // A provider may normalize the source even when it detects the same language.
        if !self.maybe_reroute_same_language() {
            self.sync_replacement_texts();
        }
        let direct = self.settings.direct_replacement
            && !self.bubble.auto_rerouted
            && !self.replacement_polishing()
            && self.settings.language_pair.is_some()
            && self
                .replacement
                .as_ref()
                .and_then(|replacement| replacement.target.as_ref())
                .is_some_and(Target::supports_direct)
            && policy != config::ReplacementPolicy::AlwaysPreview
            && langdetect::clear_direction(&self.bubble.source, &self.bubble.detected);
        if let Some(replacement) = &mut self.replacement {
            replacement.direct = direct;
        }
        diagnostics::info(
            diagnostics::Category::Replacement,
            "preview_started",
            serde_json::json!({
                "source": diagnostics::text_summary(&self.bubble.source),
                "source_mixed": self.bubble.source_mixed,
                "detected": self.bubble.detected,
                "target_lang": self.bubble.target_lang,
                "has_target": self.replacement.as_ref().is_some_and(|r| r.target.is_some()),
                "direct": direct,
            }),
        );
        // open_with_text has prepared a translation-only query. Keep the original
        // editor in front until either writing or falling back to a preview.
        if direct {
            self.set_mode(Mode::Hidden);
        }
        if let Some(warning) = warning {
            self.notify(warning, true);
            if selection::has_backup() {
                self.show_bubble(None);
            }
        }
    }

    pub(super) fn resume_preview(&mut self, mut preview: Replacement) {
        if self.mode == Mode::Minimal
            && let Some(run) = &self.active_run
        {
            if preview.run_id != run.id {
                preview.texts.clear();
                preview.run_id = run.id;
            }
            preview.direct = false;
            self.replacement = Some(preview);
            self.sync_replacement_texts();
        }
    }

    pub fn replacing(&self) -> bool {
        self.replacement.is_some()
    }

    pub fn replacement_source_expanded(&self) -> bool {
        self.replacement.as_ref().is_some_and(|r| r.source_expanded)
    }

    pub fn toggle_replacement_source(&mut self) {
        if let Some(r) = &mut self.replacement {
            r.source_expanded = !r.source_expanded;
        }
    }

    fn current_replacement(&self) -> Option<&Replacement> {
        let preview = self.replacement.as_ref()?;
        let run = self.active_run.as_ref()?;
        (preview.run_id == run.id
            && run.source == self.bubble.source
            && run.target_lang == self.bubble.target_lang)
            .then_some(preview)
    }

    pub(super) fn sync_replacement_texts(&mut self) {
        let Some(preview) = &mut self.replacement else {
            return;
        };
        // Completed cards are immutable. Preserve user edits when another provider
        // finishes, without changing the provider result stored in history or cache.
        for card in self.bubble.cards.iter().filter(|c| c.complete()) {
            if preview
                .texts
                .get(&card.service)
                .is_some_and(|(id, _)| *id == card.run_id)
            {
                continue;
            }
            preview.texts.insert(
                card.service,
                (card.run_id, crate::ui::plain_text(&card.text)),
            );
        }
    }

    pub fn replacement_candidates(&self) -> impl Iterator<Item = Service> + '_ {
        let current = self.current_replacement().is_some();
        self.bubble
            .cards
            .iter()
            .filter(move |card| {
                current
                    && card.complete()
                    && !matches!(card.service, Service::Dictionary | Service::SavedResult)
            })
            .map(|card| card.service)
    }

    pub fn replacement_candidate_text(&self, service: Service) -> Option<&str> {
        let preview = self.current_replacement()?;
        let card = self
            .bubble
            .cards
            .iter()
            .find(|c| c.service == service && c.complete())?;
        let (task, text) = preview.texts.get(&service)?;
        (*task == card.run_id).then_some(text.as_str())
    }

    pub fn replacement_text(&self) -> Option<&str> {
        self.replacement_candidate_text(self.primary_card()?.service)
    }

    pub fn replacement_key(&self) -> Option<(u64, Service)> {
        let preview = self.current_replacement()?;
        let card = self.primary_card()?;
        if preview.writing
            || preview.direct
            || matches!(card.service, Service::Dictionary | Service::SavedResult)
        {
            return None;
        }
        Some((card.run_id, card.service))
    }

    pub fn edit_replacement(&mut self, key: (u64, Service), text: String) {
        if self.replacement_key() == Some(key)
            && let Some(r) = &mut self.replacement
        {
            let (task, service) = key;
            r.texts.insert(service, (task, text));
        }
    }

    pub fn suggested_pair(&self) -> Option<&languages::LanguagePair> {
        self.replacement.as_ref()?.suggested_pair.as_ref()
    }

    pub fn accept_suggested_pair(&mut self) {
        if self.replacement_writing() || self.settings_ui.is_some() {
            return;
        }
        let Some(pair) = self.suggested_pair().cloned() else {
            return;
        };
        if !self.save_quick_setting(|s| s.language_pair = Some(pair.clone())) {
            return;
        }
        self.replacement.as_mut().unwrap().suggested_pair = None;
        if !self.bubble.target_lang_manual
            && !languages::same_language(
                pair.target(&self.bubble.detected),
                &self.bubble.target_lang,
            )
        {
            self.submit();
        }
    }

    pub fn replacement_writing(&self) -> bool {
        self.replacement.as_ref().is_some_and(|r| r.writing)
    }

    pub fn replacement_polishing(&self) -> bool {
        self.replacement.as_ref().is_some_and(|r| r.polish)
    }

    pub fn can_polish_replacement(&self) -> bool {
        self.replacement.is_some()
            && self
                .settings
                .services
                .active()
                .any(|service| service.supports_polish())
    }

    pub fn replacement_uses_paste_fallback(&self) -> bool {
        self.current_replacement()
            .and_then(|replacement| replacement.target.as_ref())
            .is_some_and(Target::is_paste_fallback)
    }

    pub(super) fn sync_replacement_polish_with_target(&mut self) {
        if self.replacement.is_none() {
            return;
        }
        let polish_language = self.polish_language();
        let same = languages::same_language(&polish_language, &self.bubble.target_lang);
        let can_polish = self.can_polish_replacement();
        let Some(replacement) = &mut self.replacement else {
            return;
        };
        if replacement.polish && !same {
            replacement.polish = false;
        } else if same && can_polish {
            replacement.polish = true;
            replacement.direct = false;
        } else if !same {
            replacement.polish = false;
        }
    }

    fn polish_language(&self) -> String {
        if !self.bubble.detected.is_empty() {
            languages::canonical(&self.bubble.detected).to_owned()
        } else if !self.bubble.source_lang.is_empty() && self.bubble.source_lang != "auto" {
            languages::canonical(&self.bubble.source_lang).to_owned()
        } else {
            let mut has_han = false;
            let mut has_kana = false;
            let mut has_hangul = false;
            let mut has_cyrillic = false;
            let mut has_latin = false;
            for ch in self.bubble.source.chars() {
                let code = ch as u32;
                if matches!(code, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D) {
                    has_kana = true;
                } else if matches!(
                    code,
                    0x3400..=0x4DBF
                        | 0x4E00..=0x9FFF
                        | 0xF900..=0xFAFF
                        | 0x20000..=0x323AF
                ) {
                    has_han = true;
                } else if matches!(code, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF) {
                    has_hangul = true;
                } else if matches!(code, 0x0400..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F) {
                    has_cyrillic = true;
                } else if ch.is_ascii_alphabetic()
                    || matches!(
                        code,
                        0x00C0..=0x024F
                            | 0x1E00..=0x1EFF
                            | 0x2C60..=0x2C7F
                            | 0xA720..=0xA7FF
                    )
                {
                    has_latin = true;
                }
            }
            if has_kana {
                "ja".into()
            } else if has_hangul {
                "ko".into()
            } else if has_cyrillic {
                "ru".into()
            } else if has_han {
                languages::ZH_HANS.into()
            } else if has_latin {
                let detected = langdetect::detect(&self.bubble.source);
                self.settings
                    .language_pair
                    .as_ref()
                    .and_then(|pair| {
                        [pair.native.as_str(), pair.foreign.as_str()]
                            .into_iter()
                            .find(|language| {
                                languages::same_language(language, &detected)
                                    && matches!(
                                        languages::canonical(language),
                                        "en" | "fr" | "de" | "es" | "pt" | "it"
                                    )
                            })
                            .or_else(|| {
                                [pair.foreign.as_str(), pair.native.as_str()]
                                    .into_iter()
                                    .find(|language| {
                                        matches!(
                                            languages::canonical(language),
                                            "en" | "fr" | "de" | "es" | "pt" | "it"
                                        )
                                    })
                            })
                    })
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| "en".into())
            } else {
                self.settings.reading_language().to_owned()
            }
        }
    }

    pub fn toggle_replacement_polish(&mut self) {
        if self.replacement_writing() || self.replacement.is_none() {
            return;
        }
        if self.replacement_polishing() {
            let direction = self.polish_language();
            self.replacement.as_mut().unwrap().polish = false;
            self.bubble.target_lang_manual = false;
            self.bubble.target_lang = self.settings.translation_target(&direction, "");
            self.submit();
            return;
        }
        if !self.can_polish_replacement() {
            return;
        }
        let target = self.polish_language();
        if let Some(replacement) = &mut self.replacement {
            replacement.polish = true;
            replacement.direct = false;
        }
        self.bubble.target_lang = target;
        self.bubble.target_lang_manual = true;
        self.submit();
    }

    pub fn alternate_replacement_target(&self) -> Option<String> {
        let alt = if let Some(pair) = &self.settings.language_pair {
            if languages::same_language(&self.bubble.target_lang, &pair.native) {
                pair.foreign.clone()
            } else {
                pair.native.clone()
            }
        } else {
            languages::default_target(&self.bubble.target_lang).to_owned()
        };
        (!alt.is_empty() && !languages::same_language(&alt, &self.bubble.target_lang))
            .then_some(alt)
    }

    pub fn toggle_replacement_target(&mut self) {
        if self.replacement_writing() {
            return;
        }
        if let Some(target) = self.alternate_replacement_target() {
            self.set_target_language(&target);
        }
    }

    pub fn replacement_issue(&self) -> Option<&'static str> {
        let r = self.replacement.as_ref()?;
        if r.writing {
            return Some("正在核对原选区…");
        }
        let card = self.primary_card()?;
        if !self.bubble.source_mixed
            && languages::same_language(&self.bubble.detected, &self.bubble.target_lang)
            && !self.replacement_polishing()
        {
            return Some(if self.can_polish_replacement() {
                "原文已是目标语言，请切换目标语言。"
            } else {
                "同语种润色需启用 Bilibili 或大模型服务。"
            });
        }
        if matches!(card.service, Service::Dictionary | Service::SavedResult) {
            return Some("仅有释义，请复制或启用翻译服务。");
        }
        let text = self.replacement_text()?;
        if text.trim().is_empty() || text.contains('\0') {
            return Some("请输入有效译文。");
        }
        if text.trim() == self.bubble.source.trim() {
            return Some(if self.replacement_polishing() {
                "原文表达已较自然，无需替换。"
            } else {
                "译文与原文相同，请核对翻译方向。"
            });
        }
        r.issue
    }

    pub fn can_replace(&self) -> bool {
        self.current_replacement()
            .is_some_and(|r| r.target.is_some())
            && self.replacement_text().is_some()
            && self.replacement_issue().is_none()
    }

    pub fn replacement_copy_only(&self) -> bool {
        self.current_replacement()
            .is_some_and(|r| r.target.is_none() && !r.writing)
            && self
                .replacement_text()
                .is_some_and(|text| !text.trim().is_empty() && !text.contains('\0'))
    }

    pub fn accept_replacement(&mut self) {
        if self.replacement_copy_only() {
            let text = self.replacement_text().unwrap().to_owned();
            self.copy_text(&text, "译文已复制");
        } else {
            self.confirm_replacement();
        }
    }

    pub(super) fn poll_replacement(&mut self) {
        if !self
            .replacement
            .as_ref()
            .is_some_and(|r| r.direct && !r.writing)
        {
            return;
        }
        if self.can_replace() {
            self.confirm_replacement();
        } else if (self.bubble.cards.iter().all(CardState::is_terminal)
            && !self.has_deferred_services())
            || self.replacement_issue().is_some()
        {
            self.replacement.as_mut().unwrap().direct = false;
            self.set_mode(Mode::Minimal);
        }
    }

    fn take_replacement_write(&mut self) -> Option<(Target, String, bool)> {
        if self.quitting || !self.can_replace() {
            return None;
        }
        let translation = self.replacement_text()?.to_owned();
        let r = self.replacement.as_mut()?;
        // Consume the target before dispatch. A double click, retry or late
        // translation can never issue a second write against this snapshot.
        let target = r.target.take()?;
        r.writing = true;
        Some((target, translation, r.direct))
    }

    pub fn confirm_replacement(&mut self) {
        let Some((target, translation, direct)) = self.take_replacement_write() else {
            return;
        };
        let preview = if direct { 0 } else { platform::main_window() };
        if !direct && preview == 0 {
            self.finish_replacement(Err("无法确认预览窗口，请复制译文。"));
            return;
        }
        let cancelled = selection::CaptureCancellation::default();
        self.selection_cancel = Some(cancelled.clone());
        let seq = self.capture_seq;
        let tx = self.event_sender();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let result = target.write(&translation, preview, &cancelled);
            let _ = tx.send(AppEvent::ReplacementFinished { seq, result });
            wake.send();
        });
    }

    pub(super) fn blur_replacement(&mut self) {
        if let Some(r) = &mut self.replacement
            && !r.writing
            && r.target.take().is_some()
        {
            r.issue = Some("焦点已变化，请复制译文或重新选中原文。");
            self.wake.send();
        }
    }

    pub(super) fn finish_replacement(
        &mut self,
        result: Result<selection::replacement::WriteResult, &'static str>,
    ) {
        let Some(r) = &mut self.replacement else {
            return;
        };
        if !r.writing {
            return;
        }
        match result {
            Err(error) => {
                diagnostics::warn(
                    diagnostics::Category::Replacement,
                    "write_failed",
                    serde_json::json!({ "reason": error }),
                );
                r.issue = Some(error);
                r.direct = false;
                r.writing = false;
                if self.mode == Mode::Hidden {
                    self.set_mode(Mode::Minimal);
                }
            }
            Ok(result) => {
                diagnostics::info(
                    diagnostics::Category::Replacement,
                    "write_succeeded",
                    serde_json::json!({}),
                );
                if let Some(warning) = result.warning {
                    r.writing = false;
                    r.direct = false;
                    r.issue = Some("剪贴板备份需要处理，请查看恢复控件。");
                    self.notify(warning, true);
                    if self.mode == Mode::Hidden {
                        self.show_bubble(None);
                    }
                } else {
                    self.suppress_focus_restore_once = self.mode != Mode::Hidden;
                    self.request_hide();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview() -> GlosynApp {
        preview_for("See you soon", Some(Target::browser_for_test()))
    }

    fn preview_for(text: &str, target: Option<Target>) -> GlosynApp {
        let mut app = GlosynApp::for_test();
        // The runtime is never polled. Drive provider completions deterministically.
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.services.enabled = vec![Service::Google.name(), Service::YoudaoWeb.name()];
        app.preview_replacement(Captured {
            text: text.into(),
            target,
            warning: None,
        });
        app
    }

    fn complete(app: &mut GlosynApp, service: Service, text: &str) {
        let card = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .unwrap();
        app.handle_run_event(RunEvent::Done {
            run_id: card.run_id,
            service,
            result: Box::new(translate::ProviderResult {
                text: text.into(),
                ..Default::default()
            }),
        });
    }

    #[test]
    fn mixed_replacement_never_offers_an_echo_as_the_translation() {
        let mut app = preview_for("i need 爱你", None);
        app.settings.history_enabled = true;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        app.history_writer =
            Some(HistoryWriter::new(path.clone(), app.history.clone(), || {}).unwrap());
        assert_eq!(app.bubble.target_lang, "zh-HANS");
        let echo = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == Service::Google)
            .unwrap();
        let echo_query = echo.query.unwrap();
        app.handle_run_event(RunEvent::Done {
            run_id: echo.run_id,
            service: Service::Google,
            result: Box::new(translate::ProviderResult {
                text: "i need 爱你".into(),
                detected_lang: "zh-HANS".into(),
                ..Default::default()
            }),
        });
        assert!(app.minimal.loading);
        assert!(app.primary_text().is_none());
        assert!(app.replacement_issue().is_none());
        assert!(!app.replacement_copy_only());
        assert!(app.translation_cache.get(echo_query).is_none());

        complete(&mut app, Service::YoudaoWeb, "我需要爱你");
        assert_eq!(app.replacement_text(), Some("我需要爱你"));
        assert_eq!(app.primary_text(), Some("我需要爱你"));
        assert_eq!(
            app.replacement_candidates().collect::<Vec<_>>(),
            [Service::YoudaoWeb]
        );
        assert!(app.replacement_copy_only());
        assert!(app.replacement_issue().unwrap().contains("只读"));
        assert!(!app.can_replace());
        app.flush_history().unwrap();
        let history = HistoryStore::try_load_from(&path).unwrap();
        assert_eq!(
            history
                .lookup("i need 爱你", "zh-HANS")
                .unwrap()
                .translation,
            "我需要爱你"
        );
    }

    #[test]
    fn mixed_echoes_clear_streaming_text_and_allow_retry_in_the_same_direction() {
        let mut app = preview_for("i need 爱你", Some(Target::browser_for_test()));
        app.toggle_replacement_target();
        assert_eq!(app.bubble.target_lang, "en");
        app.handle_run_event(RunEvent::Streaming {
            run_id: app.active_run.as_ref().unwrap().id,
            service: Service::Google,
            offset: 0,
            text: "i need 爱你".into(),
        });
        complete(&mut app, Service::Google, "  I need 爱你  ");
        complete(&mut app, Service::YoudaoWeb, "i need 爱你");
        assert!(
            app.bubble
                .cards
                .iter()
                .all(|c| !c.complete() && c.text.is_empty())
        );
        assert!(app.minimal.error.as_deref().unwrap().contains("原文"));
        assert!(app.replacement_text().is_none());
        assert!(!app.can_replace());
        assert!(app.can_retry_minimal());

        app.retry_minimal();
        assert_eq!(app.bubble.target_lang, "en");
        complete(&mut app, Service::Google, "i need 爱你");
        complete(&mut app, Service::YoudaoWeb, "I need to love you.");
        assert_eq!(app.replacement_text(), Some("I need to love you."));
        assert!(app.can_replace());
    }

    #[test]
    fn edits_follow_the_selected_candidate_without_changing_provider_results() {
        let mut app = preview();
        complete(&mut app, Service::Google, "**再见**");
        assert_eq!(app.primary_text(), Some("再见"));
        assert_eq!(
            app.replacement_candidates().collect::<Vec<_>>(),
            [Service::Google]
        );
        let key = app.replacement_key().unwrap();
        app.edit_replacement(key, "下次见！".into());
        app.toggle_replacement_source();
        app.dispatch_deferred_services();
        complete(&mut app, Service::YoudaoWeb, "回头见");
        assert_eq!(app.primary_text(), Some("下次见！"));
        assert_eq!(app.primary_card().unwrap().text, "**再见**");
        app.choose_primary(Service::YoudaoWeb);
        app.edit_replacement(key, "旧编辑".into());
        assert_eq!(app.replacement_text(), Some("回头见"));
        assert_eq!(
            app.replacement_candidate_text(Service::Google),
            Some("下次见！")
        );
        app.choose_primary(Service::Google);
        assert!(app.replacement_source_expanded());
        assert_eq!(app.replacement_text(), Some("下次见！"));
        assert!(app.can_replace());
    }

    #[test]
    fn retry_and_language_change_reject_stale_edits_even_for_equal_length_results() {
        let mut app = preview();
        complete(&mut app, Service::Google, "甲译文");
        let first = app.replacement_key().unwrap();
        app.edit_replacement(first, "旧修改".into());
        app.retry_card(Service::Google);
        assert!(app.replacement_text().is_none());
        complete(&mut app, Service::Google, "乙译文");
        app.edit_replacement(first, "旧修改".into());
        assert_eq!(app.replacement_text(), Some("乙译文"));
        let second = app.replacement_key().unwrap();
        app.set_target_language("fr");
        complete(&mut app, Service::Google, "À bientôt");
        app.edit_replacement(second, "再次过期".into());
        assert_eq!(app.replacement_text(), Some("À bientôt"));
        assert!(app.can_replace());
    }

    #[test]
    fn a_failed_write_preserves_the_exact_edit_for_copy_only() {
        let mut app = preview();
        complete(&mut app, Service::Google, "**再见**");
        let key = app.replacement_key().unwrap();
        app.edit_replacement(key, app.bubble.source.clone());
        assert!(!app.can_replace());
        app.edit_replacement(key, "**字面内容**".into());
        let (_, text, direct) = app.take_replacement_write().unwrap();
        assert!(!direct);
        assert_eq!(text, "**字面内容**");
        assert!(app.take_replacement_write().is_none());
        assert!(!app.replacement_copy_only());
        app.edit_replacement(key, "迟到的编辑".into());
        app.dispatch_deferred_services();
        complete(&mut app, Service::YoudaoWeb, "回头见");
        app.choose_primary(Service::YoudaoWeb);
        app.finish_replacement(Err("选区已改变"));
        assert!(app.replacement_copy_only());
        assert_eq!(app.primary_text(), Some(text.as_str()));
        assert!(app.take_replacement_write().is_none());
    }

    #[test]
    fn same_language_polish_needs_a_capable_service_and_can_round_trip() {
        let mut app = preview_for("hello", Some(Target::browser_for_test()));
        complete(&mut app, Service::Google, "你好");
        assert!(!app.can_polish_replacement());
        app.set_target_language("en");
        complete(&mut app, Service::Google, "See you soon");
        assert_eq!(
            app.replacement_issue(),
            Some("同语种润色需启用 Bilibili 或大模型服务。")
        );
        assert!(!app.replacement_polishing());

        app.settings
            .services
            .enabled
            .push(Service::IndexTranslate.name());
        app.set_target_language("en");
        assert!(app.replacement_polishing());
        assert!(app.active_run.as_ref().unwrap().request.polish);
        assert_eq!(app.bubble.target_lang, "en");
        assert!(!app.replacement.as_ref().unwrap().direct);
        complete(&mut app, Service::IndexTranslate, "hello");
        assert_eq!(
            app.replacement_issue(),
            Some("原文表达已较自然，无需替换。")
        );

        app.toggle_replacement_polish();
        assert!(!app.replacement_polishing());
        assert_eq!(app.bubble.target_lang, "zh-HANS");
        assert!(!app.active_run.as_ref().unwrap().request.polish);
    }

    #[test]
    fn hidden_direct_replacement_keeps_the_minimal_fallback_cascade_alive() {
        let mut app = preview();
        app.replacement.as_mut().unwrap().direct = true;
        app.mode = Mode::Hidden;
        let run_id = app.active_run.as_ref().unwrap().id;
        app.handle_run_event(RunEvent::Failed {
            run_id,
            service: Service::Google,
            message: "provider failed".into(),
            partial: String::new(),
        });
        assert_eq!(app.mode, Mode::Hidden);
        assert!(app.translation_handles.contains_key(&Service::YoudaoWeb));
        assert!(!app.has_deferred_services());
        assert!(
            app.bubble
                .cards
                .iter()
                .any(|card| card.service == Service::YoudaoWeb && card.streaming)
        );
    }

    #[test]
    fn direct_replacement_waits_when_terminal_cards_have_deferred_services() {
        let mut app = preview();
        app.replacement.as_mut().unwrap().direct = true;
        app.mode = Mode::Hidden;
        let run = app.active_run.as_mut().unwrap();
        run.deferred_services = vec![Service::YoudaoWeb];
        let card = app
            .bubble
            .cards
            .iter_mut()
            .find(|card| card.service == Service::Google)
            .unwrap();
        card.streaming = false;
        card.finished = true;
        card.error = Some("failed".into());
        app.poll_replacement();
        assert!(app.replacement.as_ref().unwrap().direct);
    }

    #[test]
    fn polish_language_uses_script_and_clears_polish_for_a_different_target() {
        let mut app = preview_for("bonjour", Some(Target::browser_for_test()));
        app.settings.language_pair = Some(languages::LanguagePair {
            native: "en".into(),
            foreign: "fr".into(),
        });
        app.bubble.detected.clear();
        app.bubble.source_lang = "auto".into();
        assert_eq!(app.polish_language(), "fr");
        app.replacement.as_mut().unwrap().polish = true;
        app.bubble.target_lang = "en".into();
        app.sync_replacement_polish_with_target();
        assert!(!app.replacement_polishing());
    }

    #[test]
    fn polish_keeps_a_previously_detected_provider_language() {
        let mut app = preview_for("hello", Some(Target::browser_for_test()));
        app.bubble.detected = "en".into();
        app.settings
            .services
            .enabled
            .push(Service::IndexTranslate.name());
        app.toggle_replacement_polish();
        assert_eq!(app.bubble.detected, "en");
        assert!(app.active_run.as_ref().unwrap().request.polish);
    }

    #[test]
    fn natural_mixed_text_completes_instead_of_becoming_an_echo_error_during_polish() {
        let mut app = preview_for("i need 爱你", Some(Target::browser_for_test()));
        let run_id = app.active_run.as_ref().unwrap().id;
        app.replacement.as_mut().unwrap().polish = true;
        app.active_run.as_mut().unwrap().request.polish = true;
        let card = app
            .bubble
            .cards
            .iter_mut()
            .find(|card| card.service == Service::Google)
            .unwrap();
        card.streaming = true;
        card.finished = false;
        app.handle_run_event(RunEvent::Done {
            run_id,
            service: Service::Google,
            result: Box::new(translate::ProviderResult {
                text: "i need 爱你".into(),
                ..Default::default()
            }),
        });
        assert_eq!(
            app.replacement_issue(),
            Some("原文表达已较自然，无需替换。")
        );
    }

    #[test]
    fn exiting_polish_for_native_source_returns_to_configured_foreign_language() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.language_pair = Some(languages::LanguagePair {
            native: "ja".into(),
            foreign: "fr".into(),
        });
        app.settings.services.enabled = vec![Service::IndexTranslate.name()];
        app.preview_replacement(Captured {
            text: "こんにちは".into(),
            target: Some(Target::paste_fallback_for_test()),
            warning: None,
        });
        assert_eq!(app.bubble.target_lang, "fr");
        assert!(app.replacement_uses_paste_fallback());
        app.toggle_replacement_polish();
        assert!(app.replacement_polishing());
        assert_eq!(app.bubble.target_lang, "ja");
        app.toggle_replacement_polish();
        assert!(!app.replacement_polishing());
        assert_eq!(app.bubble.target_lang, "fr");
    }

    #[test]
    fn direct_replacement_dispatches_plain_text_once_and_closes_on_success() {
        let mut app = preview();
        app.replacement.as_mut().unwrap().direct = true;
        app.set_mode(Mode::Hidden);
        complete(&mut app, Service::Google, "**再见**");
        assert!(app.replacement_key().is_none());
        let (_, text, direct) = app.take_replacement_write().unwrap();
        assert!(direct);
        assert_eq!(text, "再见");
        assert!(app.take_replacement_write().is_none());
        app.finish_replacement(Ok(selection::replacement::WriteResult { warning: None }));
        assert!(!app.replacing());
        assert_eq!(app.mode, Mode::Hidden);
        assert!(app.take_replacement_write().is_none());
    }

    #[test]
    fn losing_focus_keeps_the_actual_preview_copyable() {
        let mut app = preview();
        complete(&mut app, Service::Google, "**再见**");
        app.blur_replacement();
        assert!(app.replacement_copy_only());
        assert_eq!(app.replacement_text(), Some("再见"));
        assert!(!app.can_replace());
    }
}
