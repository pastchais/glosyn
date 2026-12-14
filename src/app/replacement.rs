use super::*;
use selection::replacement::{Captured, Target};

pub(super) struct Replacement {
    run_id: u64,
    target: Option<Target>,
    suggested_pair: Option<languages::LanguagePair>,
    direct: bool,
    writing: bool,
    issue: Option<&'static str>,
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
        let suggested_pair = (self.settings.language_pair.is_none() && self.settings_ui.is_none())
            .then(|| languages::LanguagePair::suggested(&self.settings.target_language));
        let first_run = self.next_run_id;
        self.open_with_text(captured.text, true);
        // Cache hits can finish and start another run before open_with_text returns.
        let Some(run) = self.active_run.as_ref().filter(|run| run.id >= first_run) else {
            return;
        };
        let issue = captured
            .target
            .is_none()
            .then_some("选区只读或无法验证，请复制译文。");
        self.replacement = Some(Replacement {
            run_id: run.id,
            target: captured.target,
            suggested_pair,
            direct: false,
            writing: false,
            issue,
        });
        // A provider may normalize the source even when it detects the same language.
        self.maybe_reroute_same_language();
        let direct = self.settings.direct_replacement
            && !self.bubble.auto_rerouted
            && self.settings.language_pair.is_some()
            && self
                .replacement
                .as_ref()
                .and_then(|replacement| replacement.target.as_ref())
                .is_some_and(Target::supports_direct)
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
    }

    pub(super) fn resume_preview(&mut self, mut preview: Replacement) {
        if self.mode == Mode::Minimal
            && let Some(run) = &self.active_run
        {
            preview.run_id = run.id;
            preview.direct = false;
            self.replacement = Some(preview);
        }
    }

    pub fn replacing(&self) -> bool {
        self.replacement.is_some()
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
        if r.issue.is_some() {
            return r.issue;
        }
        if !self.bubble.source_mixed
            && languages::same_language(&self.bubble.detected, &self.bubble.target_lang)
        {
            return Some("原文已是目标语言，请切换目标语言。");
        }
        let card = self.primary_card()?;
        if matches!(card.service, Service::Dictionary | Service::SavedResult) {
            return Some("仅有释义，请复制或启用翻译服务。");
        }
        if card.text.trim() == self.bubble.source.trim() {
            return Some("译文与原文相同，请核对翻译方向。");
        }
        None
    }

    pub fn can_replace(&self) -> bool {
        self.replacement.as_ref().is_some_and(|r| {
            r.target.is_some()
                && self.active_run.as_ref().is_some_and(|run| {
                    run.id == r.run_id
                        && run.source == self.bubble.source
                        && run.target_lang == self.bubble.target_lang
                })
        }) && self.primary_card().is_some()
            && self.replacement_issue().is_none()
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
        } else if self.bubble.cards.iter().all(CardState::is_terminal)
            || self.replacement_issue().is_some()
        {
            self.replacement.as_mut().unwrap().direct = false;
            self.set_mode(Mode::Minimal);
        }
    }

    pub fn confirm_replacement(&mut self) {
        if !self.can_replace() || self.quitting {
            return;
        }
        let translation = self.primary_text().unwrap().to_owned();
        let r = self.replacement.as_mut().unwrap();
        // Consume the target before dispatch. A double click, retry or late
        // translation can never issue a second write against this snapshot.
        let target = r.target.take().unwrap();
        r.writing = true;
        let preview = if r.direct { 0 } else { platform::main_window() };
        if !r.direct && preview == 0 {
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

    pub(super) fn finish_replacement(&mut self, result: Result<(), &'static str>) {
        let Some(r) = &mut self.replacement else {
            return;
        };
        if !r.writing {
            return;
        }
        if let Err(error) = result {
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
        } else {
            diagnostics::info(
                diagnostics::Category::Replacement,
                "write_succeeded",
                serde_json::json!({}),
            );
            self.suppress_focus_restore_once = self.mode != Mode::Hidden;
            self.request_hide();
        }
    }
}
