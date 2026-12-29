use super::*;
use crate::ocr::{self, OcrLineBox, Recognition};
use gpui_kit::RenderImage;
use windows::Win32::Foundation::RECT;

pub(super) struct Overlay {
    run_id: u64,
    original: Arc<RenderImage>,
    lines: Vec<OcrLineBox>,
    automatic: bool,
    composing: bool,
    preview: Option<(Arc<RenderImage>, String)>,
}

pub(super) fn recognize(seq: u64, frame: Arc<RenderImage>, language: &str) -> AppEvent {
    match ocr::recognize(&frame, language) {
        Ok(recognized) => AppEvent::SnipRecognized {
            seq,
            frame,
            recognized,
        },
        Err(error) => AppEvent::Ocr {
            seq,
            result: Err(error),
        },
    }
}

impl GlosynApp {
    pub(crate) fn recognize_pin(
        &mut self,
        frame: Arc<RenderImage>,
        bounds: (i32, i32, i32, i32),
    ) -> Result<(), String> {
        if !matches!(
            self.mode,
            Mode::Hidden | Mode::Bubble | Mode::Minimal | Mode::Badge
        ) || self.snip.busy
            || self.replacing()
            || self.history_busy
            || self.history_exit_ready
            || self.update_state.blocks_work()
            || self.quitting
        {
            return Err("请先完成当前操作，再翻译贴图。".into());
        }
        let (left, top, right, bottom) = bounds;
        let monitor = screen::monitor_at_point(left.midpoint(right), top.midpoint(bottom))
            .ok_or("无法确定贴图所在显示器。")?;
        let (anchor_x, anchor_y) = monitor.physical_to_logical(left, bottom);
        self.snip.text_only = false;
        self.start_ocr_frame(
            frame,
            (left, top),
            gpui_kit::point(anchor_x + 8., anchor_y + 8.),
            &monitor,
        );
        Ok(())
    }

    pub(super) fn finish_snip_ocr(
        &mut self,
        seq: u64,
        frame: Arc<RenderImage>,
        recognized: Recognition,
    ) {
        if seq != self.capture_seq {
            return;
        }
        let run_id = self.next_run_id;
        let text_only = self.snip.text_only;
        self.handle_app_event(AppEvent::Ocr {
            seq,
            result: Ok(recognized.text),
        });
        if text_only || self.active_run.as_ref().is_none_or(|run| run.id != run_id) {
            return;
        }
        if recognized.lines.is_empty()
            || self.active_run.as_ref().is_some_and(|run| {
                !run.request
                    .text
                    .split_whitespace()
                    .eq(run.source.split_whitespace())
            })
        {
            self.notify("未获取可靠的文字位置，已保留文本译文。".into(), true);
            return;
        }
        self.snip.overlay = Some(Overlay {
            run_id,
            original: frame,
            lines: recognized.lines,
            automatic: self.settings.snip_overlay_default,
            composing: false,
            preview: None,
        });
    }

    pub(super) fn change_snip_target(&mut self, language: &str) {
        let overlay = self.snip.overlay.take().filter(|overlay| {
            overlay.preview.is_none()
                && self
                    .active_run
                    .as_ref()
                    .is_some_and(|run| run.id == overlay.run_id && run.source == self.bubble.source)
        });
        self.change_translation_direction(language.to_owned(), TranslationIntent::Submit);
        if let (Some(mut overlay), Some(run)) = (overlay, &self.active_run)
            && run
                .request
                .text
                .split_whitespace()
                .eq(run.source.split_whitespace())
        {
            overlay.run_id = run.id;
            overlay.composing = false;
            self.snip.overlay = Some(overlay);
        }
    }

    fn snip_card(&self) -> Option<&CardState> {
        let overlay = self.snip.overlay.as_ref()?;
        let run = self.active_run.as_ref()?;
        if !matches!(self.mode, Mode::Minimal | Mode::Bubble)
            || self.replacing()
            || self.bubble.local_ocr
            || self.bubble.dirty
            || self.bubble.source != run.source
            || run.id != overlay.run_id
        {
            return None;
        }
        let mut cards = self.bubble.cards.iter().filter(|card| {
            card.run_id == run.id
                && !matches!(card.service, Service::Dictionary | Service::SavedResult)
                && !card.has_refinement()
                && card.complete()
        });
        cards
            .clone()
            .find(|card| Some(card.service) == self.minimal.service)
            .or_else(|| cards.next())
    }

