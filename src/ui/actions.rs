//! Compact action model and render memoization for the floating panel.
//!
//! Phase B routes button handlers through a single `UiAction` dispatcher
//! instead of allocating a fresh `Box<dyn Fn>` per button, and reuses derived
//! card view data between renders through [`CardViewMemo`].

use crate::translate::Service;

/// Which side of the translation language pair an action targets.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LanguageSide {
    Source,
    Target,
}

/// Compact floating-window action identifier.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum UiAction {
    /// Copy a card's translation (`None` copies the primary translation).
    CopyTranslation { service: Option<Service> },
    /// Copy the source text as plain text.
    CopySource,
    /// Copy OCR text from a minimal screenshot result.
    CopyOcrText,
    /// Toggle read-aloud playback for a result card.
    Speak { service: Service },
    /// Choose which result card is the preferred translation.
    SetPrimary { service: Service },
    /// Fold or unfold a result card.
    ToggleCard { service: Service },
    /// Toggle folding of merged dictionary cards.
    ToggleMergedCards,
    /// Retry a failed or finished card.
    Retry { service: Service },
    /// Retry the minimal panel's last translation.
    RetryMinimal,
    /// Stop an in-flight card request.
    Stop { service: Service },
    /// Open the refine editor for a completed LLM card.
    Refine { service: Service, run_id: u64 },
    /// Submit a refine instruction for a card.
    ApplyRefine {
        service: Service,
        run_id: u64,
        instruction_index: usize,
    },
    /// Collapse a card's refine editor.
    CloseRefine,
    /// Open the settings window.
    OpenSettings,
    /// Open settings focused on a service's configuration.
    OpenServiceSettings { service: Service },
    /// Open the about and diagnostics settings page.
    OpenAboutSettings,
    /// Toggle the current source/translation in the vocabulary star list.
    ToggleStar,
    /// Apply a temporary LLM style by its index in `all_style_codes`.
    SelectStyle { index: usize },
    /// Return to the configured default LLM style.
    ResetStyle,
    /// Swap source and target languages.
    SwapLanguages,
    /// Pick a source or target language by its index in the language list.
    SelectLanguage { side: LanguageSide, index: usize },
    /// Pick an OCR recognition language by index.
    SelectOcrLanguage { index: usize },
    /// Close the current panel or overlay.
    ClosePanel,
    /// Hide the window without discarding state.
    HideWindow,
    /// Toggle always-on-top pinning.
    TogglePin,
    /// Toggle following text selection while pinned.
    ToggleFollow,
    /// Expand the minimal lookup panel into the full bubble.
    ExpandMinimal,
    /// Collapse the bubble back into the minimal panel.
    CollapseMinimal,
    /// Toggle the minimal result's back-translation check.
    ToggleBackTranslation,
    /// Repeat the last screenshot OCR region.
    RepeatLastSnip,
    /// Toggle screenshot capture mode between translate and text only.
    ToggleSnipCaptureMode,
    /// Begin a new screenshot selection.
    BeginSnip,
    /// Translate text recognized from a screenshot.
    TranslateOcrText,
    /// Paste a clipboard image and translate it.
    PasteAndTranslate,
    /// Load a recent history entry by its visible index.
    SelectHistory { index: usize },
    /// Toggle the history panel.
    ToggleHistory,
    /// Toggle the service switcher list.
    ToggleServices,
    /// Select a service from the switcher list.
    SelectService { service: Service },
    /// Accept the in-place replacement preview.
    AcceptReplacement,
    /// Toggle replacement between translation and polish modes.
    ToggleReplacementPolish,
    /// Toggle showing the source alongside the replacement.
    ToggleReplacementSource,
    /// Switch the replacement target between preview and write-back.
    ToggleReplacementTarget,
    /// Clear the bubble input and results.
    ClearBubble,
    /// Submit the bubble input for translation.
    Submit,
    /// Dismiss a notice or frequent-word hint.
    DismissNotice,
    /// Clear the active scene rule override.
    ClearScene,
}

/// Identity of a memoized card view: a new run, a revision bump, or a merge
/// mode change invalidates the cached derivation.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CardViewKey {
    pub(super) run_id: u64,
    pub(super) revision: u64,
    pub(super) merged: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
impl CardViewKey {
    pub(super) const fn new(run_id: u64, revision: u64, merged: bool) -> Self {
        Self {
            run_id,
            revision,
            merged,
        }
    }
}

/// Single-entry memo keyed by `(run_id, revision, merged)`.
///
/// A hit returns the cached reference without rebuilding or reallocating.
/// Changing any key component or calling [`CardViewMemo::invalidate`] drops the
/// previous value so the next call rebuilds it.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct CardViewMemo<T> {
    key: Option<CardViewKey>,
    value: Option<T>,
}

impl<T> Default for CardViewMemo<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl<T> CardViewMemo<T> {
    pub(super) const fn new() -> Self {
        Self {
            key: None,
            value: None,
        }
    }

