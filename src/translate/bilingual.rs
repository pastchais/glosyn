//! Multi-segment bilingual document state for the result card.
//!
//! Segment edits live only in this document. Requests go straight to the
//! selected provider without touching the original card, cache or history.

use super::{RefineRequest, Request, Service, TranslateError, providers};
use crate::config::Settings;
use crate::keys::Credentials;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocKey {
    pub run_id: u64,
    pub service: Service,
    pub source_lang: String,
    pub target_lang: String,
    pub source: String,
    pub base_translation: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BilingualSegment {
    pub id: usize,
    pub source: String,
    pub translation: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BilingualDoc {
    pub key: DocKey,
    pub segments: Vec<BilingualSegment>,
}

/// One in-flight single-segment request. The token and snapshots let the view
/// reject duplicate, out-of-order and cross-document completions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentRequest {
    pub token: u64,
    pub key: DocKey,
    pub segment_id: usize,
    pub source: String,
    pub base_translation: String,
}

#[derive(Default)]
pub struct SegmentJobs {
    next_token: u64,
    pending: HashMap<usize, u64>,
}

impl SegmentJobs {
    pub fn begin(&mut self, key: &DocKey, segment: &BilingualSegment) -> Option<SegmentRequest> {
        if self.pending.contains_key(&segment.id) {
            return None;
        }
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = self.next_token;
        self.pending.insert(segment.id, token);
        Some(SegmentRequest {
            token,
            key: key.clone(),
            segment_id: segment.id,
            source: segment.source.clone(),
            base_translation: segment.translation.clone(),
        })
    }

    pub fn finish(&mut self, request: &SegmentRequest) -> bool {
        if self.pending.get(&request.segment_id).copied() != Some(request.token) {
            return false;
        }
        self.pending.remove(&request.segment_id);
        true
    }

    pub fn cancel(&mut self, segment_id: usize) {
        self.pending.remove(&segment_id);
    }

    pub fn is_pending(&self, segment_id: usize) -> bool {
        self.pending.contains_key(&segment_id)
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

impl BilingualDoc {
    pub fn from_texts(key: DocKey, source: &str, translation: &str) -> Self {
        Self {
            key,
            segments: align_segments(source, translation),
        }
    }

    pub fn segment(&self, id: usize) -> Option<&BilingualSegment> {
        self.segments.iter().find(|segment| segment.id == id)
    }

    pub fn update_translation(&mut self, id: usize, text: String) -> bool {
        let Some(segment) = self.segments.iter_mut().find(|segment| segment.id == id) else {
            return false;
        };
        segment.translation = text;
        true
    }

    pub fn matches_request(&self, request: &SegmentRequest) -> bool {
        self.key == request.key
            && self.segment(request.segment_id).is_some_and(|segment| {
                segment.source == request.source && segment.translation == request.base_translation
            })
    }

    /// Apply a result only when it still belongs to this exact document and
    /// segment snapshot; otherwise the completion is stale and dropped.
    pub fn apply_result(&mut self, request: &SegmentRequest, text: &str) -> bool {
        if !self.matches_request(request) {
            return false;
        }
        self.update_translation(request.segment_id, text.to_owned())
    }

    /// Full bilingual Markdown; every aligned segment is emitted exactly once.
    pub fn markdown(&self) -> String {
        let mut out = String::new();
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                out.push_str("\n\n---\n\n");
            }
            out.push_str("**原文**\n\n");
            out.push_str(segment.source.trim());
            out.push_str("\n\n**译文**\n\n");
            out.push_str(segment.translation.trim());
        }
        out
    }
}

pub fn split_segments(text: &str) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let mut current = Vec::new();
    let flush = |current: &mut Vec<&str>, blocks: &mut Vec<String>| {
        if current.is_empty() {
            return;
        }
        let block = current.join("\n").trim().to_owned();
        current.clear();
        if !block.is_empty() {
            blocks.push(block);
        }
    };
    for line in trimmed.lines() {
        if line.trim().is_empty() {
            flush(&mut current, &mut blocks);
        } else {
            current.push(line.trim_end());
        }
    }
    flush(&mut current, &mut blocks);
    if blocks.len() == 1 && blocks[0].contains('\n') {
        let lines: Vec<String> = blocks[0]
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if lines.len() > 1 {
            return lines;
        }
    }
    blocks
}

