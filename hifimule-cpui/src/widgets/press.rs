//! What can be pressed with the keyboard as well, where CPUI has only a surface to click.

use cpui::accesskit::Role;
use cpui::{Key, Response, Sizing, Theme, Ui};

use crate::theme;
use crate::widgets::item_row::edge;

/// An entry of a list of which one is picked: `name`, over the width there is. Returns true when
/// it is pressed.
pub fn pick_row(ui: &mut Ui<'_>, name: &str, current: bool, height: f32) -> bool {
    pick(ui, name, current, height).0
}

/// The same, with what the keyboard can be put on.
pub fn pick(ui: &mut Ui<'_>, name: &str, current: bool, height: f32) -> (bool, Response) {
    // CPUI fades it in and out, so it has to be opaque.
    let ground = if current { 0.1 } else { 0.06 };
    let ground = theme::LIBRARY_BG.alpha(1.0).mix(theme::ACCENT, ground);
    let look = Theme {
        row_height: height,
        muted: ground,
        radius_sm: 0.0,
        font_size: 14.0,
        ..ui.theme()
    };
    ui.with_theme(look, |ui| {
        ui.row().w_fill().h(height).items_center().children(|ui| {
            edge(ui, if current { 0.8 } else { 0.0 });
            let mut picked = current;
            let item = ui.sidebar_item(&mut picked, true, name).response();
            (item.clicked() || item.changed(), item)
        })
    })
}

/// Lies under something that opens on a click, so that the keyboard and a screen reader find it
/// too; the mouse does not. Returns true when it is pressed.
pub fn under(ui: &mut Ui<'_>, name: &str, width: impl Into<Sizing>, height: f32) -> bool {
    let area = ui.canvas(width, height).keys(&[Key::Enter, Key::Space]);
    let area = area.aria_role(Role::Button).aria_label(name);
    let area = area.rounded(4).pointer_events_none().paint(|_| {});
    let key = |key| ui.key_pressed_on(&area, key);
    area.clicked() || key(Key::Enter) || key(Key::Space)
}
