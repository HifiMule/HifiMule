//! A playlist being changed: its artists beside its albums, and its tracks below.

use cpui::{IconName, Response, Sizing, Theme, Ui};

use super::library::Sizes;
use super::servers::buttons;
use super::{Action, dialog, notice, rule, waiting};
use crate::app::curation::Curate;
use crate::state::curation::{Adding, Curation, Focus, MOST_FOUND, Track, duration, size};
use crate::text::Strings;
use crate::theme;
use crate::widgets::failure::failure;
use crate::widgets::press::pick_row;

pub const DELETE_DIALOG: &str = "delete-playlist";
pub const ADD_DIALOG: &str = "add-tracks";
/// Tall enough for a button to be hit easily.
const ROW: f32 = 44.0;
/// Below this the title of a track has a line of its own.
const NARROW: f32 = 600.0;

/// Where what the user does goes, and the words to tell it with.
struct View<'a> {
    text: &'a Strings,
    actions: &'a mut Vec<Action>,
    focus: Option<Focus>,
}

impl View<'_> {
    fn t(&self, key: &str) -> String {
        self.text.get(&format!("playlist.curation.{key}"))
    }

    fn named(&self, key: &str, name: &str) -> String {
        let key = format!("playlist.curation.{key}");
        self.text.with(&key, &[("name", name)])
    }

    fn act(&mut self, act: Curate) {
        self.actions.push(Action::Curate(act));
    }

    fn focus(&mut self, ui: &mut Ui<'_>, control: &Response, wanted: Focus) {
        if self.focus == Some(wanted) {
            self.focus = None;
            ui.focus(control);
        }
    }
}

pub fn curation(
    ui: &mut Ui<'_>,
    curation: &mut Curation,
    sizes: Sizes,
    text: &Strings,
    actions: &mut Vec<Action>,
) {
    let mut view = View {
        text,
        actions,
        focus: curation.focus.take(),
    };
    let area = ui.column().fill().min_h(0);
    area.children(|ui| {
        header(ui, curation, &mut view);
        if curation.loading {
            return waiting(ui, &text.get("library.loading.pending"));
        }
        if let Some(error) = &curation.failed {
            let retry = text.get("library.error.retry");
            if notice(ui, IconName::Warning, error, Some(&retry)) {
                view.act(Curate::Retry);
            }
            return;
        }
        stats(ui, curation, &mut view);
        ui.row().fill().min_h(96).children(|ui| {
            let artists = ui.column().w(Sizing::Percent(0.4)).h_fill().py(8);
            artists.children(|ui| self::artists(ui, curation, &mut view));
            let line = ui.column().w(1).h_fill().bg(theme::BORDER_SOFT);
            line.children(|_| {});
            let albums = ui.column().w_fill().h_fill().py(8);
            albums.children(|ui| self::albums(ui, curation, &mut view));
        });
        rule(ui, theme::BORDER_SOFT);
        tracks(ui, curation, sizes.width <= NARROW, &mut view);
    });
    // What it was for is not drawn yet, or not any more.
    if curation.focus.is_none() {
        curation.focus = view.focus;
    }
}

fn icon(ui: &mut Ui<'_>, icon: IconName, name: &str) -> Response {
    let button = ui.button(name).ghost().icon(icon).icon_only();
    button.tooltip(name).response()
}

fn header(ui: &mut Ui<'_>, curation: &mut Curation, view: &mut View<'_>) {
    let row = ui.row().w_fill().px(16).py(12).gap(12).items_center();
    row.children(|ui| {
        if icon(ui, IconName::ArrowLeft, &view.t("close")).clicked() {
            view.act(Curate::Close);
        }
        if curation.naming.is_some() {
            name_field(ui, curation, view);
        } else {
            let label = format!("{} — {}", curation.name, view.t("rename_hint"));
            let name = ui.button(&curation.name).ghost().aria_label(label);
            let name = name.icon_end(IconName::Edit).tooltip(view.t("rename_hint"));
            let name = name.response();
            view.focus(ui, &name, Focus::Name);
            if name.clicked() {
                curation.name_it();
            }
        }
        ui.spacer();
        let quiet = Theme {
            foreground: theme::DANGER,
            ..ui.theme()
        };
        let delete = view.t("delete_title");
        if ui.with_theme(quiet, |ui| icon(ui, IconName::Trash, &delete).clicked()) {
            curation.deleting = Some(false);
        }
    });
    rule(ui, theme::BORDER_SOFT);
}