fn split_sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.trim().chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    for (index, &ch) in chars.iter().enumerate() {
        current.push(ch);
        let boundary = match ch {
            '。' | '！' | '？' | '；' => true,
            '.' | '!' | '?' | ';' => {
                let next = chars.get(index + 1);
                next.is_none() || next.is_some_and(|next| next.is_whitespace())
            }
            _ => false,
        };
        if boundary {
            let piece = current.trim().to_owned();
            current.clear();
            if !piece.is_empty() {
                out.push(piece);
            }
        }
    }
    let rest = current.trim();
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

fn align_lists(source: &[String], translation: &[String]) -> Vec<BilingualSegment> {
    if source.is_empty() && translation.is_empty() {
        return Vec::new();
    }
    if source.is_empty() {
        return translation
            .iter()
            .enumerate()
            .map(|(id, text)| BilingualSegment {
                id,
                source: String::new(),
                translation: text.clone(),
            })
            .collect();
    }
    if translation.is_empty() {
        return source
            .iter()
            .enumerate()
            .map(|(id, text)| BilingualSegment {
                id,
                source: text.clone(),
                translation: String::new(),
            })
            .collect();
    }
    let count = source.len().min(translation.len());
    let group = |parts: &[String], index: usize| {
        if parts.len() == count {
            return parts[index].clone();
        }
        let start = index * parts.len() / count;
        let end = (index + 1) * parts.len() / count;
        parts[start..end].join("\n\n")
    };
    (0..count)
        .map(|id| BilingualSegment {
            id,
            source: group(source, id),
            translation: group(translation, id),
        })
        .collect()
}

pub fn align_segments(source: &str, translation: &str) -> Vec<BilingualSegment> {
    let source_segments = split_segments(source);
    let translation_segments = split_segments(translation);
    if source_segments.len() != translation_segments.len()
        && (source_segments.len() == 1 || translation_segments.len() == 1)
    {
        let source_sentences = split_sentences(source);
        let translation_sentences = split_sentences(translation);
        if source_sentences.len() > 1 && source_sentences.len() == translation_sentences.len() {
            return align_lists(&source_sentences, &translation_sentences);
        }
    }
    align_lists(&source_segments, &translation_segments)
}

fn count_sentences(text: &str) -> usize {
    let mut chars = text.trim().chars().peekable();
    let mut count = 0usize;
    let mut has_content = false;
    while let Some(ch) = chars.next() {
        if !ch.is_whitespace() {
            has_content = true;
        }
        let boundary = match ch {
            '。' | '！' | '？' | '；' => true,
            '.' | '!' | '?' | ';' => match chars.peek() {
                None => true,
                Some(next) => next.is_whitespace(),
            },
            _ => false,
        };
        if boundary && has_content {
            count += 1;
            has_content = false;
        }
    }
    usize::from(has_content) + count
}

/// Cheap allocation-free check used on every result-card render to decide
/// whether the bilingual toggle should appear. It mirrors the `> 1` outcome of
/// `align_segments` without allocating the aligned segment list.
pub fn has_multiple_segments(source: &str, translation: &str) -> bool {
    let source = source.trim();
    let translation = translation.trim();
    let source_multi = source.contains('\n') || source.contains('\r');
    let translation_multi = translation.contains('\n') || translation.contains('\r');
    if !source_multi && !translation_multi {
        return false;
    }
    if (source_multi && translation_multi) || source.is_empty() || translation.is_empty() {
        return true;
    }
    let source_sentences = count_sentences(source);
    let translation_sentences = count_sentences(translation);
    source_sentences > 1 && source_sentences == translation_sentences
}

pub const SEGMENT_PAGE_SIZE: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentPage {
    pub page: usize,
    pub page_count: usize,
    pub start: usize,
    pub end: usize,
}

