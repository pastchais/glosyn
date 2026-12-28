use super::*;
use selection::replacement::{Captured, Target};

mod protection;

#[derive(Clone)]
struct ReplacementText {
    run_id: u64,
    value: String,
    issue: Option<String>,
}

impl ReplacementText {
    fn new(run_id: u64, source: &str, value: String) -> Self {
        let issue = protection::difference(source, &value);
        Self {
            run_id,
            value,
            issue,
        }
    }

    fn from_provider(card: &CardState, source: &str) -> Self {
        if card.text.contains("](") {
            return Self::new(card.run_id, source, card.text.clone());
        }
        let plain = Self::new(card.run_id, source, crate::ui::plain_text(&card.text));
        if plain.issue.is_some()
            && plain.value != card.text
            && protection::difference(source, &card.text).is_none()
        {
            return Self {
                run_id: card.run_id,
                value: card.text.clone(),
                issue: None,
            };
        }
        plain
    }
}

struct SelectionVariant {
    key: QueryKey,
    card: CardState,
    candidate: ReplacementText,
}

pub(super) struct Replacement {
    run_id: u64,
    target: Option<Target>,
    application: Option<String>,
    suggested_pair: Option<languages::LanguagePair>,
    source_expanded: bool,
    options_expanded: bool,
    // An identical in-flight query can be reused across runs. A per-service retry
    // gets a new event id even if the enclosing translation run stays the same.
    texts: HashMap<Service, ReplacementText>,
    direct: bool,
    writing: bool,
    issue: Option<&'static str>,
    policy: config::ReplacementPolicy,
    polish: bool,
    translation_target: Option<String>,
    alternate: Option<SelectionVariant>,
    bilingual: bool,
    back_translation: Option<BackTranslation>,
    tone: Option<ToneState>,
}

impl Replacement {
    pub(super) fn restore_variant(&mut self, key: QueryKey, run_id: u64) -> Option<CardState> {
        if self.alternate.as_ref()?.key != key {
            return None;
        }
        let mut variant = self.alternate.take()?;
        variant.card.run_id = run_id;
        variant.candidate.run_id = run_id;
        self.texts.insert(variant.card.service, variant.candidate);
        Some(variant.card)
    }

