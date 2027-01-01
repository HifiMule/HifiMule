//! The Tracks mode: artists beside albums, and their tracks below.

use cpui::{Sizing, Ui};

use super::library::{Click, bulk_bar, click_of, letter_button, letters};
use super::{Action, Cx, rule};
use crate::state::library::Item;
use crate::state::tracks::{Part, Tracks};
use crate::theme;
use crate::widgets::item_row::{DISC, Marks, check, edge, item_row};
use crate::widgets::media_card::{basket_button, playlist_button, playlist_menu};
use crate::widgets::play_buttons::play_buttons;
use crate::widgets::press::under;

const ROW: f32 = 34.0;
const TRACK_ROW: f32 = 60.0;
/// A list asks for its next page when this many rows are left.
const AHEAD: usize = 20;

pub fn tracks(ui: &mut Ui<'_>, tracks: &Tracks, side: f32, cx: &mut Cx<'_>) {
    let panels = ui.row().w_fill().h(Sizing::Percent(0.4)).px(side).pt(16);
    panels.children(|ui| {
        ui.column().w(Sizing::Percent(0.4)).h_fill().children(|ui| {
            picker(ui, tracks, Part::Artists, cx);
        });
        ui.column()
            .w(1)
            .h_fill()
            .bg(theme::BORDER_SOFT)
            .children(|_| {});
        ui.column()
            .w_fill()
            .h_fill()
            .children(|ui| picker(ui, tracks, Part::Albums, cx));
    });
    ui.row()
        .w_fill()
        .px(side)
        .children(|ui| rule(ui, theme::BORDER_SOFT));
    bulk_bar(ui, &tracks.selection, &tracks.tracks.items, side, cx);
    let body = ui.column().w_fill().h_fill().px(side).pt(8);
    body.children(|ui| list(ui, tracks, cx));
}

/// The artists or the albums, one of which can be picked.
fn picker(ui: &mut Ui<'_>, tracks: &Tracks, part: Part, cx: &mut Cx<'_>) {
    let panel = tracks.panel(part);
    let (all, picked) = match part {
        Part::Artists => ("tracks.view.all_artists", &tracks.artist),
        _ => ("tracks.view.all_albums", &tracks.album),
    };
    let pick = |id: Option<String>| match part {
        Part::Artists => Action::PickArtist(id),
        _ => Action::PickAlbum(id),
    };
    ui.row().fill().children(|ui| {
        ui.column().fill().children(|ui| {
            let more = panel.loading || panel.failed;
            let count = 1 + panel.items.len() + usize::from(more);
            // Another artist's albums, and another letter's, start from their own top.
            let key = (
                panel.letter,
                tracks.artist.as_ref().filter(|_| part == Part::Albums),
            );
            let near_end = ui.key(key, |ui| {
                let mut near_end = false;
                ui.list(count).fill().row_height(ROW).show(|ui, row| {
                    near_end |= row + AHEAD >= count;
                    if row == 0 {
                        if pick_row(ui, &cx.t(all), picked.is_none(), None, cx) {
                            cx.act(pick(None));
                        }
                    } else if let Some(item) = panel.items.get(row - 1) {
                        let current = picked.as_ref() == Some(&item.id);
                        let pressed = ui.key(&item.id, |ui| {
                            let album = (part == Part::Albums).then_some(item);
                            pick_row(ui, &item.name, current, Some(album), cx)
                        });
                        if pressed {
                            cx.act(pick(Some(item.id.clone())));
                        }
                    } else {
                        tail(ui, part, panel.failed, cx);
                    }
                });
                near_end
            });
            if near_end && !more && !panel.items.is_empty() {
                cx.act(Action::PanelMore(part));
            }
        });
        if tracks.shows_letters(part) {
            let strip = ui.scroll().w(64).h_fill().px(10).gap(8);
            strip.bg(theme::FILL).children(|ui| {
                for letter in letters() {
                    if letter_button(ui, letter, panel.letter == Some(letter), 44.0) {
                        cx.act(Action::PanelLetter(part, letter));
                    }
                }
            });
        }
    });
}