fn name_field(ui: &mut Ui<'_>, curation: &mut Curation, view: &mut View<'_>) {
    let Some(name) = &mut curation.naming else {
        return;
    };
    let saving = curation.saving_name;
    // Before the field, which would only let go of the keyboard.
    let asked = curation.deleting.is_some() || curation.adding.is_some();
    let escaped = !asked && ui.take_key(cpui::Key::Escape);
    let field = ui.row().w_fill().max_w(300).children(|ui| {
        let input = ui.text_input(name).w_fill().autofocus();
        let input = input.aria_label(view.t("rename_hint")).max_length(256);
        input.when(saving, |input| input.read_only()).response()
    });
    let save = view.t("rename_save");
    let button = ui.button(&save).ghost().icon(IconName::Check).icon_only();
    let button = button.tooltip(&save).loading(saving);
    if button.clicked() || field.submitted() {
        view.act(Curate::Rename);
    }
    let cancel = view.t("rename_cancel");
    let button = ui.button(&cancel).ghost().icon(IconName::Close).icon_only();
    let cancelled = button.tooltip(&cancel).disabled(saving).clicked();
    if (cancelled || escaped) && !saving {
        curation.keep_name();
    }
}

fn stats(ui: &mut Ui<'_>, curation: &mut Curation, view: &mut View<'_>) {
    let bar = ui.row().w_fill().px(16).py(8).gap(20).items_center();
    bar.bg(theme::FILL).children(|ui| {
        let count = curation.tracks.len();
        let count = if count == 1 {
            view.text.get("playlist.stats.tracks_one")
        } else {
            let values = [("count", &*count.to_string())];
            view.text.with("playlist.stats.tracks_other", &values)
        };
        let (length, bytes) = (duration(curation.seconds()), size(curation.bytes()));
        for words in [count, length, bytes] {
            ui.text(words).text_size(14).text_color(theme::INK_DIM);
        }
        if curation.busy {
            let label = view.text.get("library.loading.pending");
            ui.spinner().size(16).aria_label(label);
        }
        ui.spacer();
        let add = ui.button(view.t("add_tracks")).small().outline();
        let add = add.icon(IconName::PlusCircle).response();
        view.focus(ui, &add, Focus::Add);
        if add.clicked() {
            view.act(Curate::StartAdding);
        }
    });
    rule(ui, theme::BORDER_SOFT);
}

/// An artist or an album: it can be picked, or taken out with all its tracks. Returns both.
fn entry(ui: &mut Ui<'_>, name: &str, current: bool, remove: &str) -> (bool, bool) {
    let ground = theme::ACCENT.alpha(if current { 0.1 } else { 0.0 });
    let line = ui.row().w_fill().h(ROW).items_center().bg(ground);
    line.children(|ui| {
        let row = ui.row().w_fill().min_w(0);
        let picked = row.children(|ui| pick_row(ui, name, current, ROW));
        (picked, icon(ui, IconName::Close, remove).clicked())
    })
}

fn or(name: &str, unknown: String) -> String {
    if name.is_empty() {
        unknown
    } else {
        name.to_owned()
    }
}

/// The first row, which stands for them all.
fn everything(ui: &mut Ui<'_>, name: &str, current: bool, view: &mut View<'_>, on: Focus) -> bool {
    let (pressed, row) = crate::widgets::press::pick(ui, name, current, ROW);
    view.focus(ui, &row, on);
    pressed
}

fn artists(ui: &mut Ui<'_>, curation: &mut Curation, view: &mut View<'_>) {
    if curation.tracks.is_empty() {
        return none(ui, &view.t("no_artists"));
    }
    let mut picked = None;
    let list = ui.list(1 + curation.artists.len()).fill().row_height(ROW);
    list.show(|ui, row| {
        let Some(artist) = row.checked_sub(1).map(|row| &curation.artists[row]) else {
            let (all, current) = (view.t("all_artists"), curation.artist.is_none());
            if everything(ui, &all, current, view, Focus::Artists) {
                picked = Some(None);
            }
            return;
        };
        let name = or(artist, view.t("unknown_artist"));
        let current = curation.artist.as_ref() == Some(artist);
        let remove = view.named("remove_artist_named", &name);
        let (pressed, removed) = ui.key(artist, |ui| entry(ui, &name, current, &remove));
        if removed {
            view.act(Curate::RemoveArtist(artist.clone()));
        } else if pressed {
            picked = Some(Some(artist.clone()));
        }
    });
    if let Some(artist) = picked {
        curation.pick_artist(artist);
    }
}