    /// Return the cached value only when all key components match.
    pub(super) fn get(&self, run_id: u64, revision: u64, merged: bool) -> Option<&T> {
        let key = CardViewKey::new(run_id, revision, merged);
        if self.key == Some(key) {
            self.value.as_ref()
        } else {
            None
        }
    }

    /// Return the cached value for `(run_id, revision, merged)`, rebuilding it
    /// only when the key changed or the memo was cleared.
    pub(super) fn get_or_build(
        &mut self,
        run_id: u64,
        revision: u64,
        merged: bool,
        build: impl FnOnce() -> T,
    ) -> &T {
        let key = CardViewKey::new(run_id, revision, merged);
        if self.key != Some(key) || self.value.is_none() {
            let value = build();
            self.key = Some(key);
            self.value = Some(value);
        }
        self.value
            .as_ref()
            .expect("CardViewMemo value is populated for its key")
    }

    /// Drop the cached value; the next lookup rebuilds it.
    pub(super) fn invalidate(&mut self) {
        self.key = None;
        self.value = None;
    }

    pub(super) fn is_cached(&self, run_id: u64, revision: u64, merged: bool) -> bool {
        self.get(run_id, revision, merged).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn card_view_memo_reuses_cached_value_without_rebuilding() {
        let builds = Cell::new(0usize);
        let mut memo: CardViewMemo<Vec<u8>> = CardViewMemo::new();
        let first = std::ptr::from_ref(memo.get_or_build(7, 1, true, || {
            builds.set(builds.get() + 1);
            vec![1, 2, 3]
        }));
        let second = std::ptr::from_ref(memo.get_or_build(7, 1, true, || {
            builds.set(builds.get() + 1);
            vec![9]
        }));
        assert_eq!(builds.get(), 1);
        assert_eq!(first, second);
        assert_eq!(memo.get(7, 1, true), Some(&vec![1, 2, 3]));
        assert_eq!(memo.get(7, 2, true), None);
        assert!(memo.is_cached(7, 1, true));
        assert!(!memo.is_cached(7, 1, false));
    }

    #[test]
    fn card_view_memo_invalidates_when_key_parts_change_or_cleared() {
        #[derive(Debug)]
        struct Tracked {
            tag: &'static str,
            drops: Rc<Cell<usize>>,
        }
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
            }
        }

        let drops = Rc::new(Cell::new(0));
        let mut memo = CardViewMemo::new();
        assert_eq!(
            memo.get_or_build(1, 1, false, || Tracked {
                tag: "first",
                drops: drops.clone(),
            })
            .tag,
            "first"
        );
        // Same key hits without dropping or rebuilding.
        assert_eq!(
            memo.get_or_build(1, 1, false, || panic!("must not rebuild"))
                .tag,
            "first"
        );
        assert_eq!(drops.get(), 0);

        // Each key component invalidates and replaces the previous value.
        assert_eq!(
            memo.get_or_build(2, 1, false, || Tracked {
                tag: "run",
                drops: drops.clone(),
            })
            .tag,
            "run"
        );
        assert_eq!(drops.get(), 1);
        assert_eq!(
            memo.get_or_build(2, 2, false, || Tracked {
                tag: "revision",
                drops: drops.clone(),
            })
            .tag,
            "revision"
        );
        assert_eq!(drops.get(), 2);
        assert_eq!(
            memo.get_or_build(2, 2, true, || Tracked {
                tag: "merged",
                drops: drops.clone(),
            })
            .tag,
            "merged"
        );
        assert_eq!(drops.get(), 3);
        assert!(memo.get(2, 2, false).is_none());
        assert_eq!(memo.get(2, 2, true).map(|value| value.tag), Some("merged"));

        memo.invalidate();
        assert_eq!(drops.get(), 4);
        assert!(memo.get(2, 2, true).is_none());
        assert_eq!(
            memo.get_or_build(2, 2, true, || Tracked {
                tag: "rebuilt",
                drops: drops.clone(),
            })
            .tag,
            "rebuilt"
        );
        assert_eq!(drops.get(), 4);
        drop(memo);
        assert_eq!(drops.get(), 5);
    }

    #[test]
    fn default_memo_is_empty_and_ui_action_compares_by_value() {
        let memo: CardViewMemo<u32> = CardViewMemo::default();
        assert!(memo.get(0, 0, false).is_none());
        let action = UiAction::Refine {
            service: Service::OpenAI,
            run_id: 42,
        };
        assert_eq!(action.clone(), action);
        assert_ne!(
            action,
            UiAction::Retry {
                service: Service::OpenAI
            }
        );
        assert_eq!(
            UiAction::SelectLanguage {
                side: LanguageSide::Target,
                index: 3,
            },
            UiAction::SelectLanguage {
                side: LanguageSide::Target,
                index: 3,
            }
        );
    }
}