    pub(super) fn clear_variant(&mut self) {
        self.alternate = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplacementTone {
    BusinessEmail,
    FriendlyChat,
    GithubIssue,
    ConciseReply,
}

impl ReplacementTone {
    fn from_slug(slug: &str) -> Option<Self> {
        Some(match slug {
            "business-email" => Self::BusinessEmail,
            "friendly-chat" => Self::FriendlyChat,
            "github-issue" => Self::GithubIssue,
            "concise-reply" => Self::ConciseReply,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::BusinessEmail => "商务邮件",
            Self::FriendlyChat => "友好聊天",
            Self::GithubIssue => "GitHub Issue",
            Self::ConciseReply => "简洁回复",
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Self::BusinessEmail => {
                "将译文改写为得体的商务邮件语气，措辞专业清晰，保留原意、事实和必要信息；只输出调整后的译文，不要解释。"
            }
            Self::FriendlyChat => {
                "将译文改写为轻松友好的日常聊天语气，自然亲切，保留原意；只输出调整后的译文，不要解释。"
            }
            Self::GithubIssue => {
                "将译文改写为简洁准确的 GitHub Issue 风格，结构清晰、事实明确，保留技术术语和原意；只输出调整后的译文，不要解释。"
            }
            Self::ConciseReply => {
                "将译文改写为简洁直接的回复，删去冗余表达，保留原意和关键信息；只输出调整后的译文，不要解释。"
            }
        }
    }
}

struct ToneState {
    tone: ReplacementTone,
    candidate: (u64, Service),
    source_text: String,
    base_text: String,
    target_lang: String,
    request_id: u64,
    pending: bool,
    error: Option<String>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

pub(crate) struct BackTranslation {
    request_id: u64,
    pub expanded: bool,
    candidate: (u64, Service),
    source_text: String,
    pub target_lang: String,
    pub loading: bool,
    pub text: String,
    pub error: Option<String>,
}

impl Drop for ToneState {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

impl GlosynApp {
    pub(super) fn active_replacement_policy(&self) -> config::ReplacementPolicy {
        self.settings
            .app_scene_presets
            .then_some(self.bubble.active_scene.as_ref())
            .flatten()
            .map_or(config::ReplacementPolicy::Auto, |scene| {
                scene.replacement_policy
            })
    }

    pub(super) fn capture_replacement(&mut self) {
        self.capture_replacement_from(
            platform::foreground_window(),
            None,
            SelectionIntent::Replace,
        );
    }

    pub(super) fn capture_replacement_from(
        &mut self,
        root: isize,
        badge: Option<BadgeSelection>,
        intent: SelectionIntent,
    ) {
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
        self.badge_capture = badge.clone();
        let cancelled = selection::CaptureCancellation::default();
        self.selection_cancel = Some(cancelled.clone());
        let owner = self.tray_popup_hwnd;
        let epoch = trigger::foreground_epoch();
        let tx = self.event_sender();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let result = match badge {
                Some(selection) if selection.cursor.is_some() => {
                    selection::replacement::capture_badge(&selection, owner, &cancelled)
                }
                Some(selection) if !selection.is_current() => {
                    Err(selection::CaptureError::Cancelled)
                }
                _ => selection::replacement::capture(root, owner, epoch, &cancelled),
            };
            let _ = tx.send(AppEvent::ReplacementCaptured {
                seq,
                intent,
                result,
            });
            wake.send();
        });
    }

    #[cfg(test)]
    pub(super) fn preview_replacement(&mut self, captured: Captured) {
        self.preview_selection(captured, SelectionIntent::Replace);
    }

    pub(super) fn preview_selection(&mut self, captured: Captured, intent: SelectionIntent) {
        if captured.text.trim().is_empty() {
            return;
        }
        if self.local_only() {
            self.open_with_text(captured.text, true);
            self.notify("本次仅本机，可复制查词结果，已暂停自动写回。".into(), false);
            return;
        }
        let suggested_pair = (self.settings.language_pair.is_none() && self.settings_ui.is_none())
            .then(|| languages::LanguagePair::suggested(&self.settings.target_language));
        let first_run = self.next_run_id;
        let warning = captured.warning;
        // Replacement previews require translation-only queries; keep the marker
        // in place so the initial query and any cached reroute see it.
        self.clear_replacement_back_translation();
        let previous = self.replacement.replace(Replacement {
            run_id: first_run,
            application: captured
                .target
                .as_ref()
                .and_then(Target::application_name)
                .or_else(|| self.last_external_app_name()),
            target: captured.target,
            suggested_pair,
            source_expanded: false,
            options_expanded: false,
            texts: HashMap::new(),
            direct: false,
            writing: false,
            issue: None,
            policy: config::ReplacementPolicy::Auto,
            polish: intent == SelectionIntent::Polish,
            translation_target: None,
            alternate: None,
            bilingual: false,
            back_translation: None,
            tone: None,
        });
        self.open_with_text(captured.text, true);
        let policy = self.active_replacement_policy();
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
            replacement.policy = policy;
            if copy_only {
                replacement.target = None;
            }
        }
        // A provider may normalize the source even when it detects the same language.
        if !self.maybe_reroute_same_language() {
            self.sync_replacement_texts();
        }
        let direct = intent == SelectionIntent::Replace
            && self.settings.direct_replacement
            && warning.is_none()
            && !selection::has_backup()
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

    pub(super) fn take_preview(&mut self) -> Option<Replacement> {
        self.clear_replacement_back_translation();
        self.replacement.take()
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

    pub(crate) fn replacement_options_expanded(&self) -> bool {
        self.replacement
            .as_ref()
            .is_some_and(|preview| preview.options_expanded)
    }

    pub(crate) fn toggle_replacement_options(&mut self) {
        if let Some(preview) = &mut self.replacement {
            preview.options_expanded = !preview.options_expanded;
        }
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
        let candidate_now = self.primary_card().map(|card| (card.run_id, card.service));
        let source_now = self.bubble.source.clone();
        let target_now = self.bubble.target_lang.clone();
        let Some(preview) = &mut self.replacement else {
            return;
        };
        // Completed cards are immutable. Preserve user edits when another provider
        // finishes, without changing the provider result stored in history or cache.
        for card in self.bubble.cards.iter().filter(|c| c.complete()) {
            if preview
                .texts
                .get(&card.service)
                .is_some_and(|text| text.run_id == card.run_id)
            {
                continue;
            }
            preview.texts.insert(
                card.service,
                ReplacementText::from_provider(card, &source_now),
            );
        }
        if preview.tone.as_ref().is_some_and(|state| {
            Some(state.candidate) != candidate_now
                || state.source_text != source_now
                || state.target_lang != target_now
        }) {
            preview.tone = None;
        }
        if preview.back_translation.is_some() && self.replacement_back_translation().is_none() {
            self.clear_replacement_back_translation();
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

    pub(super) fn selection_candidate_text(&self, service: Service, run_id: u64) -> Option<String> {
        if self.bubble.dirty || self.local_only() {
            return None;
        }
        let card = self
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service && card.run_id == run_id)?;
        if !card.complete()
            || card.is_suppressed()
            || matches!(service, Service::Dictionary | Service::SavedResult)
        {
            return None;
        }
        let candidate = ReplacementText::from_provider(card, &self.bubble.source);
        if candidate.run_id != run_id || candidate.issue.is_some() {
            return None;
        }
        Some(candidate.value.clone())
    }

    pub fn replacement_candidate_text(&self, service: Service) -> Option<&str> {
        let preview = self.current_replacement()?;
        let card = self
            .bubble
            .cards
            .iter()
            .find(|c| c.service == service && c.complete())?;
        let text = preview.texts.get(&service)?;
        (text.run_id == card.run_id).then_some(text.value.as_str())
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

    pub fn edit_replacement(&mut self, key: (u64, Service), text: String) -> bool {
        if self.replacement_key() != Some(key) {
            return false;
        }
        let (task, service) = key;
        let preview = self.replacement.as_mut().unwrap();
        preview.texts.insert(
            service,
            ReplacementText::new(task, &self.bubble.source, text),
        );
        preview.tone = None;
        self.clear_replacement_back_translation();
        true
    }

    pub fn replacement_edit_issue(&self, key: (u64, Service), value: &str) -> Option<String> {
        if self.replacement_key() != Some(key) {
            return Some("候选已变化，请重新编辑。".into());
        }
        if value.trim().is_empty() || value.contains('\0') {
            return Some("请输入有效内容。".into());
        }
        if self.replacement_read_only() {
            return None;
        }
        self.replacement_value_issue(value)
            .map(str::to_owned)
            .or_else(|| protection::difference(&self.bubble.source, value))
    }

    pub fn replacement_tone_options() -> [(&'static str, &'static str); 4] {
        [
            ("business-email", ReplacementTone::BusinessEmail.label()),
            ("friendly-chat", ReplacementTone::FriendlyChat.label()),
            ("github-issue", ReplacementTone::GithubIssue.label()),
            ("concise-reply", ReplacementTone::ConciseReply.label()),
        ]
    }

    fn active_tone_state(&self) -> Option<&ToneState> {
        let state = self.current_replacement()?.tone.as_ref()?;
        let card = self.primary_card()?;
        (state.candidate == (card.run_id, card.service)
            && state.source_text == self.bubble.source
            && state.target_lang == self.bubble.target_lang)
            .then_some(state)
    }

    pub fn replacement_toning(&self) -> Option<&'static str> {
        let state = self.active_tone_state()?;
        Some(match state.tone {
            ReplacementTone::BusinessEmail => "business-email",
            ReplacementTone::FriendlyChat => "friendly-chat",
            ReplacementTone::GithubIssue => "github-issue",
            ReplacementTone::ConciseReply => "concise-reply",
        })
    }

    pub fn replacement_tone_pending(&self) -> bool {
        self.active_tone_state().is_some_and(|state| state.pending)
    }

    pub fn replacement_tone_error(&self) -> Option<String> {
        self.active_tone_state()?.error.clone()
    }

    fn tone_service(&self) -> Option<Service> {
        let card = self.primary_card()?;
        if card.service.supports_polish()
            && self
                .settings
                .services
                .active()
                .any(|active| active == card.service)
            && self
                .credentials
                .require(card.service.required_keys())
                .is_ok()
        {
            return Some(card.service);
        }
        self.settings.services.active().find(|service| {
            service.supports_polish() && self.credentials.require(service.required_keys()).is_ok()
        })
    }

    pub fn can_tone_replacement(&self) -> bool {
        self.current_replacement()
            .is_some_and(|preview| !preview.direct && !preview.writing)
            && self.tone_service().is_some()
    }

    fn replacement_source_lang(&self) -> String {
        let detected = self.bubble.detected.trim();
        if !detected.is_empty() && detected != "unknown" && detected != "latin" {
            return detected.to_owned();
        }
        if !self.bubble.source_lang.is_empty() && self.bubble.source_lang != "auto" {
            return self.bubble.source_lang.clone();
        }
        self.polish_language()
    }

    pub fn toggle_replacement_tone(
        &mut self,
        slug: &str,
    ) -> Option<(u64, tokio::sync::oneshot::Receiver<Result<String, String>>)> {
        let tone = ReplacementTone::from_slug(slug)?;
        if !self.permit_network()
            || self.replacement_writing()
            || !self.translation_change_allowed()
        {
            return None;
        }
        if !self
            .current_replacement()
            .is_some_and(|preview| !preview.direct && !preview.writing)
        {
            return None;
        }
        let card = self.primary_card()?;
        let card_run_id = card.run_id;
        let card_service = card.service;
        let candidate = (card_run_id, card_service);
        let current_text = self.replacement_text()?.to_owned();
        if current_text.trim().is_empty() || current_text.contains('\0') {
            return None;
        }
        let source_text = self.bubble.source.clone();
        let target_lang = self.bubble.target_lang.clone();
        let existing = {
            let preview = self.current_replacement()?;
            preview.tone.as_ref().and_then(|state| {
                (state.candidate == candidate
                    && state.source_text == source_text
                    && state.target_lang == target_lang)
                    .then(|| (state.tone, state.base_text.clone()))
            })
        };
        if existing.as_ref().is_some_and(|(active, _)| *active == tone) {
            let base_text = existing.map(|(_, base)| base).unwrap_or_default();
            if let Some(preview) = self.replacement.as_mut() {
                preview.tone = None;
                preview.texts.insert(
                    card_service,
                    ReplacementText::new(card_run_id, &source_text, base_text),
                );
            }
            self.clear_replacement_back_translation();
            return None;
        }
        let switching = existing.is_some();
        let base_text = existing
            .map(|(_, base)| base)
            .unwrap_or_else(|| current_text.clone());
        let service = match self.tone_service() {
            Some(service) => service,
            None => {
                self.notify(
                    "当前没有支持润色的翻译服务，请启用 Bilibili 或大模型服务。".into(),
                    true,
                );
                return None;
            }
        };
        let Some(runtime) = self.ensure_runtime() else {
            self.notify("异步运行时初始化失败，无法调整语气。".into(), true);
            return None;
        };
        let mut settings = self.settings.clone();
        settings.llm_profile = self.active_llm_profile().to_owned();
        let credentials = self.credentials.clone();
        let source_lang = self.replacement_source_lang();
        let request_source = match self.refinement_source() {
            Ok(source) => source,
            Err(error) => {
                self.notify(error.user_message(), true);
                return None;
            }
        };
        let request_base = base_text.clone();
        let request_target = target_lang.clone();
        let instruction = tone.instruction().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let request_id = self.next_run_id;
        self.next_run_id += 1;
        let handle = runtime.spawn(async move {
            let request = translate::RefineRequest {
                source: request_source,
                current_translation: request_base,
                source_lang,
                target_lang: request_target,
                instruction,
            };
            let result = providers::refine(service, &request, &settings, &credentials, &|_, _| {})
                .await
                .map(|result| result.text.trim().to_owned())
                .map_err(|error| error.user_message())
                .and_then(|text| {
                    if text.is_empty() {
                        Err("服务未返回语气调整结果。".into())
                    } else {
                        Ok(text)
                    }
                });
            let _ = tx.send(result);
        });
        let preview = self.replacement.as_mut()?;
        if switching {
            preview.texts.insert(
                card_service,
                ReplacementText::new(card_run_id, &source_text, base_text.clone()),
            );
        }
        preview.tone = Some(ToneState {
            tone,
            candidate,
            source_text,
            base_text,
            target_lang,
            request_id,
            pending: true,
            error: None,
            handle: Some(handle),
        });
        self.clear_replacement_back_translation();
        Some((request_id, rx))
    }

    pub fn finish_replacement_tone(&mut self, request_id: u64, result: Result<String, String>) {
        let Some(preview) = self.replacement.as_ref() else {
            return;
        };
        let Some(state) = preview.tone.as_ref() else {
            return;
        };
        if state.request_id != request_id || !state.pending {
            return;
        }
        let candidate = state.candidate;
        let source_text = state.source_text.clone();
        let target_lang = state.target_lang.clone();
        let base_text = state.base_text.clone();
        let candidate_now = self.primary_card().map(|card| (card.run_id, card.service));
        let current_valid = self.current_replacement().is_some();
        let still_current = current_valid
            && candidate_now == Some(candidate)
            && source_text == self.bubble.source
            && target_lang == self.bubble.target_lang
            && self
                .replacement_text()
                .is_some_and(|text| text == base_text);
        if !still_current {
            if let Some(preview) = self.replacement.as_mut()
                && preview
                    .tone
                    .as_ref()
                    .is_some_and(|state| state.request_id == request_id)
            {
                preview.tone = None;
            }
            return;
        }
        let mut clear_back_translation = false;
        {
            let Some(preview) = self.replacement.as_mut() else {
                return;
            };
            let Some(state) = preview.tone.as_mut() else {
                return;
            };
            state.pending = false;
            state.handle = None;
            match result {
                Ok(text) if !text.trim().is_empty() => {
                    state.error = None;
                    preview.texts.insert(
                        candidate.1,
                        ReplacementText::new(candidate.0, &source_text, text.trim().to_owned()),
                    );
                    clear_back_translation = true;
                }
                Ok(_) => {
                    state.error = Some("服务未返回语气调整结果。".into());
                }
                Err(error) => {
                    state.error = Some(if error.trim().is_empty() {
                        "语气调整失败，请重试。".into()
                    } else {
                        error
                    });
                }
            }
        }
        if clear_back_translation {
            self.clear_replacement_back_translation();
        }
    }

    pub fn replacement_tone_service_label(&self) -> Option<String> {
        let service = self.tone_service()?;
        Some(service.label(&self.settings.services).to_owned())
    }

    pub fn replacement_back_translation_target(&self) -> Option<String> {
        if self.replacement_polishing() {
            return None;
        }
        let detected = self.bubble.detected.trim();
        let detected = (!detected.is_empty()).then_some(detected);
        let reference = self
            .settings
            .language_pair
            .as_ref()
            .map(|pair| pair.native.as_str())
            .or(detected)
            .unwrap_or_else(|| self.settings.reading_language());
        if !languages::same_language(reference, &self.bubble.target_lang) {
            return Some(reference.to_owned());
        }
        detected
            .filter(|language| !languages::same_language(language, &self.bubble.target_lang))
            .map(str::to_owned)
    }

    pub fn replacement_back_translation(&self) -> Option<&BackTranslation> {
        let state = self.current_replacement()?.back_translation.as_ref()?;
        let card = self.primary_card()?;
        (state.candidate == (card.run_id, card.service)
            && self.replacement_text()? == state.source_text
            && self.replacement_back_translation_target()? == state.target_lang)
            .then_some(state)
    }

    pub fn clear_replacement_back_translation(&mut self) {
        if let Some(handle) = self.back_translation_handle.take() {
            handle.abort();
        }
        if let Some(preview) = &mut self.replacement {
            preview.back_translation = None;
        }
    }

    pub fn toggle_back_translation(&mut self) {
        if self.replacement_back_translation().is_some()
            && let Some(check) = self
                .replacement
                .as_mut()
                .and_then(|preview| preview.back_translation.as_mut())
        {
            check.expanded = !check.expanded;
            return;
        }
        self.request_replacement_back_translation();
    }

    pub fn request_replacement_back_translation(&mut self) {
        if !self.permit_network() {
            return;
        }
        if !self
            .current_replacement()
            .is_some_and(|preview| !preview.direct && !preview.writing)
            || !self.translation_change_allowed()
        {
            return;
        }
        let (Some(target_lang), Some(card), Some(text)) = (
            self.replacement_back_translation_target(),
            self.primary_card(),
            self.replacement_text(),
        ) else {
            return;
        };
        if text.trim().is_empty() || text.contains('\0') {
            return;
        }
        let text = text.to_owned();
        let candidate = (card.run_id, card.service);
        let service = match card.service {
            Service::Dictionary | Service::SavedResult => {
                self.settings.services.active().find(|service| {
                    !matches!(service, Service::Dictionary | Service::SavedResult)
                        && self.credentials.require(service.required_keys()).is_ok()
                })
            }
            service => self
                .settings
                .services
                .active()
                .find(|active| *active == service),
        };
        let Some(service) = service else {
            self.notify("请先启用可用的翻译服务。".into(), true);
            return;
        };
        let Some(runtime) = self.ensure_runtime() else {
            self.notify("异步运行时初始化失败，无法回译。".into(), true);
            return;
        };
        let request = Request {
            text,
            source_lang: self.bubble.target_lang.clone(),
            target_lang: target_lang.clone(),
            translation_only: true,
            polish: false,
        };
        self.clear_replacement_back_translation();
        let request_id = self.next_run_id;
        self.next_run_id += 1;
        let seq = self.capture_seq;
        let mut settings = self.settings.clone();
        settings.llm_profile = self.active_llm_profile().to_owned();
        let credentials = self.credentials.clone();
        let tx = self.event_sender();
        let wake = self.wake.clone();
        self.replacement.as_mut().unwrap().back_translation = Some(BackTranslation {
            request_id,
            expanded: true,
            candidate,
            source_text: request.text.clone(),
            target_lang,
            loading: true,
            text: String::new(),
            error: None,
        });
        self.back_translation_handle = Some(runtime.spawn(async move {
            let result = back_translate(service, request, &settings, &credentials).await;
            let _ = tx.send(AppEvent::BackTranslation {
                seq,
                request_id,
                result,
            });
            wake.send();
        }));
    }

    pub(super) fn finish_back_translation(
        &mut self,
        request_id: u64,
        result: Result<String, String>,
    ) {
        let Some(state) = self
            .replacement
            .as_mut()
            .and_then(|preview| preview.back_translation.as_mut())
        else {
            return;
        };
        if state.request_id != request_id || !state.loading {
            return;
        }
        self.back_translation_handle = None;
        state.loading = false;
        match result {
            Ok(text) if !text.trim().is_empty() => state.text = text,
            Err(error) if !error.is_empty() => state.error = Some(error),
            _ => state.error = Some("服务未返回回译结果。".into()),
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

    pub fn replacement_bilingual(&self) -> bool {
        self.current_replacement()
            .is_some_and(|r| r.bilingual && !r.polish && !r.direct)
    }

    pub fn can_toggle_replacement_bilingual(&self) -> bool {
        self.current_replacement()
            .is_some_and(|r| !r.writing && !r.direct && !r.polish)
    }

    pub fn toggle_replacement_bilingual(&mut self) {
        if self.replacement_writing()
            || !self.translation_change_allowed()
            || !self
                .current_replacement()
                .is_some_and(|r| !r.writing && !r.direct && !r.polish)
        {
            return;
        }
        if let Some(preview) = self.replacement.as_mut() {
            preview.bilingual = !preview.bilingual;
            if preview.bilingual {
                preview.direct = false;
            }
        }
    }

    /// Text actually written or copied: translation only by default, or
    /// translation followed by the original when bilingual write-back is on.
    pub fn replacement_output_text(&self) -> Option<String> {
        Some(self.replacement_output_for(self.replacement_text()?))
    }

    fn replacement_output_for(&self, text: &str) -> String {
        if self.replacement_bilingual() {
            let source = self.bubble.source.trim_end();
            if !source.is_empty() && !text.trim().is_empty() {
                return format!("{}\n\n{source}", text.trim_end());
            }
        }
        text.to_owned()
    }

    pub(crate) fn copy_replacement_edit(&mut self, key: (u64, Service), text: String) -> bool {
        if !self.replacement_read_only() || self.replacement_edit_issue(key, &text).is_some() {
            return false;
        }
        let output = self.replacement_output_for(&text);
        self.copy_text(&output, Some("confirm-replace")) && self.edit_replacement(key, text)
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
            replacement.bilingual = false;
        } else if !same {
            replacement.polish = false;
        }
    }

    pub(super) fn polish_language(&self) -> String {
        if !self.bubble.detected.is_empty() {
            languages::canonical(&self.bubble.detected).to_owned()
        } else if !self.bubble.source_lang.is_empty() && self.bubble.source_lang != "auto" {
            languages::canonical(&self.bubble.source_lang).to_owned()
        } else {
            let detected = langdetect::detect(&self.bubble.source);
            let mixed = langdetect::is_mixed_language(&self.bubble.source);
            if !mixed && !matches!(detected.as_str(), "unknown" | "latin") {
                return languages::canonical(&detected).to_owned();
            }
            if let Some(pair) = &self.settings.language_pair {
                let source = if languages::same_language(&self.bubble.target_lang, &pair.native) {
                    &pair.foreign
                } else if languages::same_language(&self.bubble.target_lang, &pair.foreign) {
                    &pair.native
                } else {
                    &pair.foreign
                };
                return source.to_owned();
            }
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

    fn completed_selection_variant(&self) -> Option<SelectionVariant> {
        let preview = self.current_replacement()?;
        let run = self.active_run.as_ref()?;
        let card = self.primary_card()?;
        let candidate = preview.texts.get(&card.service)?;
        if !card.complete() || candidate.run_id != card.run_id || preview.tone.is_some() {
            return None;
        }
        Some(SelectionVariant {
            key: QueryKey::new(&run.request, card.service, &run.settings),
            card: card.clone(),
            candidate: candidate.clone(),
        })
    }

    #[cfg(test)]
    fn toggle_replacement_polish(&mut self) {
        self.set_replacement_polish(!self.replacement_polishing());
    }

    pub fn set_replacement_polish(&mut self, polish: bool) {
        if self.replacement_writing()
            || self.replacement.is_none()
            || self.replacement_polishing() == polish
            || (polish && !self.can_polish_replacement())
            || !self.begin_translation()
        {
            return;
        }
        let outgoing = self.completed_selection_variant();
        let direction = self.polish_language();
        let preview = self.replacement.as_mut().unwrap();
        let target = if polish {
            preview.translation_target = self
                .bubble
                .target_lang_manual
                .then(|| self.bubble.target_lang.clone());
            self.bubble.target_lang_manual = true;
            direction
        } else {
            self.bubble.target_lang_manual = preview.translation_target.is_some();
            preview
                .translation_target
                .take()
                .unwrap_or_else(|| self.settings.translation_target(&direction, ""))
        };
        preview.polish = polish;
        preview.direct = false;
        preview.bilingual = false;
        preview.tone = None;
        preview.texts.clear();
        preview.run_id = self.next_run_id;
        self.translate_text(
            self.bubble.source.clone(),
            self.bubble.source_lang.clone(),
            target,
            TranslationIntent::Submit,
            polish,
            true,
        );
        if let Some(preview) = self.replacement.as_mut() {
            preview.alternate = outgoing;
        }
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

    pub(crate) fn replacement_destination(&self) -> String {
        let Some(preview) = &self.replacement else {
            return String::new();
        };
        let target = preview.application.as_deref().unwrap_or("原窗口");
        let name = std::path::Path::new(target)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(target);
        let label = match name.to_ascii_lowercase().as_str() {
            "notepad" => "记事本",
            "code" => "VS Code",
            "winword" => "Word",
            "msedge" => "Edge",
            "chrome" => "Chrome",
            _ => name,
        };
        if self.replacement_read_only() {
            format!("{label} · 仅复制")
        } else if preview.policy == config::ReplacementPolicy::AlwaysPreview {
            format!("{label} · 总是预览")
        } else {
            format!("{label} · 原选区")
        }
    }

    pub fn replacement_issue(&self) -> Option<&str> {
        let preview = self.replacement.as_ref()?;
        if preview.writing {
            return Some("正在核对原选区…");
        }
        if let Some(issue) = preview.issue {
            return Some(issue);
        }
        let card = self.primary_card()?;
        if matches!(card.service, Service::Dictionary | Service::SavedResult) {
            return Some("仅有释义，请复制或启用翻译服务。");
        }
        let text = self.replacement_text()?;
        self.replacement_value_issue(text)
            .or_else(|| preview.texts.get(&card.service)?.issue.as_deref())
            .or_else(|| {
                (self.replacement_read_only()
                    && preview.policy != config::ReplacementPolicy::CopyOnly)
                    .then_some("选区只读或无法验证。")
            })
    }

    fn replacement_value_issue(&self, text: &str) -> Option<&'static str> {
        if self.clipboard_restoring || selection::has_backup() {
            return Some("请先处理剪贴板备份。");
        }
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
        None
    }

    pub fn can_replace(&self) -> bool {
        !self.local_only()
            && self.current_replacement().is_some_and(|r| {
                r.target.is_some() && r.policy != config::ReplacementPolicy::CopyOnly
            })
            && self.replacement_text().is_some()
            && self.replacement_issue().is_none()
    }

    pub fn replacement_read_only(&self) -> bool {
        self.replacement
            .as_ref()
            .is_some_and(|preview| preview.target.is_none() && !preview.writing)
    }

    pub fn replacement_copy_only(&self) -> bool {
        self.replacement_read_only()
            && self
                .replacement_text()
                .is_some_and(|text| !text.trim().is_empty() && !text.contains('\0'))
    }

    pub fn accept_replacement(&mut self) {
        if self.replacement_copy_only() {
            self.copy_replacement("confirm-replace");
        } else {
            self.confirm_replacement();
        }
    }

    pub(crate) fn copy_replacement(&mut self, button: &str) -> bool {
        let Some(text) = self.replacement_output_text() else {
            return false;
        };
        self.copy_text(&text, Some(button))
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
        let translation = self.replacement_output_text()?;
        self.clear_replacement_back_translation();
        let r = self.replacement.as_mut()?;
        // Consume the target before dispatch. A double click, retry or late
        // translation can never issue a second write against this snapshot.
        let target = r.target.take()?;
        r.writing = true;
        Some((target, translation, r.direct))
    }

    pub fn confirm_replacement(&mut self) {
        let Some((mut target, translation, direct)) = self.take_replacement_write() else {
            return;
        };
        let preview = if direct { 0 } else { platform::main_window() };
        if !direct && preview == 0 {
            self.finish_replacement(Err("无法确认预览窗口，请复制译文。"));
            return;
        }
        if preview != 0 && !target.accept_current_input() {
            self.finish_replacement(Err("输入状态已变化，请重新选中后重试。"));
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
        self.selection_cancel = None;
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

async fn back_translate(
    service: Service,
    mut request: Request,
    settings: &Settings,
    credentials: &Credentials,
) -> Result<String, String> {
    translate::validate_input(&request.text).map_err(|error| error.user_message())?;
    let mut output = String::new();
    for chunk in translate::split_text(&request.text) {
        let body = chunk.trim_start();
        output.push_str(&chunk[..chunk.len() - body.len()]);
        if body.is_empty() {
            continue;
        }
        request.text = body.trim_end().to_owned();
        let result = providers::translate(service, &request, settings, credentials, &|_, _| {})
            .await
            .map_err(|error| error.user_message())?;
        output.push_str(&result.text);
        output.push_str(&body[request.text.len()..]);
        if output.len() > translate::MAX_RESULT_BYTES {
            return Err("回译结果过长，请分段核对。".into());
        }
    }
    Ok(crate::ui::plain_text(&output))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview() -> GlosynApp {
        preview_for("See you soon", Some(Target::browser_for_test()))
    }

    fn preview_for(text: &str, target: Option<Target>) -> GlosynApp {
        preview_with_history(text, target, false)
    }

    fn preview_with_history(text: &str, target: Option<Target>, history: bool) -> GlosynApp {
        let mut app = GlosynApp::for_test();
        // The runtime is never polled. Drive provider completions deterministically.
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = history;
        app.settings.services.enabled = vec![Service::Google.name(), Service::YoudaoWeb.name()];
        app.preview_replacement(Captured {
            text: text.into(),
            target,
            warning: None,
        });
        app
    }

    #[test]
    fn badge_replacement_requires_the_original_text_and_a_live_source_on_completion() {
        let mut badge = BadgeSelection::new(0, Some("original".into()));
        assert!(badge.matches_text(" original "));
        assert!(!badge.matches_text("Original"));
        assert!(!badge.matches_text("changed"));
        badge.text = None;
        assert!(badge.matches_text("deferred"));

        let mut app = GlosynApp::for_test();
        app.settings.direct_replacement = true;
        let seq = app.next_capture_seq();
        app.badge_capture = Some(badge);
        app.handle_app_event(AppEvent::ReplacementCaptured {
            seq,
            intent: SelectionIntent::Replace,
            result: Ok(Captured {
                text: "deferred".into(),
                target: Some(Target::browser_for_test()),
                warning: None,
            }),
        });
        assert!(!app.replacing());
        assert!(app.take_replacement_write().is_none());
    }

    #[test]
    fn changed_paste_fallback_keeps_the_translation_copyable() {
        let mut app = preview_for("See you soon", Some(Target::paste_fallback_for_test()));
        complete(&mut app, Service::Google, "再见");
        assert!(app.replacement_uses_paste_fallback());
        assert_eq!(app.replacement_text(), Some("再见"));

        assert!(app.take_replacement_write().is_some());
        app.finish_replacement(Err("原窗口、选区或内容已变化，请复制译文。"));

        assert_eq!(app.replacement_text(), Some("再见"));
        assert!(app.replacement_copy_only());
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
    fn back_translation_uses_native_then_detected_then_reading_language() {
        let mut app = preview();
        app.settings.language_pair = Some(languages::LanguagePair {
            native: "ja".into(),
            foreign: "en".into(),
        });
        app.bubble.detected = "fr".into();
        app.bubble.target_lang = "en".into();
        assert_eq!(
            app.replacement_back_translation_target().as_deref(),
            Some("ja")
        );
        app.bubble.target_lang = "ja".into();
        assert_eq!(
            app.replacement_back_translation_target().as_deref(),
            Some("fr")
        );
        app.settings.language_pair = None;
        app.settings.target_language = "de".into();
        assert_eq!(
            app.replacement_back_translation_target().as_deref(),
            Some("fr")
        );
        app.bubble.detected.clear();
        assert_eq!(
            app.replacement_back_translation_target().as_deref(),
            Some("de")
        );
        app.bubble.target_lang = "de".into();
        assert!(app.replacement_back_translation_target().is_none());
    }

    #[test]
    fn back_translation_checks_edited_english_in_japanese() {
        use tokio::{io::AsyncWriteExt, net::TcpListener};

        let mut app = GlosynApp::for_test();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        app.settings.history_enabled = false;
        app.settings.language_pair = Some(languages::LanguagePair {
            native: "ja".into(),
            foreign: "en".into(),
        });
        app.settings.services.enabled.clear();
        let service = app.settings.services.add_custom_preset(
            "local",
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            "test-model",
        );
        app.runtime = Some(runtime);
        app.preview_replacement(Captured {
            text: "明日の朝は駅で会いましょう。".into(),
            target: Some(Target::browser_for_test()),
            warning: None,
        });
        assert_eq!(app.bubble.target_lang, "en");
        app.translation_handles.remove(&service).unwrap().abort();
        complete(&mut app, service, "Meet at the station tomorrow.");
        let edited = "Meet at the station tomorrow morning.";
        app.edit_replacement(app.replacement_key().unwrap(), edited.into());
        app.request_replacement_back_translation();
        let handle = app.back_translation_handle.take().unwrap();
        app.runtime.as_ref().unwrap().block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                let (mut socket, _, body) = crate::app::workflow_tests::receive_request(&listener).await;
                assert_eq!(body["messages"][1]["content"], edited);
                assert!(body["messages"][0]["content"].as_str().unwrap().contains("Japanese"));
                let response = concat!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                    r#"data: {"choices":[{"delta":{"content":"明朝、駅で会いましょう。"}}]}"#,
                    "\n\ndata: [DONE]\n\n",
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
                handle.await.unwrap();
            }).await.unwrap();
        });
        while let Ok(event) = app.event_rx.try_recv() {
            app.handle_app_event(event);
        }
        let check = app.replacement_back_translation().unwrap();
        assert!(!check.loading);
        assert_eq!(check.target_lang, "ja");
        assert_eq!(check.text, "明朝、駅で会いましょう。");
        assert_eq!(app.replacement_text(), Some(edited));
        assert!(app.can_replace());
    }

    #[test]
    fn replacement_tone_respects_prepared_source_and_disabled_service() {
        use tokio::net::TcpListener;

        let mut app = GlosynApp::for_test();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        app.settings.history_enabled = false;
        app.settings.identifier.strip_markdown = true;
        app.settings.services.enabled.clear();
        let service = app.settings.services.add_custom_preset(
            "local",
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            "test-model",
        );
        app.runtime = Some(runtime);
        app.preview_replacement(Captured {
            text: "[See you soon](https://private.invalid/token)".into(),
            target: Some(Target::browser_for_test()),
            warning: None,
        });
        app.translation_handles.remove(&service).unwrap().abort();
        complete(&mut app, service, "回头见");
        assert_eq!(
            app.active_run.as_ref().unwrap().request.text,
            "See you soon"
        );
        let (_, _result) = app.toggle_replacement_tone("friendly-chat").unwrap();
        app.runtime.as_ref().unwrap().block_on(async {
            let (_, _, body) = tokio::time::timeout(
                Duration::from_secs(5),
                crate::app::workflow_tests::receive_request(&listener),
            )
            .await
            .unwrap();
            let messages = body["messages"].to_string();
            assert!(messages.contains("See you soon"));
            assert!(!messages.contains("private.invalid"), "{messages}");
        });
        app.toggle_replacement_tone("friendly-chat");
        app.settings.services.enabled.clear();
        assert!(!app.can_tone_replacement());
        app.request_replacement_back_translation();
        assert!(app.back_translation_handle.is_none());
    }

    #[test]
    fn back_translation_collapses_without_resending_and_failed_check_leaves_candidate() {
        let mut app = preview();
        app.bubble.detected = "en".into();
        complete(&mut app, Service::Google, "再见");
        app.toggle_back_translation();
        let request = app.replacement_back_translation().unwrap().request_id;
        app.toggle_back_translation();
        assert!(!app.replacement_back_translation().unwrap().expanded);
        app.finish_back_translation(request, Err("回译失败".into()));
        app.toggle_back_translation();
        let check = app.replacement_back_translation().unwrap();
        assert_eq!(check.request_id, request);
        assert!(check.expanded && check.error.is_some());
        assert_eq!(app.replacement_text(), Some("再见"));
        app.settings
            .services
            .enabled
            .push(Service::IndexTranslate.name());
        let (_, _result) = app.toggle_replacement_tone("friendly-chat").unwrap();
        assert!(app.replacement_back_translation().is_none());
    }

    #[test]
    fn back_translation_is_cancelled_on_edit_switch_retry_and_close() {
        let mut app = preview();
        app.bubble.detected = "en".into();
        complete(&mut app, Service::Google, "再见");
        app.request_replacement_back_translation();
        let old = app.replacement_back_translation().unwrap().request_id;
        app.edit_replacement(app.replacement_key().unwrap(), "回见".into());
        assert!(app.back_translation_handle.is_none());
        app.handle_app_event(AppEvent::BackTranslation {
            seq: app.capture_seq,
            request_id: old,
            result: Ok("Goodbye".into()),
        });
        assert!(app.replacement_back_translation().is_none());
        app.request_replacement_back_translation();
        app.dispatch_deferred_services();
        complete(&mut app, Service::YoudaoWeb, "回见");
        assert!(app.replacement_back_translation().is_some());
        app.choose_primary(Service::YoudaoWeb);
        assert!(app.back_translation_handle.is_none());
        assert!(app.replacement_back_translation().is_none());
        app.request_replacement_back_translation();
        app.retry_card(Service::YoudaoWeb);
        assert!(app.back_translation_handle.is_none());
        app.request_replacement_back_translation();
        assert!(app.back_translation_handle.is_some());
        app.submit();
        assert!(app.back_translation_handle.is_none());
        complete(&mut app, Service::YoudaoWeb, "再见");
        app.bubble.detected = "en".into();
        app.request_replacement_back_translation();
        assert!(app.back_translation_handle.is_some());
        app.set_target_language("fr");
        assert!(app.back_translation_handle.is_none());
        assert!(app.replacement_back_translation().is_none());
        complete(&mut app, Service::Google, "À bientôt");
        app.request_replacement_back_translation();
        assert!(app.back_translation_handle.is_some());
        app.close_panel();
        assert!(app.back_translation_handle.is_none());
        assert!(!app.replacing());
    }

    #[test]
    fn polish_and_write_hide_back_translation() {
        let mut app = preview();
        app.bubble.detected = "en".into();
        complete(&mut app, Service::Google, "再见");
        app.request_replacement_back_translation();
        assert!(app.take_replacement_write().is_some());
        app.request_replacement_back_translation();
        assert!(app.back_translation_handle.is_none());

        let mut app = preview();
        app.settings
            .services
            .enabled
            .push(Service::IndexTranslate.name());
        app.toggle_replacement_polish();
        complete(&mut app, Service::IndexTranslate, "See you later");
        assert!(app.replacement_polishing());
        assert!(app.replacement_back_translation_target().is_none());
        app.request_replacement_back_translation();
        assert!(app.back_translation_handle.is_none());
    }

    #[test]
    fn back_translation_ignores_stale_request_and_capture_ids() {
        let mut app = preview();
        app.bubble.detected = "en".into();
        complete(&mut app, Service::Google, "再见");
        app.request_replacement_back_translation();
        let old = app.replacement_back_translation().unwrap().request_id;
        app.request_replacement_back_translation();
        let current = app.replacement_back_translation().unwrap().request_id;
        for (seq, request_id) in [(app.capture_seq, old), (app.capture_seq + 1, current)] {
            app.handle_app_event(AppEvent::BackTranslation {
                seq,
                request_id,
                result: Ok("old".into()),
            });
            assert!(app.replacement_back_translation().unwrap().loading);
            assert!(app.back_translation_handle.is_some());
        }
        app.handle_app_event(AppEvent::BackTranslation {
            seq: app.capture_seq,
            request_id: current,
            result: Err("timeout".into()),
        });
        let check = app.replacement_back_translation().unwrap();
        assert!(!check.loading);
        assert_eq!(check.error.as_deref(), Some("timeout"));
        assert!(app.back_translation_handle.is_none());
    }

    #[test]
    fn mixed_replacement_never_offers_an_echo_as_the_translation() {
        config::isolate_data_dir();
        let mut app = preview_with_history("i need 爱你", None, true);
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
    fn toolbar_direct_requires_explicit_intent_clear_language_pair_and_verified_editor() {
        let source = "こんにちは、今日もよろしくお願いします。";
        for (intent, text, target, enabled, pair, direct) in [
            (
                SelectionIntent::Translate,
                source,
                Some(Target::edit_for_test()),
                true,
                true,
                false,
            ),
            (
                SelectionIntent::Replace,
                source,
                Some(Target::edit_for_test()),
                false,
                true,
                false,
            ),
            (
                SelectionIntent::Replace,
                source,
                Some(Target::edit_for_test()),
                true,
                false,
                false,
            ),
            (
                SelectionIntent::Replace,
                "hello",
                Some(Target::edit_for_test()),
                true,
                true,
                false,
            ),
            (
                SelectionIntent::Replace,
                source,
                Some(Target::browser_for_test()),
                true,
                true,
                true,
            ),
            (
                SelectionIntent::Replace,
                source,
                Some(Target::paste_fallback_for_test()),
                true,
                true,
                false,
            ),
            (SelectionIntent::Replace, source, None, true, true, false),
            (
                SelectionIntent::Replace,
                source,
                Some(Target::edit_for_test()),
                true,
                true,
                true,
            ),
        ] {
            let mut app = GlosynApp::for_test();
            app.runtime = Some(
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap(),
            );
            app.settings.history_enabled = false;
            app.settings.app_scene_presets = false;
            app.settings.direct_replacement = enabled;
            app.settings.services.enabled = vec![Service::IndexTranslate.name()];
            app.settings.language_pair = pair.then(|| languages::LanguagePair {
                native: "ja".into(),
                foreign: "fr".into(),
            });
            let read_only = target.is_none();
            app.preview_selection(
                Captured {
                    text: text.into(),
                    target,
                    warning: None,
                },
                intent,
            );
            assert_eq!(app.mode == Mode::Hidden, direct);
            assert_eq!(app.replacement_read_only(), read_only);
            assert_eq!(app.settings.direct_replacement, enabled);
            complete(&mut app, Service::IndexTranslate, "Bonjour à tous.");
            assert_eq!(
                app.take_replacement_write().map(|(_, _, direct)| direct),
                (!read_only).then_some(direct)
            );
            assert!(app.take_replacement_write().is_none());
        }
    }

    #[test]
    fn toolbar_scene_constraints_survive_style_changes_and_session_dismissal() {
        let Some(_clipboard) = selection::isolated_clipboard() else {
            return;
        };
        let window = platform::create_tray_popup_host();
        let exe = platform::process_executable_name(window).unwrap();
        for policy in [
            config::ReplacementPolicy::CopyOnly,
            config::ReplacementPolicy::AlwaysPreview,
        ] {
            let mut app = GlosynApp::for_test();
            app.runtime = Some(
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap(),
            );
            app.settings.history_enabled = false;
            app.settings.direct_replacement = true;
            app.settings.services.enabled = vec![Service::IndexTranslate.name()];
            app.settings.language_pair = Some(languages::LanguagePair {
                native: "ja".into(),
                foreign: "fr".into(),
            });
            app.settings.app_scene_rules = vec![config::AppSceneRule {
                app_pattern: exe.clone(),
                label: "IDE".into(),
                llm_profile: "technical".into(),
                target_language: "de".into(),
                replacement_policy: policy,
                ..Default::default()
            }];
            let original = app.settings.clone();
            app.previous_foreground = window;
            app.preview_selection(
                Captured {
                    text: "こんにちは、今日もよろしくお願いします。".into(),
                    target: Some(Target::edit_for_test()),
                    warning: None,
                },
                SelectionIntent::Replace,
            );
            assert_eq!(app.bubble.target_lang, "fr");
            assert_eq!(app.active_scene_label().as_deref(), Some("IDE · 技术"));
            assert_eq!(app.mode, Mode::Minimal);
            let copy_only = policy == config::ReplacementPolicy::CopyOnly;
            let label = if copy_only {
                "仅复制"
            } else {
                "总是预览"
            };
            assert!(app.replacement_destination().contains(label));
            complete(&mut app, Service::IndexTranslate, "Bonjour à tous.");
            app.set_temp_llm_profile("academic");
            assert_eq!(app.replacement_copy_only(), copy_only);
            app.clear_active_scene();
            assert!(app.bubble.active_scene.is_none());
            assert!(app.replacement_destination().contains(label));
            assert_eq!(app.settings, original);
            assert_eq!(
                app.take_replacement_write().map(|(_, _, direct)| direct),
                (!copy_only).then_some(false)
            );
        }
        platform::destroy_window(window);
    }

    #[test]
    fn toolbar_read_only_copy_keeps_the_previous_candidate_on_failure() {
        let Some(mut clipboard) = selection::isolated_clipboard() else {
            return;
        };
        let mut app = preview_for("See you soon", None);
        complete(&mut app, Service::Google, "再见");
        let key = app.replacement_key().unwrap();
        app.toggle_replacement_bilingual();
        let copied =
            selection::with_busy_clipboard(|| app.copy_replacement_edit(key, "回头见".into()));
        assert!(!copied);
        assert_eq!(app.replacement_text(), Some("再见"));
        assert!(!app.copy_feedback_active("confirm-replace"));
        assert!(app.copy_replacement_edit(key, "回头见".into()));
        assert_eq!(
            clipboard.get_text().unwrap().replace("\r\n", "\n"),
            "回头见\n\nSee you soon"
        );
        assert_eq!(app.replacement_text(), Some("回头见"));
        assert!(app.copy_feedback_active("confirm-replace"));
        assert!(app.take_replacement_write().is_none());
    }

    #[test]
    fn toolbar_edit_rechecks_format_and_never_dispatches_a_stale_candidate() {
        let mut app = preview_for(
            "Read [this](https://example.test/a)",
            Some(Target::edit_for_test()),
        );
        complete(
            &mut app,
            Service::Google,
            "阅读[这里](https://example.test/a)",
        );
        let key = app.replacement_key().unwrap();
        let changed = "阅读[此处](https://example.test/b)";
        assert!(app.replacement_edit_issue(key, changed).is_some());
        assert!(app.edit_replacement(key, changed.into()));
        assert!(app.take_replacement_write().is_none());
        let corrected = "阅读[此处](https://example.test/a)";
        assert!(app.replacement_edit_issue(key, corrected).is_none());
        assert!(app.edit_replacement(key, corrected.into()));
        assert!(!app.replacement_writing());
        let (_, value, direct) = app.take_replacement_write().unwrap();
        assert_eq!(value, corrected);
        assert!(!direct);
        assert!(!app.edit_replacement(key, "late".into()));
        assert!(app.take_replacement_write().is_none());
    }

    #[test]
    fn ordinary_selection_keeps_its_write_target_for_a_safe_translation() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.minimal_translation = false;
        app.settings.services.enabled = vec![Service::Google.name()];
        let source = "hello";
        app.handle_app_event(AppEvent::Selection {
            seq: app.capture_seq,
            result: Ok(selection::CaptureResult {
                text: source.into(),
                warning: None,
            }),
            target: Some(Target::edit_for_test()),
        });

        assert!(!app.replacing());
        assert_eq!(app.active_run.as_ref().unwrap().source, source);
        let run_id = app.active_run.as_ref().unwrap().id;
        assert!(
            app.selection_replacement_candidate(Service::Google, run_id)
                .is_none()
        );
        assert!(!app.can_replace_selection_candidate(Service::Google, run_id, "hello"));
        complete(&mut app, Service::Google, "你好");
        assert_eq!(
            app.selection_replacement_candidate(Service::Google, run_id)
                .as_deref(),
            Some("你好"),
        );
        assert!(app.can_replace_selection_candidate(Service::Google, run_id, "你好"));
        assert!(!app.can_replace_selection_candidate(Service::Google, run_id, "再见"));
        assert_eq!(
            app.selection_replacement_candidate(Service::Dictionary, run_id),
            None
        );
        assert_eq!(
            app.selection_replacement_candidate(Service::Google, run_id.wrapping_sub(1)),
            None,
        );
        let scene = |policy| crate::translate::scene::AppScene {
            app_name: "test.exe".into(),
            label: "Test".into(),
            llm_profile: None,
            target_language: None,
            strip_code_comments: None,
            flatten_newlines: None,
            replacement_policy: policy,
            is_custom: true,
        };
        app.settings.app_scene_presets = true;
        app.bubble.active_scene = Some(scene(config::ReplacementPolicy::CopyOnly));
        assert_eq!(
            app.selection_replacement_candidate(Service::Google, run_id),
            None
        );
        assert!(!app.can_replace_selection_candidate(Service::Google, run_id, "你好"));
        app.bubble.active_scene = Some(scene(config::ReplacementPolicy::AlwaysPreview));
        assert_eq!(
            app.selection_replacement_candidate(Service::Google, run_id)
                .as_deref(),
            Some("你好")
        );
        app.bubble.active_scene = None;
        app.replace_selection_candidate(Service::Google, run_id, "错误".into());
        assert!(app.can_replace_selection_candidate(Service::Google, run_id, "你好"));
        app.replace_selection_candidate(Service::Google, run_id, "你好".into());
        assert!(!app.can_replace_selection_candidate(Service::Google, run_id, "你好"));
    }

    #[test]
    fn toolbar_polish_starts_in_source_language_and_waits_for_adoption() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.direct_replacement = true;
        app.settings.services.enabled = vec![Service::IndexTranslate.name()];
        app.settings.language_pair = Some(languages::LanguagePair {
            native: "ja".into(),
            foreign: "fr".into(),
        });
        app.bubble.detected = "en".into();
        let first = app.next_run_id;
        app.preview_selection(
            Captured {
                text: "こんにちは、今日もよろしくお願いします。".into(),
                target: Some(Target::edit_for_test()),
                warning: None,
            },
            SelectionIntent::Polish,
        );
        assert_eq!(app.mode, Mode::Minimal);
        assert_eq!(app.active_run.as_ref().unwrap().id, first);
        assert!(app.active_run.as_ref().unwrap().request.polish);
        assert_eq!(app.bubble.target_lang, "ja");
        complete(
            &mut app,
            Service::IndexTranslate,
            "本日もよろしくお願いいたします。",
        );
        app.poll_replacement();
        assert!(!app.replacement_writing());
        assert!(app.can_replace());
        let (_, value, direct) = app.take_replacement_write().unwrap();
        assert_eq!(value, "本日もよろしくお願いいたします。");
        assert!(!direct && app.take_replacement_write().is_none());
    }

    #[test]
    fn toolbar_switch_reuses_completed_edits_and_ignores_stale_results_without_history() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.services.enabled = vec![Service::IndexTranslate.name()];
        app.settings.language_pair = Some(languages::LanguagePair {
            native: "fr".into(),
            foreign: "ja".into(),
        });
        app.settings.direct_replacement = true;
        let service = Service::IndexTranslate;
        app.preview_selection(
            Captured {
                text: "こんにちは".into(),
                target: Some(Target::edit_for_test()),
                warning: None,
            },
            SelectionIntent::Translate,
        );
        assert_eq!(app.mode, Mode::Minimal);
        assert_eq!(app.bubble.target_lang, "fr");
        complete(&mut app, service, "Bonjour");
        let key = app.replacement_key().unwrap();
        app.edit_replacement(key, "Bonjour !".into());
        app.toggle_replacement_bilingual();
        app.toggle_replacement_polish();
        assert!(!app.replacement_bilingual());
        assert_eq!(app.bubble.target_lang, "ja");
        let polishing = app.active_run.as_ref().unwrap().id;
        app.toggle_replacement_polish();
        app.handle_run_event(RunEvent::Done {
            run_id: polishing,
            service,
            result: Box::new(translate::ProviderResult {
                text: "late".into(),
                ..Default::default()
            }),
        });
        assert_eq!(app.replacement_text(), Some("Bonjour !"));
        assert_eq!(app.primary_card().unwrap().text, "Bonjour");
        assert!(!app.translation_handles.contains_key(&service));
        assert_ne!(app.replacement_key(), Some(key));
        app.toggle_replacement_polish();
        complete(&mut app, service, "こんにちは！");
        app.toggle_replacement_polish();
        assert_eq!(app.replacement_text(), Some("Bonjour !"));
        app.toggle_replacement_polish();
        assert_eq!(app.replacement_text(), Some("こんにちは！"));
        assert!(app.translation_cache.is_empty());
        assert!(!app.replacement_writing());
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
    fn slash_polish_keeps_detected_non_latin_language() {
        for (text, language) in [
            ("هذا نص عربي يحتاج إلى تحرير", "ar"),
            ("กรุณาปรับปรุงข้อความนี้ให้อ่านง่ายขึ้น", "th"),
            ("זה טקסט בעברית שצריך עריכה", "he"),
            ("Αυτό το ελληνικό κείμενο χρειάζεται βελτίωση.", "el"),
            ("この文章を自然な表現にしてください。", "ja"),
            ("이 문장을 자연스럽게 다듬어 주세요.", "ko"),
            ("Этот русский текст нужно отредактировать.", "ru"),
            ("请把这句话润色得更加自然。", "zh-HANS"),
        ] {
            for pair in [
                None,
                Some(languages::LanguagePair {
                    native: "zh-HANS".into(),
                    foreign: "en".into(),
                }),
            ] {
                let mut app = GlosynApp::for_test();
                app.runtime = Some(
                    tokio::runtime::Builder::new_current_thread()
                        .build()
                        .unwrap(),
                );
                app.settings.history_enabled = false;
                app.settings.language_pair = pair;
                app.settings.services.enabled = vec![Service::IndexTranslate.name()];
                app.on_source_edited(format!("/polish {text}"));

                app.submit();

                assert_eq!(app.bubble.source, text);
                let request = &app.active_run.as_ref().unwrap().request;
                assert!(request.polish);
                assert_eq!(request.text, text);
                assert_eq!(request.target_lang, language, "source: {text}");
                assert_eq!(app.bubble.target_lang, language);
            }
        }
    }

    #[test]
    fn slash_polish_uses_the_language_pair_source_for_unknown_mixed_text() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.language_pair = Some(languages::LanguagePair {
            native: "zh-HANS".into(),
            foreign: "en".into(),
        });
        app.settings.services.enabled = vec![Service::IndexTranslate.name()];
        app.on_source_edited("/polish i need 爱你".into());

        app.submit();

        assert_eq!(app.bubble.source, "i need 爱你");
        assert_eq!(app.bubble.target_lang, "en");
        let request = &app.active_run.as_ref().unwrap().request;
        assert!(request.polish);
        assert_eq!(request.target_lang, "en");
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
    fn replacement_format_guard_stops_direct_write_and_rechecks_edits() {
        let mut app = preview_for(
            "Send {name} the invoice for ${amount} by 2026-12-27.",
            Some(Target::browser_for_test()),
        );
        app.replacement.as_mut().unwrap().direct = true;
        app.set_mode(Mode::Hidden);
        complete(
            &mut app,
            Service::Google,
            "请于 2026-12-27 前发送 ${amount} 的发票。",
        );
        assert!(app.take_replacement_write().is_none());
        app.poll_replacement();
        assert_eq!(app.mode, Mode::Minimal);
        assert!(app.replacement_issue().unwrap().contains("{name}"));
        assert!(app.replacement_output_text().unwrap().contains("${amount}"));
        let key = app.replacement_key().unwrap();
        app.edit_replacement(
            key,
            "请于 2026-11-27 前将 ${amount} 的发票发送给 {name}。".into(),
        );
        assert!(!app.can_replace());
        assert!(app.replacement_issue().unwrap().contains("数字"));
        let corrected = "请于 2026-12-27 前将 ${amount} 的发票发送给 {name}。";
        app.edit_replacement(key, corrected.into());
        assert!(app.can_replace());
        let (_, text, direct) = app.take_replacement_write().unwrap();
        assert!(!direct);
        assert_eq!(text, corrected);
        assert!(app.take_replacement_write().is_none());
    }

    #[test]
    fn numbered_copy_uses_the_protected_edited_candidate_without_writing_back() {
        let Some(mut clipboard) = selection::isolated_clipboard() else {
            return;
        };
        let mut app = preview_for("Read [docs](https://example.org).", None);
        complete(
            &mut app,
            Service::Google,
            "阅读[文档](https://example.org)。",
        );
        let edited = "查看[文档](https://example.org)。";
        app.edit_replacement(app.replacement_key().unwrap(), edited.into());
        assert_eq!(crate::ui::user_hotkey(&mut app, "Ctrl+1"), Some(true));
        assert_eq!(clipboard.get_text().unwrap(), edited);
        assert!(app.replacement_copy_only() && !app.replacement_writing());
        assert!(app.copy_feedback_active("confirm-replace"));
        assert!(app.copy_notice.is_none());
    }

    #[test]
    fn replacement_keeps_protected_markdown_and_rechecks_tone_and_bilingual() {
        let mut app = preview_for(
            "Read [docs](https://example.org) and run `make`.",
            Some(Target::browser_for_test()),
        );
        let translated = "阅读[文档](https://example.org) 并运行 `make`。";
        complete(&mut app, Service::Google, translated);
        assert_eq!(app.replacement_output_text().as_deref(), Some(translated));
        assert!(app.can_replace());
        app.settings
            .services
            .enabled
            .push(Service::IndexTranslate.name());
        let (request_id, _result) = app.toggle_replacement_tone("friendly-chat").unwrap();
        app.finish_replacement_tone(request_id, Ok("看文档，执行 make。".into()));
        assert!(!app.can_replace());
        app.toggle_replacement_bilingual();
        assert!(
            app.replacement_output_text()
                .unwrap()
                .contains("https://example.org")
        );
        assert!(app.take_replacement_write().is_none());
        app.toggle_replacement_tone("friendly-chat");
        assert!(app.can_replace());
    }

    #[test]
    fn multiline_links_guard_real_direct_and_preview_dispatch() {
        for direct in [true, false] {
            let valid = "请先阅读[用户指南](guide.md)。";
            for (link, preserved) in [
                ("[user\nguide](guide.md)", valid),
                ("[user\r\nguide](guide.md)", valid),
                ("[user guide](\n  guide.md)", valid),
                ("[user guide](guide.md\n  \"Using the app\")", valid),
                ("![user\nguide](guide.png)", "请先查看![指南](guide.png)。"),
            ] {
                let source = format!(
                    "Please read the {link} before you start using this software for the first time."
                );
                for (translated, allowed) in [
                    ("首次使用本软件前，请先阅读用户指南。", false),
                    ("请先阅读[用户\n指南](other.md)。", false),
                    (preserved, true),
                ] {
                    let mut app = GlosynApp::for_test();
                    app.runtime = Some(
                        tokio::runtime::Builder::new_current_thread()
                            .build()
                            .unwrap(),
                    );
                    app.settings.history_enabled = false;
                    app.settings.services.enabled = vec![Service::Google.name()];
                    app.settings.language_pair = Some(languages::LanguagePair {
                        native: "zh-HANS".into(),
                        foreign: "en".into(),
                    });
                    app.settings.direct_replacement = direct;
                    app.preview_replacement(Captured {
                        text: source.clone(),
                        target: Some(Target::edit_for_test()),
                        warning: None,
                    });
                    assert_eq!(app.bubble.detected, "en");
                    assert_eq!(app.replacement.as_ref().unwrap().direct, direct, "{link:?}");
                    complete(&mut app, Service::Google, translated);
                    if allowed {
                        let (_, output, automatic) = app.take_replacement_write().unwrap();
                        assert_eq!(output, translated);
                        assert_eq!(automatic, direct);
                    } else {
                        assert!(
                            app.take_replacement_write().is_none(),
                            "{direct}: {link:?} -> {translated:?}"
                        );
                        assert!(!app.can_replace());
                        assert!(app.replacement_issue().unwrap().contains("链接"));
                        app.poll_replacement();
                        assert!(app.take_replacement_write().is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn multiline_links_block_incomplete_or_changed_angle_destinations() {
        for (source, translated) in [
            ("Read [guide](<../a)b.md>)", "阅读[手册](<../a)c.md>)"),
            ("Read [guide](<../a)b.md>)", "阅读手册"),
            ("Read [guide](<../a)b.md>)", "阅读[手册](<../a)b.md)"),
            ("Read [guide](\n  <unfinished.md)", "阅读手册"),
        ] {
            let mut app = preview_for(source, Some(Target::edit_for_test()));
            complete(&mut app, Service::Google, translated);
            assert!(
                app.take_replacement_write().is_none(),
                "{source} -> {translated}"
            );
            assert!(app.replacement_issue().unwrap().contains("链接"));
        }
    }

    #[test]
    fn multiline_links_recheck_full_destinations_in_edits_tone_and_bilingual() {
        let source = "Read [guide](<../a)b.md>) and ![user\nphoto](img.png).";
        let valid = "查看![照片](img.png)和[用户\n指南](<../a)b.md>)。";
        let changed = "查看![照片](img.png)和[指南](<../a)c.md>)。";
        let mut app = preview_for(source, Some(Target::edit_for_test()));
        complete(&mut app, Service::Google, changed);
        assert!(app.take_replacement_write().is_none());
        let key = app.replacement_key().unwrap();
        app.edit_replacement(key, valid.into());
        assert!(app.can_replace());
        app.edit_replacement(key, "请查看[指南](<../a)b.md>)。".into());
        assert!(app.take_replacement_write().is_none());
        app.edit_replacement(key, valid.into());
        app.settings
            .services
            .enabled
            .push(Service::IndexTranslate.name());
        let (request, _receiver) = app.toggle_replacement_tone("friendly-chat").unwrap();
        app.finish_replacement_tone(request, Ok(changed.into()));
        assert!(app.take_replacement_write().is_none());
        app.toggle_replacement_bilingual();
        assert!(app.take_replacement_write().is_none());
        app.toggle_replacement_tone("friendly-chat");
        let (request, _receiver) = app.toggle_replacement_tone("friendly-chat").unwrap();
        let polished = "请阅读[手册](<../a)b.md>)和查看![图片](\n  img.png)。";
        app.finish_replacement_tone(request, Ok(polished.into()));
        let (_, output, direct) = app.take_replacement_write().unwrap();
        assert!(!direct);
        assert_eq!(output, format!("{polished}\n\n{source}"));
    }

    #[test]
    fn replacement_preserves_markdown_destinations_in_direct_and_preview_modes() {
        for (source, translated) in [
            (
                "Write to [support](mailto:help@example.org)",
                "联系[客服](mailto:help@example.org)",
            ),
            (
                "Read **[manual](../guide.md)**",
                "阅读**[手册](../guide.md)**",
            ),
            (
                "Read [part](#notes) with [fig](../img_(small).png)",
                "阅读[部分](#notes)和[图](../img_(small).png)",
            ),
        ] {
            for direct in [false, true] {
                let mut app = preview_for(source, Some(Target::browser_for_test()));
                app.replacement.as_mut().unwrap().direct = direct;
                if direct {
                    app.set_mode(Mode::Hidden);
                }
                complete(&mut app, Service::Google, translated);
                let (_, output, dispatched_direct) = app.take_replacement_write().unwrap();
                assert_eq!(output, translated);
                assert_eq!(dispatched_direct, direct);
            }
        }
    }

    #[test]
    fn replacement_rejects_missing_or_changed_markdown_destinations_after_edits_and_tone() {
        let original = "Read **[manual](../guide.md)**";
        for invalid in ["阅读手册", "阅读**[手册](../other.md)**"] {
            let mut app = preview_for(original, Some(Target::browser_for_test()));
            app.replacement.as_mut().unwrap().direct = true;
            app.set_mode(Mode::Hidden);
            complete(&mut app, Service::Google, invalid);
            assert!(app.take_replacement_write().is_none());
            app.poll_replacement();
            assert!(app.replacement_issue().unwrap().contains("链接"));
            let key = app.replacement_key().unwrap();
            let corrected = "阅读[手册](../guide.md)";
            app.edit_replacement(key, corrected.into());
            assert!(app.can_replace());
            app.edit_replacement(key, invalid.into());
            assert!(!app.can_replace());
            app.edit_replacement(key, corrected.into());
            app.settings
                .services
                .enabled
                .push(Service::IndexTranslate.name());
            let (request, _receiver) = app.toggle_replacement_tone("friendly-chat").unwrap();
            app.finish_replacement_tone(request, Ok(invalid.into()));
            app.toggle_replacement_bilingual();
            assert!(app.take_replacement_write().is_none());
            app.toggle_replacement_tone("friendly-chat");
            let (_, output, direct) = app.take_replacement_write().unwrap();
            assert!(!direct);
            assert_eq!(output, format!("{corrected}\n\n{original}"));
        }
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
    fn local_session_does_not_drop_a_preview_or_write_in_progress() {
        let mut app = preview();
        complete(&mut app, Service::Google, "再见");
        app.set_local_session(Some(uuid::Uuid::new_v4()));
        assert!(!app.local_only());
        assert!(app.can_replace());
        let (_, text, _) = app.take_replacement_write().unwrap();
        assert_eq!(text, "再见");
        app.set_local_session(Some(uuid::Uuid::new_v4()));
        assert!(!app.local_only());
        assert!(app.replacement_writing());
        app.selection_cancel = Some(selection::CaptureCancellation::default());
        app.finish_replacement(Err("只读"));
        assert!(app.selection_cancel.is_none());
        assert!(app.badge_blocked());
        assert_eq!(app.replacement_output_text().as_deref(), Some("再见"));
        app.close_panel();
        assert!(!app.badge_blocked());
        app.set_local_session(Some(uuid::Uuid::new_v4()));
        assert!(app.local_only());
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

    #[test]
    fn tone_presets_are_preview_only_guarded_and_disabled_without_polish_service() {
        let mut app = preview();
        app.bubble.detected = "en".into();
        complete(&mut app, Service::Google, "你好");
        assert_eq!(
            GlosynApp::replacement_tone_options().map(|(_, label)| label),
            ["商务邮件", "友好聊天", "GitHub Issue", "简洁回复"]
        );
        assert!(!app.can_tone_replacement());
        assert!(app.replacement_tone_service_label().is_none());
        assert!(app.toggle_replacement_tone("concise-reply").is_none());
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|n| n.error && n.text.contains("支持润色"))
        );
        assert!(app.replacement_toning().is_none());
        assert_eq!(app.replacement_text(), Some("你好"));

        app.settings
            .services
            .enabled
            .push(Service::IndexTranslate.name());
        assert!(app.can_tone_replacement());
        assert!(app.replacement_tone_service_label().is_some());
        for slug in [
            "business-email",
            "friendly-chat",
            "github-issue",
            "concise-reply",
        ] {
            let (_, _rx) = app.toggle_replacement_tone(slug).unwrap();
            assert_eq!(app.replacement_toning(), Some(slug));
            app.edit_replacement(app.replacement_key().unwrap(), "你好".into());
        }

        let (request_id, _rx) = app.toggle_replacement_tone("business-email").unwrap();
        assert!(app.replacement_tone_pending());
        assert_eq!(app.replacement_text(), Some("你好"));
        app.finish_replacement_tone(request_id + 1, Ok("过期语气".into()));
        assert!(app.replacement_tone_pending());
        assert_eq!(app.replacement_text(), Some("你好"));
        app.finish_replacement_tone(request_id, Ok("您好，请查收。".into()));
        assert!(!app.replacement_tone_pending());
        assert_eq!(app.replacement_toning(), Some("business-email"));
        assert_eq!(app.replacement_text(), Some("您好，请查收。"));
        assert_eq!(app.primary_card().unwrap().text, "你好");
        assert_eq!(app.bubble.source, "See you soon");

        let (next_id, _rx) = app.toggle_replacement_tone("friendly-chat").unwrap();
        assert_ne!(next_id, request_id);
        app.finish_replacement_tone(next_id, Ok("嗨！".into()));
        assert_eq!(app.replacement_text(), Some("嗨！"));
        app.toggle_replacement_tone("friendly-chat");
        assert!(app.replacement_toning().is_none());
        assert_eq!(app.replacement_text(), Some("你好"));

        let (old_id, _rx) = app.toggle_replacement_tone("concise-reply").unwrap();
        app.edit_replacement(app.replacement_key().unwrap(), "手动修改".into());
        app.finish_replacement_tone(old_id, Ok("迟到语气".into()));
        assert_eq!(app.replacement_text(), Some("手动修改"));
        assert!(app.replacement_toning().is_none());

        let (error_id, _rx) = app.toggle_replacement_tone("github-issue").unwrap();
        app.finish_replacement_tone(error_id, Err("timeout".into()));
        assert!(!app.replacement_tone_pending());
        assert_eq!(app.replacement_tone_error().as_deref(), Some("timeout"));
        assert_eq!(app.replacement_text(), Some("手动修改"));

        let (lang_id, _rx) = app.toggle_replacement_tone("business-email").unwrap();
        app.bubble.target_lang = "ja".into();
        app.finish_replacement_tone(lang_id, Ok("语言切换后迟到".into()));
        assert!(app.replacement_toning().is_none());
        assert!(app.replacement.as_ref().unwrap().tone.is_none());
        assert_ne!(app.replacement_text(), Some("语言切换后迟到"));
    }

    #[test]
    fn bilingual_write_back_is_opt_in_and_keeps_the_protected_write_path() {
        let mut app = preview();
        complete(&mut app, Service::Google, "再见");
        assert!(!app.replacement_bilingual());
        assert!(app.can_toggle_replacement_bilingual());
        assert_eq!(app.replacement_output_text().as_deref(), Some("再见"));
        app.toggle_replacement_bilingual();
        assert!(app.replacement_bilingual());
        assert_eq!(app.replacement_text(), Some("再见"));
        assert_eq!(
            app.replacement_output_text().as_deref(),
            Some("再见\n\nSee you soon")
        );
        assert_eq!(app.primary_card().unwrap().text, "再见");

        let (_, text, direct) = app.take_replacement_write().unwrap();
        assert_eq!(text, "再见\n\nSee you soon");
        assert!(!direct);
        assert!(app.take_replacement_write().is_none());

        let mut blurred = preview();
        complete(&mut blurred, Service::Google, "再见");
        blurred.toggle_replacement_bilingual();
        blurred.blur_replacement();
        assert!(blurred.replacement_copy_only());
        assert!(!blurred.can_replace());
        assert!(blurred.take_replacement_write().is_none());
        assert_eq!(
            blurred.replacement_output_text().as_deref(),
            Some("再见\n\nSee you soon")
        );

        let mut direct = preview();
        complete(&mut direct, Service::Google, "**再见**");
        direct.replacement.as_mut().unwrap().direct = true;
        assert!(!direct.can_toggle_replacement_bilingual());
        direct.toggle_replacement_bilingual();
        assert!(!direct.replacement_bilingual());
        assert_eq!(direct.replacement_output_text().as_deref(), Some("再见"));
        let (_, text, is_direct) = direct.take_replacement_write().unwrap();
        assert!(is_direct);
        assert_eq!(text, "再见");
    }
}