fn albums(ui: &mut Ui<'_>, curation: &mut Curation, view: &mut View<'_>) {
    if curation.tracks.is_empty() {
        return;
    }
    let mut picked = None;
    ui.key(&curation.artist, |ui| {
        let list = ui.list(1 + curation.albums.len()).fill().row_height(ROW);
        list.show(|ui, row| {
            let Some(album) = row.checked_sub(1).map(|row| &curation.albums[row]) else {
                let (all, current) = (view.t("all_albums"), curation.album.is_none());
                if everything(ui, &all, current, view, Focus::Albums) {
                    picked = Some(None);
                }
                return;
            };
            let (artist, name) = album;
            let mut label = or(name, view.t("unknown_album"));
            if curation.artist.is_none() {
                label = format!("{label} · {}", or(artist, view.t("unknown_artist")));
            }
            let current = curation.album.as_ref() == Some(album);
            let remove = view.named("remove_album_named", &label);
            let (pressed, removed) = ui.key(album, |ui| entry(ui, &label, current, &remove));
            if removed {
                view.act(Curate::RemoveAlbum(artist.clone(), name.clone()));
            } else if pressed {
                picked = Some(Some(album.clone()));
            }
        });
    });
    if let Some(album) = picked {
        curation.pick_album(album);
    }
}

fn none(ui: &mut Ui<'_>, words: &str) {
    ui.row().w_fill().p(16).children(|ui| {
        ui.text(words).text_size(14).text_color(theme::INK_DIM);
    });
}

fn tracks(ui: &mut Ui<'_>, curation: &Curation, narrow: bool, view: &mut View<'_>) {
    let count = curation.rows.len();
    if count == 0 {
        return none(ui, &view.t("no_tracks"));
    }
    let height = if narrow { 2.0 * ROW } else { ROW };
    // No more than it needs, and at most two fifths of what there is.
    let most = (ui.window_size().1 - 300.0) * 0.4;
    let area = ui.column().w_fill().py(8);
    let area = area.h((count as f32 * height + 16.0).min(most.max(120.0)));
    area.children(|ui| {
        ui.key((&curation.artist, &curation.album), |ui| {
            let wanted = match view.focus {
                Some(Focus::Move(row, _) | Focus::Remove(row)) => Some(row),
                _ => None,
            };
            let list = ui.list(count).fill().row_height(height);
            let list = list.show(|ui, row| {
                let place = curation.rows[row];
                let track = &curation.tracks[place];
                // The same track can be in it twice.
                ui.key((&track.id, place), |ui| {
                    track_row(ui, track, (row, place, count), narrow, view);
                });
            });
            if let Some(row) = wanted {
                ui.scroll_to_row(&list, row);
            }
        });
    });
}

fn track_row(
    ui: &mut Ui<'_>,
    track: &Track,
    (row, place, count): (usize, usize, usize),
    narrow: bool,
    view: &mut View<'_>,
) {
    let title = |ui: &mut Ui<'_>| {
        let title = ui.text(&track.title).text_size(14).truncate();
        title.w_fill();
    };
    let line = ui.column().w_fill().px(12).justify_center();
    let line = line.h(if narrow { 2.0 * ROW } else { ROW });
    line.hover(|style| style.bg(theme::FILL)).children(|ui| {
        if narrow {
            title(ui);
        }
        ui.row()
            .w_fill()
            .h(ROW)
            .gap(8)
            .items_center()
            .children(|ui| {
                ui.row().min_w(42).justify_end().children(|ui| {
                    let place = ui.text(format!("#{}", place + 1)).text_size(12);
                    place.text_color(theme::INK_DIM);
                });
                if !narrow {
                    title(ui);
                }
                let length = ui.text(duration(track.seconds)).text_size(12);
                length.text_color(theme::INK_DIM);
                if narrow {
                    ui.spacer();
                }
                for (up, key, picture, last) in [
                    (true, "move_up_named", IconName::ChevronUp, row == 0),
                    (
                        false,
                        "move_down_named",
                        IconName::ChevronDown,
                        row + 1 == count,
                    ),
                ] {
                    let name = view.named(key, &track.title);
                    let button = ui.button(&name).ghost().icon(picture).icon_only();
                    let button = button.tooltip(&name).disabled(last).response();
                    view.focus(ui, &button, Focus::Move(row, up));
                    if button.clicked() {
                        view.act(Curate::Move(row, up));
                    }
                }
                let remove = view.named("remove_track_named", &track.title);
                let remove = icon(ui, IconName::Close, &remove);
                view.focus(ui, &remove, Focus::Remove(row));
                if remove.clicked() {
                    view.act(Curate::Remove(row));
                }
            });
    });
}