    pub(crate) fn can_show_snip_overlay(&self) -> bool {
        self.snip.overlay.as_ref().is_some_and(|overlay| {
            !overlay.composing && overlay.preview.is_none() && self.snip_card().is_some()
        })
    }

    pub(super) fn poll_snip_overlay(&mut self) {
        let Some(overlay) = &self.snip.overlay else {
            return;
        };
        if self.bubble.dirty
            || self
                .active_run
                .as_ref()
                .is_none_or(|run| run.id != overlay.run_id || self.bubble.source != run.source)
        {
            self.clear_snip_overlay();
        } else if overlay.automatic && self.can_show_snip_overlay() {
            self.show_snip_overlay();
        }
    }

    pub(crate) fn show_snip_overlay(&mut self) {
        if !self.can_show_snip_overlay() {
            return;
        }
        let Some(card) = self.snip_card() else { return };
        let (run_id, service, text) = (
            card.run_id,
            card.service,
            crate::ui::plain_text(card.text.trim()),
        );
        let Some(overlay) = &mut self.snip.overlay else {
            return;
        };
        overlay.automatic = false;
        let frame = overlay.original.clone();
        let lines = overlay.lines.clone();
        let source = self.bubble.source.clone();
        let sender = self.event_sender();
        let wake = self.wake.clone();
        let started = std::thread::Builder::new()
            .name("glosyn-snip-overlay".into())
            .spawn(move || {
                let result = aligned_blocks(&frame, lines, &source, &text)
                    .and_then(|blocks| platform::compose_snip_overlay(&frame, &blocks));
                drop(frame);
                let _ = sender.send(AppEvent::SnipComposed {
                    run_id,
                    service,
                    text,
                    result,
                });
                wake.send();
            });
        match started {
            Ok(_) => {
                if let Some(overlay) = &mut self.snip.overlay {
                    overlay.composing = true;
                }
            }
            Err(error) => self.notify(format!("无法生成叠字图：{error}"), true),
        }
        self.request_ui_refresh();
    }

    pub(super) fn finish_snip_overlay(
        &mut self,
        run_id: u64,
        service: Service,
        text: String,
        result: Result<Arc<RenderImage>, String>,
    ) {
        let Some(overlay) = &mut self.snip.overlay else {
            return;
        };
        if overlay.run_id != run_id || !std::mem::take(&mut overlay.composing) {
            return;
        }
        if self.snip_card().is_none_or(|card| {
            card.service != service || crate::ui::plain_text(card.text.trim()) != text
        }) {
            return;
        }
        match result {
            Ok(image) => {
                if let Some(overlay) = &mut self.snip.overlay {
                    overlay.preview = Some((image, text));
                    self.window_revision = self.window_revision.wrapping_add(1);
                }
            }
            Err(error) => self.notify(format!("{error}，已保留文本译文。"), true),
        }
        self.request_ui_refresh();
    }

    pub(crate) fn snip_overlay_image(&self) -> Option<&Arc<RenderImage>> {
        Some(&self.snip.overlay.as_ref()?.preview.as_ref()?.0)
    }

    pub(crate) fn snip_origin(&self) -> (i32, i32) {
        self.snip.origin
    }

    pub(crate) fn return_to_snip_text(&mut self) {
        if let Some(overlay) = &mut self.snip.overlay
            && overlay.preview.take().is_some()
        {
            self.window_revision = self.window_revision.wrapping_add(1);
            self.request_ui_refresh();
        }
    }

    pub(super) fn clear_snip_overlay(&mut self) {
        self.return_to_snip_text();
        self.snip.overlay = None;
    }

    pub(crate) fn snip_copy_allowed(&self) -> Result<(), String> {
        if self.selection_cancel.is_some() {
            return Err("正在取词，请稍后再复制。".into());
        }
        if self.clipboard_restoring || selection::has_backup() || self.replacement_writing() {
            return Err("请先完成剪贴板恢复或替换，再复制。".into());
        }
        Ok(())
    }

