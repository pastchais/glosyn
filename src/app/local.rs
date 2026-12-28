use super::*;

pub(crate) const LOCAL_LOOKUP_MISS: &str =
    "本机词典未收录。可查中英文单词、复制原文、截图提字或转换命名。";

impl GlosynApp {
    pub(crate) fn local_only(&self) -> bool {
        self.local_session.is_some()
    }

    pub(crate) fn online_pronunciation(&self) -> bool {
        !self.local_only() && self.settings.online_pronunciation
    }

    pub(super) fn permit_network(&mut self) -> bool {
        if !self.local_only() {
            return true;
        }
        self.notify("本次仅本机，结束后可联网。".into(), false);
        false
    }

    pub(super) fn track_request(&mut self, task: tokio::task::JoinHandle<()>) {
        self.auxiliary_requests
            .retain(|handle| !handle.is_finished());
        self.auxiliary_requests.push(task);
    }

    fn cancel_online_work(&mut self) {
        self.anki_generation = self.anki_generation.wrapping_add(1);
        if let Some(task) = self.prewarm_handle.take() {
            task.abort();
        }
        for task in self.auxiliary_requests.drain(..) {
            task.abort();
        }
        if self.anki_testing || self.anki_syncing {
            self.anki_status = Some((false, "已停止请求。同步中的卡片请先在 Anki 核对。".into()));
            self.anki_testing = false;
            self.anki_syncing = false;
        }
        if let Some(ui) = &mut self.settings_ui {
            ui.tests.retain(|_, state| !state.running);
            ui.model_lists
                .retain(|_, state| !matches!(state, ModelList::Loading(_)));
        }
    }

    pub(super) fn resume_previous_history(&mut self) -> Result<(), String> {
        if let Some(entry) = self.history_before_local.as_deref().cloned() {
            self.ensure_history_writer()?.record(entry)?;
            self.history_before_local = None;
        }
        Ok(())
    }

    pub(super) fn local_session_blocker(&self) -> Option<&'static str> {
        self.panel_blocker
            .or_else(|| self.replacing().then_some("请先完成或取消写回。"))
    }

    pub(super) fn set_local_session(&mut self, session: Option<uuid::Uuid>) {
        if self.local_session == session {
            return;
        }
        if let Some(id) = session
            && !self.local_only()
            && let Some(reason) = self.local_session_blocker()
        {
            self.send_resident(UiToResident::EndLocalSession(id));
            self.notify(format!("未开启仅本机。{reason}"), true);
            return;
        }
        audio::set_local_only(session.is_some());
        audio::stop(None);
        self.bubble.cleared_input = None;
        self.bubble.use_original = false;
        self.bubble.local_prepared = None;
        if self.mode == Mode::Badge {
            self.set_mode(Mode::Hidden);
        }
        if self.local_only() {
            self.try_clear_bubble();
            self.bubble.llm_profile_override = None;
            self.notice = None;
            self.last_snip_region = self.previous_snip_region.take();
            if matches!(self.mode, Mode::Snip | Mode::Bubble | Mode::Minimal) {
                self.set_mode(Mode::Hidden);
            }
        }
        if session.is_some() {
            self.cancel_online_work();
            self.previous_snip_region = self.last_snip_region.take();
            if let Some(entry) = self.current_history_entry() {
                self.history_before_local = Some(Box::new(entry));
            }
            self.history_dirty = false;
            self.active_run = None;
            self.cancel_translation_tasks();
            self.bubble.cards.clear();
            self.bubble.lexical = None;
            self.minimal = MinimalState::default();
            self.bubble.show_services = false;
            self.bubble.show_history = false;
            self.bubble.pending_flashcard = false;
        }
        self.local_session = session;
        if session.is_none() {
            self.queue_run_history();
        }
        if let Some(updates) = &mut self.updates {
            updates.pause_network(&mut self.update_state, session.is_some());
        }
        self.refresh_tray_state();
        self.request_ui_refresh();
    }

    pub(crate) fn end_local_session(&mut self) {
        if let Some(id) = self.local_session {
            self.set_local_session(None);
            self.send_resident(UiToResident::EndLocalSession(id));
        }
    }

    pub(super) fn lookup_local(
        &mut self,
        prepared: String,
        target_lang: String,
        detected: String,
        mixed: bool,
    ) {
        if self.notice.as_ref().is_some_and(|notice| !notice.error) {
            self.notice = None;
        }
        self.bubble.target_lang.clone_from(&target_lang);
        self.bubble.detected = detected;
        self.bubble.source_mixed = mixed;
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
        self.bubble.recognizing = false;
        self.bubble.lexical = None;
        self.history_dirty = false;
        self.bubble.local_prepared = (prepared != self.bubble.source).then(|| prepared.clone());
        let request = Request {
            text: prepared,
            source_lang: self.bubble.source_lang.clone(),
            target_lang,
            translation_only: false,
            polish: false,
        };
        let mut card = CardState::new(Service::Dictionary);
        card.run_id = self.next_run_id;
        self.next_run_id += 1;
        card.finished = true;
        match translate::dictionary::lookup_embedded(&request) {
            Ok(entry) => {
                card.text = entry.display_text();
                card.detected_lang.clone_from(&self.bubble.detected);
                self.bubble.lexical = Some(entry.clone());
                self.minimal.dictionary = Some(entry.clone());
                card.dictionary = Some(entry);
            }
            Err(TranslateError::Skip) => {
                card.error = Some(LOCAL_LOOKUP_MISS.into());
            }
            Err(error) => card.error = Some(error.user_message()),
        }
        self.bubble.cards = vec![card];
        self.minimal.select_result(&self.bubble.cards);
    }
}