/// What is asked about the playlist opened.
pub fn dialogs(
    ui: &mut Ui<'_>,
    curation: Option<&mut Curation>,
    text: &Strings,
    actions: &mut Vec<Action>,
) {
    let (deleting, adding) = curation.map_or((None, None), |curation| {
        let deleting = curation.deleting.map(|busy| (busy, &*curation.name));
        if let Some((busy, name)) = deleting
            && delete(ui, name, busy, text, actions)
        {
            curation.deleting = None;
        }
        if let Some(adding) = &mut curation.adding
            && add(ui, adding, text, actions)
        {
            curation.adding = None;
            curation.focus = Some(Focus::Add);
        }
        (curation.deleting, curation.adding.as_ref())
    });
    if deleting.is_none() {
        ui.close_dialog(DELETE_DIALOG);
    }
    if adding.is_none() {
        ui.close_dialog(ADD_DIALOG);
    }
}

fn delete(
    ui: &mut Ui<'_>,
    name: &str,
    busy: bool,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let mut cancelled = false;
    let title = text.get("playlist.curation.delete_title");
    let closed = dialog(ui, DELETE_DIALOG, &title, busy, |ui| {
        ui.column().w_fill().gap(20).children(|ui| {
            ui.text(text.with("playlist.curation.delete_body", &[("name", name)]));
            let (cancel, delete) =
                buttons(ui, text, "playlist.curation.delete_confirm", true, busy);
            cancelled = cancel;
            if delete {
                actions.push(Action::Curate(Curate::Delete));
            }
        });
    });
    closed || cancelled
}

fn add(ui: &mut Ui<'_>, adding: &mut Adding, text: &Strings, actions: &mut Vec<Action>) -> bool {
    let t = |key: &str| text.get(&format!("playlist.curation.{key}"));
    let mut cancelled = false;
    let busy = adding.busy;
    let closed = dialog(ui, ADD_DIALOG, &t("add_tracks"), busy, |ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            let hint = t("add_tracks_placeholder");
            let input = ui.text_input(&mut adding.query).w_fill().autofocus();
            let input = input.placeholder(&hint).aria_label(&hint).clearable();
            if input.disabled(busy).changed() {
                actions.push(Action::Curate(Curate::Search));
            }
            ui.column().w_fill().h(300).children(|ui| {
                if adding.loading {
                    return waiting(ui, &text.get("library.loading.pending"));
                }
                found(ui, adding, text);
            });
            if let Some(error) = &adding.error {
                failure(ui, error);
            }
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                let cancel = ui.button(text.get("basket.actions.cancel")).outline();
                cancelled = cancel.disabled(busy).clicked();
                let count = adding.picked.len();
                let label = match count {
                    0 => t("add_tracks_confirm"),
                    _ => format!("{} ({count})", t("add_tracks_confirm")),
                };
                let add = ui.button(label).primary().loading(busy);
                if add.disabled(count == 0).clicked() {
                    actions.push(Action::Curate(Curate::Add));
                }
            });
        });
    });
    closed || cancelled
}

fn found(ui: &mut Ui<'_>, adding: &mut Adding, text: &Strings) {
    let Some(shown) = &adding.shown else { return };
    if shown.is_empty() {
        return none(ui, &text.get("playlist.curation.no_search_results"));
    }
    if adding.truncated {
        let values = [("count", &*MOST_FOUND.to_string())];
        let words = text.with("playlist.curation.search_truncated", &values);
        ui.text(words).text_size(14).text_color(theme::INK_DIM);
    }
    let mut pressed = None;
    let list = ui.list(shown.len()).fill().row_height(52);
    list.show(|ui, row| {
        let track = &shown[row];
        let mut picked = adding.picked.contains(&track.id);
        ui.key((&track.id, row), |ui| {
            let ground = theme::PRIMARY.alpha(if picked { 0.08 } else { 0.0 });
            let line = ui.row().w_fill().h(50).px(8).gap(8).items_center();
            let line = line.bg(ground).rounded(3);
            let line = line.hover(|style| style.bg(theme::FILL_HOVER));
            let (changed, line) = line.children_with_response(|ui| {
                let check = ui.checkbox(&mut picked, "").aria_label(track.about());
                let changed = check.disabled(adding.busy).changed();
                ui.column().w_fill().min_w(0).children(|ui| {
                    ui.text(&track.title).text_size(14).truncate();
                    let about = format!("{} · {}", track.artist, track.album);
                    let about = ui.text(about).text_size(12).truncate();
                    about.text_color(theme::INK_DIM);
                });
                changed
            });
            if changed || (line.clicked() && !adding.busy) {
                pressed = Some(track.id.clone());
            }
        });
    });
    if let Some(id) = pressed {
        adding.pick(&id);
    }
}
