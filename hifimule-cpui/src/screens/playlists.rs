//! Adding items to a playlist: one of the server's, or a new one.

use cpui::{IconName, Ui};

use super::servers::buttons;
use super::{Action, dialog};
use crate::text::Strings;
use crate::widgets::failure::failure;

pub const DIALOG: &str = "playlist";
pub const SAVE_DIALOG: &str = "save-playlist";

/// The basket on its way to becoming a playlist.
#[derive(Debug, Clone)]
pub struct SaveAs {
    pub items: Vec<String>,
    /// Whose items they are.
    pub server: String,
    /// Its name, if the basket holds items of others too: they stay out.
    pub others: Option<String>,
    /// Auto-fill adds tracks that are not known yet.
    pub fills: bool,
    pub name: String,
    pub busy: bool,
    pub error: Option<String>,
}

/// Returns true when the dialog is closed.
pub fn save_dialog(
    ui: &mut Ui<'_>,
    state: &mut SaveAs,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let mut cancelled = false;
    let title = text.get("basket.playlist.create_title");
    let busy = state.busy;
    let closed = dialog(ui, SAVE_DIALOG, &title, busy, |ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            if let Some(server) = &state.others {
                ui.alert(text.with("basket.playlist.cross_server_notice", &[("server", server)]));
            }
            if state.fills {
                ui.alert(text.get("basket.playlist.auto_fill_notice"));
            }
            let count = state.items.len().to_string();
            ui.text(text.with("basket.playlist.item_count", &[("count", &count)]))
                .muted();
            let mut entered = false;
            let field = ui.field(text.get("basket.playlist.name_label")).required();
            field.children(|ui| {
                let input = ui.text_input(&mut state.name).w_fill().autofocus();
                let input = input.placeholder(text.get("basket.playlist.name_placeholder"));
                entered = input.disabled(busy).submitted();
            });
            if let Some(error) = &state.error {
                failure(ui, error);
            }
            let (cancel, create) = buttons(ui, text, "basket.playlist.create_btn", false, busy);
            cancelled = cancel;
            if create || entered {
                actions.push(Action::ConfirmSaveAs);
            }
        });
    });
    closed || cancelled
}

/// The items on their way to a playlist.
#[derive(Debug, Clone)]
pub struct ToPlaylist {
    pub items: Vec<String>,
    /// The server's playlists: id and name. `None` while they load.
    pub playlists: Option<Vec<(String, String)>>,
    /// The name of the playlist to make, once that is chosen.
    pub name: Option<String>,
    pub proposed: String,
    /// The rows checked are done with when this is.
    pub from_selection: bool,
    pub busy: bool,
    pub error: Option<String>,
}

/// Returns true when the dialog is closed.
pub fn playlist_dialog(
    ui: &mut Ui<'_>,
    state: &mut ToPlaylist,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let mut cancelled = false;
    let title = text.get(if state.name.is_some() {
        "library.context.create_playlist_title"
    } else {
        "playlist.context.pick_playlist_title"
    });
    let busy = state.busy;
    let closed = dialog(ui, DIALOG, &title, busy, |ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            if state.name.is_none() {
                pick(ui, state, text, actions);
            } else {
                cancelled = create(ui, state, text, actions);
            }
        });
    });
    closed || cancelled
}

fn pick(ui: &mut Ui<'_>, state: &mut ToPlaylist, text: &Strings, actions: &mut Vec<Action>) {
    let new = ui.button(text.get("playlist.context.new_playlist"));
    let new = new.outline().w_fill().icon(IconName::Plus);
    if new.disabled(state.busy).clicked() {
        state.name = Some(state.proposed.clone());
        state.error = None;
    }
    match &state.playlists {
        None if state.error.is_none() => {
            ui.column().w_fill().py(16).items_center().children(|ui| {
                ui.spinner().aria_label(text.get("library.loading.pending"));
            });
        }
        None => {}
        Some(playlists) if playlists.is_empty() => {
            ui.text(text.get("playlist.context.no_playlists_yet"))
                .muted();
        }
        Some(playlists) => {
            let height = (playlists.len() as f32 * 44.0).min(320.0);
            ui.column().w_fill().h(height).children(|ui| {
                ui.list(playlists.len())
                    .fill()
                    .row_height(44)
                    .show(|ui, row| {
                        let (id, name) = &playlists[row];
                        let button = ui.key(id, |ui| {
                            let button = ui.button(name).ghost().w_fill();
                            button.disabled(state.busy).clicked()
                        });
                        if button {
                            actions.push(Action::PickPlaylist(id.clone()));
                        }
                    });
            });
        }
    }
    if let Some(error) = &state.error {
        failure(ui, error);
    }
}

fn create(
    ui: &mut Ui<'_>,
    state: &mut ToPlaylist,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let Some(name) = &mut state.name else {
        return false;
    };
    let mut entered = false;
    ui.field(text.get("basket.playlist.name_label"))
        .children(|ui| {
            let input = ui.text_input(name).w_fill().autofocus();
            let input = input.placeholder(text.get("basket.playlist.name_placeholder"));
            entered = input.disabled(state.busy).submitted();
        });
    if let Some(error) = &state.error {
        failure(ui, error);
    }
    let (cancel, create) = buttons(ui, text, "library.context.create_btn", false, state.busy);
    if create || entered {
        actions.push(Action::CreatePlaylist);
    }
    cancel
}