    pub(crate) fn copy_snip_overlay(&mut self, button: &str) -> bool {
        let Some(frame) = self.snip_overlay_image() else {
            return false;
        };
        let (left, top) = self.snip_origin();
        let scale = screen::monitor_at_point(left, top).map_or(1., |monitor| monitor.scale);
        let result = self
            .snip_copy_allowed()
            .and_then(|()| platform::copy_snip_image(platform::main_window(), frame, scale));
        self.finish_copy(Some(button), result)
    }

    pub(crate) fn copy_snip_translation(&mut self, button: &str) -> bool {
        let Some((_, text)) = self
            .snip
            .overlay
            .as_ref()
            .and_then(|overlay| overlay.preview.as_ref())
        else {
            return false;
        };
        let result = self
            .snip_copy_allowed()
            .and_then(|()| selection::write_clipboard_text(platform::main_window(), text))
            .map(|_| ());
        self.finish_copy(Some(button), result)
    }
}

fn aligned_blocks(
    frame: &RenderImage,
    mut lines: Vec<OcrLineBox>,
    source: &str,
    translated: &str,
) -> Result<Vec<(RECT, String)>, String> {
    const UNALIGNED: &str = "原文与译文无法逐段对齐";
    const INVALID: &str = "文字框缺失、重叠或越界";
    let size = frame.size(0);
    if lines.is_empty() || lines.len() > 128 {
        return Err("文字区域过多或无有效行框".into());
    }
    lines.sort_by(|first, second| first.y.total_cmp(&second.y));
    let mut remaining = lines.iter();
    let mut targets = translated
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let mut blocks = Vec::new();
    let mut previous_bottom = 0;
    for paragraph in source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let target = targets.next().ok_or(UNALIGNED)?;
        let mut bounds: Option<RECT> = None;
        let mut expected = paragraph
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .peekable();
        while expected.peek().is_some() {
            let line = remaining.next().ok_or(UNALIGNED)?;
            if line.text.trim().is_empty() {
                return Err(INVALID.into());
            }
            for ch in line.text.chars().filter(|ch| !ch.is_whitespace()) {
                if expected.next() != Some(ch) {
                    return Err(UNALIGNED.into());
                }
            }
            if ![line.x, line.y, line.width, line.height]
                .iter()
                .all(|value| value.is_finite())
                || line.width <= 0.
                || line.height <= 0.
            {
                return Err(INVALID.into());
            }
            let rect = RECT {
                left: line.x.floor() as i32,
                top: line.y.floor() as i32,
                right: (line.x + line.width).ceil() as i32,
                bottom: (line.y + line.height).ceil() as i32,
            };
            if rect.left < 0
                || rect.top < previous_bottom
                || rect.right > size.width.0
                || rect.bottom > size.height.0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return Err(INVALID.into());
            }
            if let Some(block) = &mut bounds {
                if (block.left - rect.left).abs() > (rect.bottom - rect.top) * 2
                    || rect.top - block.bottom > (rect.bottom - rect.top) * 2
                {
                    return Err(UNALIGNED.into());
                }
                block.left = block.left.min(rect.left);
                block.right = block.right.max(rect.right);
                block.bottom = rect.bottom;
            } else {
                bounds = Some(rect);
            }
            previous_bottom = rect.bottom;
        }
        blocks.push((bounds.ok_or(INVALID)?, target.to_owned()));
    }
    if blocks.is_empty() || remaining.next().is_some() || targets.next().is_some() {
        return Err(UNALIGNED.into());
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Arc<RenderImage> {
        ocr::bgra_frame(image::RgbaImage::from_pixel(
            220,
            120,
            image::Rgba([255; 4]),
        ))
    }

    fn line(text: &str, top: f32) -> OcrLineBox {
        OcrLineBox {
            text: text.into(),
            x: 10.,
            y: top,
            width: 185.,
            height: 22.,
        }
    }

    fn overlay_app() -> GlosynApp {
        let mut app = GlosynApp::for_test();
        app.bubble.source = "open file".into();
        app.active_run = Some(TranslationRun::fixture(8, "open file", "en", "zh-HANS"));
        let mut card = CardState::new(Service::Google);
        card.run_id = 8;
        card.finished = true;
        card.text = "打开文件".into();
        app.bubble.cards.push(card);
        app.snip.overlay = Some(Overlay {
            run_id: 8,
            original: frame(),
            lines: vec![line("open file", 12.)],
            automatic: app.settings.snip_overlay_default,
            composing: false,
            preview: None,
        });
        app
    }

    #[test]
    fn snip_blocks_follow_verified_ocr_paragraphs_not_just_matching_line_counts() {
        let frame = frame();
        let lines = vec![line("Three", 80.), line("One", 8.), line("two", 34.)];
        let source = "One two\n\nThree";
        let targets = "一二\n\n三";
        let blocks = aligned_blocks(&frame, lines.clone(), source, targets).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!((blocks[0].0.top, blocks[0].0.bottom), (8, 56));
        assert_eq!(blocks[0].1, "一二");
        assert_eq!(blocks[1].0.top, 80);
        for mismatch in ["一二三", "一\n二\n三", ""] {
            assert!(aligned_blocks(&frame, lines.clone(), source, mismatch).is_err());
        }
        assert!(aligned_blocks(&frame, lines, "Two one\nThree", targets).is_err());
        for bad_top in [f32::NAN, -1., 12., 105.] {
            let invalid = vec![line("One two", 8.), line("Three", bad_top)];
            assert!(aligned_blocks(&frame, invalid, source, targets).is_err());
        }
        assert!(aligned_blocks(&frame, Vec::new(), source, targets).is_err());
    }

    #[test]
    fn snip_text_only_and_stale_recognition_never_retain_pixels_or_start_translation() {
        let mut app = GlosynApp::for_test();
        app.mode = Mode::Minimal;
        app.snip.text_only = true;
        let seq = app.capture_seq;
        let next_run = app.next_run_id;
        for received in [seq.wrapping_sub(1), seq] {
            let image = frame();
            let weak = Arc::downgrade(&image);
            app.handle_app_event(AppEvent::SnipRecognized {
                seq: received,
                frame: image,
                recognized: Recognition {
                    text: "private".into(),
                    lines: vec![line("private", 0.)],
                },
            });
            assert!(weak.upgrade().is_none());
            assert_eq!(app.next_run_id, next_run);
            assert!(app.active_run.is_none() && app.snip.overlay.is_none());
            assert_eq!(app.minimal.ocr_text.is_some(), received == seq);
        }
    }

    #[test]
    fn snip_ocr_event_links_real_translation_run_and_reuses_cached_card() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = true;
        app.settings.disk_cache_enabled = false;
        app.settings.app_scene_presets = false;
        app.settings.services.enabled = vec![Service::Google.name()];
        app.snip.anchor_in_place = true;
        let request = Request {
            text: "Open this file".into(),
            source_lang: "auto".into(),
            target_lang: "zh-HANS".into(),
            translation_only: false,
            polish: false,
        };
        app.translation_cache.insert(
            QueryKey::new(&request, Service::Google, &app.settings),
            &translate::ProviderResult {
                text: "打开此文件".into(),
                detected_lang: "en".into(),
                ..Default::default()
            },
        );
        let initial = app.next_run_id;
        let original = frame();
        let weak = Arc::downgrade(&original);
        app.handle_app_event(AppEvent::SnipRecognized {
            seq: app.capture_seq,
            frame: original,
            recognized: Recognition {
                lines: vec![line(&request.text, 8.)],
                text: request.text,
            },
        });
        assert_eq!(app.primary_text(), Some("打开此文件"));
        assert_eq!(app.active_run.as_ref().unwrap().id, initial);
        assert!(app.can_show_snip_overlay());
        assert!(app.translation_handles.is_empty());
        app.show_snip_overlay();
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.snip_overlay_image().is_none() {
            let event = app
                .event_rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            app.handle_app_event(event);
        }
        assert_eq!(app.next_run_id, initial + 1);
        assert!(app.translation_handles.is_empty());
        app.set_mode(Mode::Hidden);
        assert!(app.snip_overlay_image().is_none());
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn snip_copy_refuses_outstanding_selection_or_restore_without_opening_clipboard() {
        let mut app = GlosynApp::for_test();
        app.selection_cancel = Some(selection::CaptureCancellation::default());
        assert!(app.snip_copy_allowed().is_err());
        app.selection_cancel = None;
        app.clipboard_restoring = true;
        assert!(app.snip_copy_allowed().is_err());
    }

    #[test]
    #[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
    fn isolated_compact_ocr_and_private_lookup_keep_their_own_actions() {
        use crate::desktop::{draw_hidden_panel, press_hidden_key, run_hidden_panel};
        run_hidden_panel(
            |app| {
                *app = overlay_app();
                app.bubble.from_ocr = true;
                app.bubble.detected = "en".into();
                app.mode = Mode::Minimal;
                app.minimal.service = Some(Service::Google);
            },
            |model, _, handle, cx| {
                let screenshot = draw_hidden_panel(handle, 420., 192., cx);
                for label in [
                    "展开完整面板",
                    "固定窗口",
                    "关闭",
                    "复制原文",
                    "朗读译文",
                    "复制译文",
                    "文本",
                    "叠字",
                ] {
                    assert!(screenshot.contains(label), "missing {label}");
                }
                for hidden in ["替换", "收藏至生词本", "更多操作", "编辑译文", "润色原文"]
                {
                    assert!(!screenshot.contains(hidden), "unexpected {hidden}");
                }
                model.update(cx, |app, cx| {
                    assert!(app.try_clear_bubble());
                    app.snip.text_only = true;
                    app.handle_app_event(AppEvent::Ocr {
                        seq: app.capture_seq,
                        result: Ok("record".into()),
                    });
                    cx.notify();
                });
                let text = draw_hidden_panel(handle, 420., 160., cx);
                for label in ["编辑原文", "翻译", "复制原文", "固定窗口", "关闭"] {
                    assert!(text.contains(label), "missing {label}");
                }
                assert!(!text.contains("复制译文") && !text.contains("叠字"));
                assert!(model.read(cx).active_run.is_none());
                model.update(cx, |app, cx| {
                    app.set_local_session(Some(uuid::Uuid::new_v4()));
                    app.mode = Mode::Minimal;
                    app.snip.text_only = true;
                    app.handle_app_event(AppEvent::Ocr {
                        seq: app.capture_seq,
                        result: Ok("record".into()),
                    });
                    cx.notify();
                });
                let private = draw_hidden_panel(handle, 420., 184., cx);
                assert!(private.contains("查词") && private.contains("结束并清空"));
                model.update(cx, |app, cx| {
                    app.translate_ocr_text();
                    cx.notify();
                });
                let found = draw_hidden_panel(handle, 420., 320., cx);
                assert!(found.contains("复制释义") && found.contains("朗读原词"));
                assert!(found.contains("结束并清空") && found.contains("展开完整面板"));
                for hidden in [
                    "收藏至生词本",
                    "替换",
                    "更多操作",
                    "编辑译文",
                    "朗读译文",
                    "润色原文",
                ] {
                    assert!(!found.contains(hidden), "unexpected {hidden}");
                }
                model.update(cx, |app, cx| {
                    app.open_with_text("An offline sentence.".into(), true);
                    cx.notify();
                });
                let miss = draw_hidden_panel(handle, 420., 200., cx);
                assert!(miss.contains("复制原文") && miss.contains("结束并清空"));
                assert!(!miss.contains("重试") && !miss.contains("复制译文"));
                assert!(model.read(cx).local_only());
                assert!(model.read(cx).translation_handles.is_empty());
                handle
                    .update(cx, |_, window, app| press_hidden_key("escape", window, app))
                    .unwrap();
                assert!(!model.read(cx).local_only());
                assert!(model.read(cx).bubble.source.is_empty());
            },
        );
    }

    #[test]
    fn changing_ocr_language_reuses_only_matching_line_positions_in_both_layouts() {
        for mode in [Mode::Minimal, Mode::Bubble] {
            check_ocr_language_change(mode);
        }
    }

    fn check_ocr_language_change(mode: Mode) {
        let mut app = overlay_app();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.services.enabled = vec![Service::Google.name()];
        app.mode = mode;
        app.bubble.from_ocr = true;
        app.next_run_id = 9;
        app.set_target_language("fr");
        let run_id = app.active_run.as_ref().unwrap().id;
        assert!(!app.can_show_snip_overlay());
        app.handle_run_event(RunEvent::Done {
            run_id,
            service: Service::Google,
            result: Box::new(translate::ProviderResult {
                text: "Ouvrir le fichier".into(),
                ..Default::default()
            }),
        });
        assert_eq!(app.bubble.target_lang, "fr");
        assert!(app.can_show_snip_overlay());
        app.open_with_text("open another file".into(), true);
        assert!(app.snip.overlay.is_none());
    }

    #[test]
    fn snip_overlay_requires_completed_translation_from_exact_run() {
        let mut app = overlay_app();
        assert!(app.can_show_snip_overlay());
        app.bubble.cards[0].streaming = true;
        assert!(!app.can_show_snip_overlay());
        app.bubble.cards[0].streaming = false;
        app.bubble.cards[0].service = Service::Dictionary;
        assert!(!app.can_show_snip_overlay());
        app.bubble.cards[0].service = Service::Google;
        app.bubble.cards[0].run_id = 7;
        assert!(!app.can_show_snip_overlay());
        app.bubble.cards[0].run_id = 8;
        app.bubble.source = "other".into();
        assert!(!app.can_show_snip_overlay());
        app.poll_snip_overlay();
        assert!(app.snip.overlay.is_none());
    }

    #[test]
    fn snip_overlay_copy_uses_distinct_clipboard_formats_and_button_feedback() {
        let Some(mut clipboard) = selection::isolated_clipboard() else {
            return;
        };
        let owner = platform::create_tray_popup_host();
        assert_ne!(owner, 0);
        platform::set_main_window(owner);
        let mut app = overlay_app();
        app.show_snip_overlay();
        let event = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        app.handle_app_event(event);
        assert!(app.copy_snip_translation("text"));
        assert_eq!(clipboard.get_text().unwrap(), "打开文件");
        assert!(app.copy_feedback_active("text"));
        assert!(!app.copy_feedback_active("image"));
        assert!(app.copy_snip_overlay("image"));
        assert!(selection::read_clipboard_image().unwrap().is_some());
        assert!(clipboard.get_text().is_err());
        assert!(app.copy_feedback_active("image"));
        assert!(!selection::with_busy_clipboard(
            || app.copy_snip_overlay("image")
        ));
        assert!(!app.copy_feedback_active("image"));
        assert!(app.snip_overlay_image().is_some());
        platform::set_main_window(0);
        platform::destroy_window(owner);
    }

    #[test]
    fn snip_overlay_round_trip_uses_existing_card_and_invalidates_on_next_capture() {
        let mut app = overlay_app();
        let next_run = app.next_run_id;
        let original = Arc::downgrade(&app.snip.overlay.as_ref().unwrap().original);
        app.poll_snip_overlay();
        assert!(app.can_show_snip_overlay());
        app.show_snip_overlay();
        assert!(!app.can_show_snip_overlay());
        let event = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        app.handle_app_event(event);
        let preview = Arc::downgrade(app.snip_overlay_image().unwrap());
        app.return_to_snip_text();
        assert!(preview.upgrade().is_none());
        assert_eq!(app.bubble.cards[0].text, "打开文件");
        assert_eq!(app.next_run_id, next_run);
        app.snip.overlay.as_mut().unwrap().automatic = true;
        app.poll_snip_overlay();
        assert!(!app.can_show_snip_overlay());
        let event = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        app.invalidate_capture();
        app.handle_app_event(event);
        assert!(app.snip_overlay_image().is_none() && original.upgrade().is_none());
        assert_eq!(app.next_run_id, next_run);
    }

    #[test]
    fn snip_alignment_failure_stays_on_text_and_does_not_start_another_request() {
        let mut app = overlay_app();
        let next_run = app.next_run_id;
        app.bubble.cards[0].text = "第一行\n第二行".into();
        app.show_snip_overlay();
        let event = app.event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        app.handle_app_event(event);
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|notice| notice.error && notice.text.contains("对齐"))
        );
        assert!(app.snip_overlay_image().is_none());
        assert_eq!(app.bubble.cards[0].text, "第一行\n第二行");
        assert_eq!(app.next_run_id, next_run);
    }
}