/// Bounded page window for dense long documents so a single render never
/// mounts every segment at once.
pub fn segment_page(segment_count: usize, requested: usize) -> SegmentPage {
    if segment_count == 0 {
        return SegmentPage {
            page: 0,
            page_count: 0,
            start: 0,
            end: 0,
        };
    }
    let page_count = segment_count.div_ceil(SEGMENT_PAGE_SIZE);
    let page = requested.min(page_count - 1);
    let start = (page * SEGMENT_PAGE_SIZE).min(segment_count);
    let end = (start + SEGMENT_PAGE_SIZE).min(segment_count);
    SegmentPage {
        page,
        page_count,
        start,
        end,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegmentOperation {
    Retranslate,
    Refine { instruction: String },
}

/// Run a single-segment request through the real provider path. The caller
/// owns stale-result validation; no card, cache or history is mutated here.
pub async fn run_segment_operation(
    settings: &Settings,
    credentials: &Credentials,
    key: &DocKey,
    segment: &BilingualSegment,
    operation: SegmentOperation,
) -> Result<String, String> {
    let service = key.service;
    if matches!(service, Service::Dictionary | Service::SavedResult) {
        return Err("当前离线词条服务不支持单段生成，请切换翻译服务。".into());
    }
    if !settings.services.active().any(|active| active == service) {
        return Err("原翻译服务已停用或移除，请重新选择服务。".into());
    }
    if segment.source.trim().is_empty() {
        return Err("该段没有原文，无法处理。".into());
    }
    let source =
        super::prepare_source(&segment.source, settings).map_err(|error| error.user_message())?;
    let result = match operation {
        SegmentOperation::Retranslate => {
            let request = Request {
                text: source,
                source_lang: key.source_lang.clone(),
                target_lang: key.target_lang.clone(),
                translation_only: true,
                polish: false,
            };
            providers::translate(service, &request, settings, credentials, &|_, _| {})
                .await
                .map(|result| result.text)
        }
        SegmentOperation::Refine { instruction } => {
            let instruction = instruction.trim();
            if instruction.is_empty() {
                return Err("请输入微调指令。".into());
            }
            if !service.supports_polish() {
                return Err("当前翻译服务不支持微调，请切换支持微调的服务。".into());
            }
            let current = segment.translation.trim();
            if current.is_empty() {
                return Err("该段还没有译文，无法微调。".into());
            }
            let request = RefineRequest {
                source,
                current_translation: current.to_owned(),
                source_lang: key.source_lang.clone(),
                target_lang: key.target_lang.clone(),
                instruction: instruction.to_owned(),
            };
            providers::refine(service, &request, settings, credentials, &|_, _| {})
                .await
                .map(|result| result.text)
        }
    };
    let text = result.map_err(|error: TranslateError| error.user_message())?;
    let text = text.trim().to_owned();
    if text.is_empty() {
        return Err("服务未返回该段的调整结果。".into());
    }
    if text.len() > super::MAX_RESULT_BYTES {
        return Err("该段结果过长，已停止生成。".into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> DocKey {
        DocKey {
            run_id: 7,
            service: Service::Google,
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
            source: "ignored".into(),
            base_translation: "ignored".into(),
        }
    }

    #[test]
    fn aligns_equal_paragraphs_and_updates_only_target_segment() {
        let mut doc = BilingualDoc::from_texts(
            key(),
            "First paragraph.\n\nSecond paragraph.",
            "第一段。\n\n第二段。",
        );
        assert_eq!(doc.segments.len(), 2);
        assert_eq!(doc.segments[0].source, "First paragraph.");
        assert_eq!(doc.segments[1].translation, "第二段。");
        assert!(doc.update_translation(1, "修改后的第二段。".into()));
        assert!(!doc.update_translation(99, "missing".into()));
        assert_eq!(doc.segments[0].translation, "第一段。");
        assert_eq!(doc.segments[1].translation, "修改后的第二段。");
    }

    #[test]
    fn uneven_paragraphs_never_drop_or_duplicate_content() {
        for (source, translation) in [
            ("Alpha.\n\nBeta.\n\nGamma.", "甲。\n\n乙。"),
            ("Alpha.\n\nBeta.", "甲。\n\n乙。\n\n丙。"),
            ("Only one.", "一。\n\n二。\n\n三。"),
            ("One.\n\nTwo.", "只有一段。"),
        ] {
            let segments = align_segments(source, translation);
            assert!(!segments.is_empty());
            assert!(
                segments.iter().all(|segment| {
                    !segment.source.is_empty() && !segment.translation.is_empty()
                })
            );
            let ids: Vec<usize> = segments.iter().map(|segment| segment.id).collect();
            assert_eq!(ids, (0..segments.len()).collect::<Vec<_>>());
            let joined_source = segments
                .iter()
                .map(|segment| segment.source.as_str())
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            let joined_translation = segments
                .iter()
                .map(|segment| segment.translation.as_str())
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            assert_eq!(joined_source, source);
            assert_eq!(joined_translation, translation);
        }
    }

    #[test]
    fn merged_translation_cannot_be_overwritten_by_one_unrelated_paragraph() {
        let source = "One.\n\nTwo.";
        let translation = "合并后的译文。";
        assert!(!has_multiple_segments(source, translation));
        assert_eq!(
            align_segments(source, translation),
            [BilingualSegment {
                id: 0,
                source: source.into(),
                translation: translation.into(),
            }]
        );
    }

    #[test]
    fn cheap_multi_segment_check_matches_alignment() {
        for (source, translation) in [
            ("Single line.", "单行。"),
            ("Alpha.\n\nBeta.", "甲。\n\n乙。"),
            ("First. Second.", "第一。\n\n第二。"),
            ("Only one.", "一。\n\n二。"),
            ("One.\n\nTwo.", "只有一段。"),
            ("a\nb", "甲乙"),
            ("a", "甲\r\n乙"),
            ("One.\nTwo.", "甲。乙。"),
            ("", "甲\n乙"),
            ("a\nb", ""),
            ("", ""),
        ] {
            assert_eq!(
                has_multiple_segments(source, translation),
                align_segments(source, translation).len() > 1,
                "source={source:?} translation={translation:?}"
            );
        }
    }

    #[test]
    fn dense_long_text_pages_stay_bounded_while_copy_stays_complete() {
        let source = (0..1800)
            .map(|index| format!("line {index:04}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(source.len() >= 17_999);
        assert!(has_multiple_segments(&source, &source));
        let doc = BilingualDoc::from_texts(key(), &source, &source);
        assert_eq!(doc.segments.len(), 1800);

        let first = segment_page(doc.segments.len(), 0);
        assert_eq!(
            (first.page, first.page_count, first.start, first.end),
            (0, 75, 0, SEGMENT_PAGE_SIZE)
        );
        let middle = segment_page(doc.segments.len(), 37);
        assert_eq!(
            (middle.start, middle.end),
            (37 * SEGMENT_PAGE_SIZE, 38 * SEGMENT_PAGE_SIZE)
        );
        assert!(middle.end - middle.start <= SEGMENT_PAGE_SIZE);
        let last = segment_page(doc.segments.len(), 999);
        assert_eq!((last.page, last.end), (74, 1800));
        assert_eq!(
            segment_page(0, 5),
            SegmentPage {
                page: 0,
                page_count: 0,
                start: 0,
                end: 0,
            }
        );

        let markdown = doc.markdown();
        assert_eq!(markdown.matches("**原文**").count(), 1800);
        assert_eq!(markdown.matches("**译文**").count(), 1800);
        assert!(markdown.contains("line 0000") && markdown.contains("line 1799"));
    }

    #[test]
    fn single_blocks_align_by_sentence_when_counts_match() {
        let segments = align_segments(
            "The sky is blue. The sun is bright.",
            "天空是蓝色的。\n\n太阳很明亮。",
        );
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].source, "The sky is blue.");
        assert_eq!(segments[1].translation, "太阳很明亮。");
    }

    #[test]
    fn markdown_contains_every_segment_once() {
        let mut doc = BilingualDoc::from_texts(key(), "One.\n\nTwo.", "一。\n\n二。");
        doc.update_translation(0, "第一段。".into());
        let markdown = doc.markdown();
        assert_eq!(markdown.matches("**原文**").count(), 2);
        assert_eq!(markdown.matches("**译文**").count(), 2);
        assert!(markdown.contains("One.") && markdown.contains("Two."));
        assert!(markdown.contains("第一段。") && markdown.contains("二。"));
        assert_eq!(markdown.matches("\n\n---\n\n").count(), 1);
    }

    #[test]
    fn segment_results_only_apply_to_the_matching_document_snapshot() {
        let key = key();
        let mut doc = BilingualDoc::from_texts(key.clone(), "One.\n\nTwo.", "一。\n\n二。");
        let mut jobs = SegmentJobs::default();
        let first = jobs.begin(&key, &doc.segments[0]).unwrap();
        assert!(jobs.is_pending(0));
        assert!(jobs.begin(&key, &doc.segments[0]).is_none());
        let second = jobs.begin(&key, &doc.segments[1]).unwrap();
        assert_ne!(first.token, second.token);
        let mut wrong_token = second.clone();
        wrong_token.token += 1;
        assert!(!jobs.finish(&wrong_token));
        assert!(jobs.finish(&first));
        assert!(!jobs.finish(&first));
        assert!(jobs.is_pending(1));

        assert!(doc.apply_result(&first, "第一段。"));
        assert!(!doc.apply_result(&first, "重复写入"));
        assert_eq!(doc.segments[0].translation, "第一段。");
        assert_eq!(doc.segments[1].translation, "二。");
        assert!(doc.apply_result(&second, "第二段。"));
        assert!(jobs.finish(&second));
        assert_eq!(doc.segments[0].translation, "第一段。");
        assert_eq!(doc.segments[1].translation, "第二段。");

        let before_edit = jobs.begin(&key, &doc.segments[0]).unwrap();
        doc.update_translation(0, "本地编辑".into());
        assert!(!doc.apply_result(&before_edit, "过期重译"));
        assert_eq!(doc.segments[0].translation, "本地编辑");

        let old = jobs.begin(&key, &doc.segments[1]).unwrap();
        jobs.clear();
        let new = jobs.begin(&key, &doc.segments[1]).unwrap();
        assert_ne!(old.token, new.token);
        assert!(!jobs.finish(&old));
        assert!(!(jobs.finish(&old) && doc.apply_result(&old, "跨请求结果")));
        assert!(jobs.finish(&new));
        assert_eq!(doc.segments[1].translation, "第二段。");

        let switched_key = DocKey {
            target_lang: "ja".into(),
            ..key.clone()
        };
        let mut switched = BilingualDoc::from_texts(switched_key, "One.\n\nTwo.", "一。\n\n二。");
        assert!(!switched.apply_result(&new, "语言切换后不应写入"));
        assert_eq!(switched.segments[1].translation, "二。");
        let mut fresh_jobs = SegmentJobs::default();
        let switched_request = fresh_jobs
            .begin(&switched.key, &switched.segments[1])
            .unwrap();
        assert!(!doc.apply_result(&switched_request, "旧语言文档不应写入"));
        assert_eq!(doc.segments[1].translation, "第二段。");

        let mut new_run = BilingualDoc::from_texts(
            DocKey {
                run_id: 8,
                ..key.clone()
            },
            "One.\n\nTwo.",
            "一。\n\n二。",
        );
        assert!(!new_run.apply_result(&new, "切换原卡或新请求后旧任务不应写入"));
        assert_eq!(new_run.segments[1].translation, "二。");

        let mut retried = BilingualDoc::from_texts(
            DocKey {
                base_translation: "一。\n\n新译文。".into(),
                ..key.clone()
            },
            "One.\n\nTwo.",
            "一。\n\n新译文。",
        );
        assert!(!retried.apply_result(&new, "原结果变化后旧任务不应写入"));
        assert_eq!(retried.segments[1].translation, "新译文。");
    }

    #[tokio::test]
    async fn segment_operation_rejects_dictionary_and_missing_source() {
        let settings = Settings::default();
        let credentials = Credentials::default();
        let dictionary_key = DocKey {
            service: Service::Dictionary,
            ..key()
        };
        let result = run_segment_operation(
            &settings,
            &credentials,
            &dictionary_key,
            &BilingualSegment {
                id: 0,
                source: "hello".into(),
                translation: String::new(),
            },
            SegmentOperation::Retranslate,
        )
        .await;
        assert!(result.unwrap_err().contains("不支持"));
        let result = run_segment_operation(
            &settings,
            &credentials,
            &key(),
            &BilingualSegment {
                id: 0,
                source: String::new(),
                translation: "没有原文".into(),
            },
            SegmentOperation::Refine {
                instruction: "更简洁".into(),
            },
        )
        .await;
        assert!(result.is_err());
    }
}
