use super::*;

#[allow(dead_code)] // Mounted by Track 2A in `src/ui/bubble.rs` and implemented by Track 2B.
pub(super) fn empty_state_guide(
    _model: &Entity<GlosynApp>,
    _m: &GlosynApp,
    _cx: &App,
) -> Option<Div> {
    None
}

#[allow(dead_code)] // Mounted by Track 2A in `src/ui/mod.rs` and implemented by Track 2B.
pub(super) fn shortcut_cheatsheet(
    _m: &GlosynApp,
    _on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    _cx: &App,
) -> Div {
    div()
}