/// A row to pick. `item` is absent for the one that stands for all, and holds an album to play.
fn pick_row(
    ui: &mut Ui<'_>,
    name: &str,
    current: bool,
    item: Option<Option<&Item>>,
    cx: &mut Cx<'_>,
) -> bool {
    let row = ui.row().w_fill().h(ROW).items_center();
    let row = row.bg(theme::ACCENT.alpha(if current { 0.1 } else { 0.0 }));
    let row = row.hover(|style| style.bg(theme::FILL_HOVER));
    let (pressed, row) = row.children_with_response(|ui| {
        let stack = ui.stack().w_fill().h(ROW);
        stack.children(|ui| {
            let pressed = under(ui, name, Sizing::Grow(1.0), ROW);
            let row = ui.row().w_fill().h(ROW).items_center();
            row.children(|ui| {
                edge(ui, if current { 0.8 } else { 0.0 });
                let row = ui.row().w_fill().pl(10).pr(12).items_center();
                row.children(|ui| {
                    let name = ui.text(name).text_size(14).truncate().w_fill();
                    if item.is_none() {
                        name.italic();
                    } else {
                        drop(name);
                    }
                    if let Some(Some(album)) = item {
                        play_buttons(ui, album, cx);
                    }
                });
            });
            pressed
        })
    });
    pressed || row.clicked()
}

/// The end of a list whose next page is loading, or could not be.
fn tail(ui: &mut Ui<'_>, part: Part, failed: bool, cx: &mut Cx<'_>) {
    ui.row()
        .w_fill()
        .h(ROW)
        .px(12)
        .items_center()
        .gap(8)
        .children(|ui| {
            if !failed {
                ui.spinner().size(16);
                ui.text(cx.t("tracks.view.loading")).text_sm().muted();
            } else if ui
                .button(cx.t("library.error.retry"))
                .small()
                .ghost()
                .clicked()
            {
                cx.act(Action::PanelRetry(part));
            }
        });
}

fn list(ui: &mut Ui<'_>, tracks: &Tracks, cx: &mut Cx<'_>) {
    let panel = &tracks.tracks;
    let more = panel.loading || panel.failed;
    if panel.items.is_empty() && !more {
        return super::empty(ui, &cx.t("tracks.view.no_tracks"));
    }
    let count = panel.items.len() + usize::from(more);
    let near_end = ui.key((&tracks.artist, &tracks.album), |ui| {
        let mut near_end = false;
        ui.list(count).fill().row_height(TRACK_ROW).show(|ui, row| {
            near_end |= row + AHEAD >= count;
            match panel.items.get(row) {
                Some(item) => ui.key(&item.id, |ui| {
                    track_row(
                        ui,
                        item,
                        row,
                        tracks.selection.has(&item.id),
                        tracks.selection.is_empty(),
                        cx,
                    );
                }),
                None => tail(ui, Part::Tracks, panel.failed, cx),
            }
        });
        near_end
    });
    if near_end && !more {
        cx.act(Action::PanelMore(Part::Tracks));
    }
}

fn track_row(
    ui: &mut Ui<'_>,
    item: &Item,
    index: usize,
    checked: bool,
    none: bool,
    cx: &mut Cx<'_>,
) {
    let marks = Marks {
        checked,
        ..Marks::default()
    };
    let (_, row) = item_row(ui, TRACK_ROW, marks, None, |ui, hovered| {
        if check(ui, &item.name, checked, hovered || !none) {
            cx.act(Action::Check(index));
        }
        ui.column().w_fill().children(|ui| {
            ui.text(&item.name).text_size(14).font_semibold().truncate();
            if let Some(subtitle) = &item.subtitle {
                let subtitle = ui.text(subtitle).text_size(12).truncate();
                subtitle.text_color(theme::INK.alpha(0.7));
            }
        });
        play_buttons(ui, item, cx);
        basket_button(ui, item, DISC, cx);
        playlist_button(ui, item, cx);
    });
    playlist_menu(ui, &row, item, cx);
    if row.clicked() {
        match click_of(ui, true) {
            Click::Check => cx.act(Action::Check(index)),
            Click::CheckTo if !none => cx.act(Action::CheckTo(index)),
            _ => {}
        }
    }
}
