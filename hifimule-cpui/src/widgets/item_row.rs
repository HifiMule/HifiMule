//! A row that stands for an item, wherever items are listed one under the other.

use cpui::{Color, Response, Sizing, Ui};

use crate::theme;
use crate::widgets::press::under;

/// The size of the disc that adds a row to the basket.
pub const DISC: f32 = 24.0;

/// How a row stands out.
#[derive(Clone, Copy, Default)]
pub struct Marks {
    /// In the basket.
    pub kept: bool,
    /// Chosen, to do something with it and others.
    pub checked: bool,
    /// Whether a line separates it from the next.
    pub line: bool,
}

/// A row `height` tall. `content` is told whether the pointer is on it. One that `opens`
/// something has the name of that, and says whether it was opened with the keyboard.
pub fn item_row(
    ui: &mut Ui<'_>,
    height: f32,
    marks: Marks,
    opens: Option<&str>,
    content: impl FnOnce(&mut Ui<'_>, bool),
) -> (bool, Response) {
    let hovered = ui.local("hovered", || false);
    let ground = match marks {
        Marks { checked: true, .. } => theme::ACCENT.alpha(0.18),
        _ if hovered => theme::FILL_HOVER,
        Marks { kept: true, .. } => theme::ACCENT.alpha(0.08),
        _ => theme::FILL_HOVER.alpha(0.0),
    };
    let (pressed, row) = ui.column().w_fill().children_with_response(|ui| {
        let row = ui.stack().w_fill().h(height - 1.0).bg(ground);
        let pressed = row.children(|ui| {
            let pressed =
                opens.is_some_and(|name| under(ui, name, Sizing::Grow(1.0), height - 1.0));
            ui.row().fill().items_center().children(|ui| {
                edge(ui, if marks.checked { 0.8 } else { 0.0 });
                let row = ui.row().w_fill().h_fill().pl(6).pr(12).gap(12);
                row.items_center().children(|ui| content(ui, hovered));
            });
            pressed
        });
        let line = if marks.line {
            theme::BORDER_SOFT
        } else {
            Color::hex(0).alpha(0.0)
        };
        crate::screens::rule(ui, line);
        pressed
    });
    ui.local_mut("hovered", || false, |kept| *kept = row.hovered());
    (pressed, row)
}

/// The mark at the start of a row that is chosen.
pub fn edge(ui: &mut Ui<'_>, strength: f32) {
    let edge = ui.column().w(2).h_fill().bg(theme::ACCENT.alpha(strength));
    edge.children(|_| {});
}

/// The box that chooses a row. It is seen under the pointer, with the keyboard on it, and while
/// there are rows chosen; returns true when it is pressed.
pub fn check(ui: &mut Ui<'_>, name: &str, checked: bool, seen: bool) -> bool {
    // Not quite invisible: the keyboard skips what is, and focus is what shows the box.
    let slot = ui.row().size(44, 44).center();
    let slot = slot.opacity(if seen || checked { 1.0 } else { 0.004 });
    slot.focus_within(|style| style.opacity(1.0))
        .children(|ui| {
            let mut on = checked;
            ui.checkbox(&mut on, "").aria_label(name).changed()
        })
}

/// The name of a row over what is told about it.
pub fn words(ui: &mut Ui<'_>, name: &str, about: Option<&str>) {
    ui.column().w_fill().children(|ui| {
        ui.text(name).text_size(16).font_semibold().truncate();
        if let Some(about) = about {
            let about = ui.text(about).text_size(12.8).truncate();
            about.text_color(theme::INK_DIM);
        }
    });
}
