//! A section under a title that folds and unfolds it.

use cpui::{Theme, Ui};

use crate::theme;

/// Shows `title`, and `content` under it once unfolded. Without `open`, the interface remembers
/// whether it is, starting folded.
pub fn fold(
    ui: &mut Ui<'_>,
    title: String,
    open: Option<&mut bool>,
    content: impl FnOnce(&mut Ui<'_>),
) {
    let around = Theme { ..ui.theme() };
    let look = Theme {
        muted: theme::HOVER,
        ..ui.theme()
    };
    ui.with_theme(look, |ui| {
        let section = ui.collapsible(title);
        let section = match open {
            Some(open) => section.open(open),
            None => section,
        };
        section.children(|ui| ui.with_theme(around, content));
    });
}
