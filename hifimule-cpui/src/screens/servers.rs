//! The servers: which one is browsed, their settings, and their removal.

use cpui::{Align, IconName, Side, Sizing, Theme, Ui};

use super::{Action, dialog, icon_picker, server_icon};
use crate::state::servers::{NAME_LENGTH, Server, Servers};
use crate::text::Strings;
use crate::theme;
use crate::widgets::failure::failure;
use crate::widgets::press::under;

pub const EDIT_DIALOG: &str = "edit-server";
pub const REMOVE_DIALOG: &str = "remove-server";

/// The settings of a server, being edited.
#[derive(Debug, Clone)]
pub struct Edit {
    pub server: Server,
    pub name: String,
    pub icon: String,
    pub transcoding: String,
    pub busy: bool,
    pub error: Option<String>,
}

/// A server about to be removed.
#[derive(Debug, Clone)]
pub struct Removal {
    pub server: Server,
    pub busy: bool,
}

impl Edit {
    pub fn new(server: &Server, text: &Strings) -> Edit {
        let transcoding = server.transcoding_location.as_deref();
        Edit {
            name: server.label(text),
            icon: server.icon().to_owned(),
            transcoding: transcoding.unwrap_or("server").to_owned(),
            server: server.clone(),
            busy: false,
            error: None,
        }
    }
}

/// The button that names the server browsed, and the list under it.
pub fn server_hub(
    ui: &mut Ui<'_>,
    servers: &Servers,
    refresh_failed: bool,
    busy: bool,
    whole_line: bool,
    text: &Strings,
    actions: &mut Vec<Action>,
) {
    let current = servers.current();
    let (label, icon) = match current {
        Some(server) => (server.label(text), server_icon(server.icon())),
        None => (text.get("serverHub.none_selected"), IconName::HardDrive),
    };
    let window = ui.window_size().0;
    let width = if window <= 1120.0 {
        (window * 0.36).min(320.0)
    } else {
        (window * 0.42).min(380.0)
    };
    let small = Theme {
        control_height: 28.0,
        font_size: 12.5,
        surface: theme::CHIP_BG,
        foreground: theme::INK_DIM,
        ..ui.theme()
    };
    let chip = ui.with_theme(small, |ui| {
        let chip = ui.button(label).outline().icon(icon);
        let chip = if whole_line {
            chip.w_fill()
        } else {
            chip.w(width)
        };
        let chip = chip.icon_end(IconName::ChevronDown).loading(busy);
        let chip = chip.when_some(current.map(|server| server.detail(text)), |chip, detail| {
            chip.tooltip(detail)
        });
        chip.response()
    });
    let list = ui
        .popover(&chip)
        .side(Side::Bottom)
        .align(Align::End)
        .w(430);
    list.children(|ui| {
        ui.column().w_fill().gap(4).children(|ui| {
            for server in &servers.list {
                ui.key(&server.id, |ui| row(ui, server, servers, text, actions));
            }
            if refresh_failed {
                let retry = ui.button(text.get("serverHub.refresh_failed"));
                if retry.ghost().icon(IconName::Refresh).w_fill().clicked() {
                    actions.push(Action::RefreshServers);
                }
            } else if servers.list.is_empty() {
                ui.text(text.get("serverHub.empty")).muted();
            }
            super::rule(ui, theme::BORDER_SOFT);
            let add = ui.button(text.get("serverHub.add")).ghost().w_fill();
            if add.icon(IconName::Plus).clicked() {
                actions.push(Action::AddServer);
                ui.close_popover();
            }
            if current.is_some() {
                let leave = ui.button(text.get("ui.logout")).ghost().w_fill();
                if leave.icon(IconName::LogOut).clicked() {
                    actions.push(Action::Logout);
                    ui.close_popover();
                }
            }
        });
    });
}

fn row(
    ui: &mut Ui<'_>,
    server: &Server,
    servers: &Servers,
    text: &Strings,
    actions: &mut Vec<Action>,
) {
    let current = servers.selected.as_ref() == Some(&server.id);
    let label = server.label(text);
    let ground = theme::ACCENT.alpha(if current { 0.1 } else { 0.0 });
    let row = ui.row().w_fill().p(6).gap(8).items_center().rounded(4);
    let row = row.bg(ground).hover(|style| style.bg(theme::FILL_HOVER));
    let (pressed, row) = row.children_with_response(|ui| {
        ui.icon(server_icon(server.icon())).size(18);
        let pressed = ui.stack().w_fill().children(|ui| {
            let pressed = under(ui, &label, Sizing::Grow(1.0), 38.0);
            ui.column().w_fill().children(|ui| {
                ui.text(&label).text_size(14.4).font_semibold().truncate();
                let detail = ui.text(server.detail(text)).text_size(12);
                detail.text_color(theme::INK_DIM).truncate();
            });
            pressed
        });
        if current {
            ui.icon(IconName::Check).size(16).text_color(theme::ACCENT);
        }
        for (key, icon, action) in [
            (
                "serverHub.edit",
                IconName::Edit,
                Action::EditServer(server.id.clone()),
            ),
            (
                "serverHub.remove",
                IconName::Trash,
                Action::RemoveServer(server.id.clone()),
            ),
        ] {
            let name = format!("{} — {label}", text.get(key));
            let button = ui.button(&name).icon(icon).icon_only().small().ghost();
            if button.tooltip(&name).clicked() {
                actions.push(action);
                ui.close_popover();
            }
        }
        pressed
    });
    if pressed || row.clicked() {
        if !current {
            actions.push(Action::SelectServer(server.id.clone()));
        }
        ui.close_popover();
    }
}

/// Returns true when the dialog is closed without saving.
pub fn edit_dialog(
    ui: &mut Ui<'_>,
    edit: &mut Edit,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let mut cancelled = false;
    let title = text.get("serverHub.identity_title");
    let busy = edit.busy;
    let closed = dialog(ui, EDIT_DIALOG, &title, busy, |ui| {
        ui.column().w_fill().gap(16).children(|ui| {
            ui.text(edit.server.detail(text)).muted();
            let mut entered = false;
            ui.field(text.get("serverHub.identity_name"))
                .children(|ui| {
                    let input = ui.text_input(&mut edit.name).max_length(NAME_LENGTH);
                    entered = input.w_fill().disabled(busy).submitted();
                });
            ui.field(text.get("serverHub.identity_icon"))
                .children(|ui| {
                    icon_picker(ui, &mut edit.icon);
                });
            let places = [
                (
                    "server".to_owned(),
                    text.get("serverHub.transcoding_server"),
                ),
                ("local".to_owned(), text.get("serverHub.transcoding_local")),
            ];
            let field = ui.field(text.get("serverHub.transcoding_location"));
            let field = field.description(text.get("serverHub.transcoding_help"));
            field.children(|ui| {
                ui.select(&mut edit.transcoding, &places)
                    .w_fill()
                    .disabled(busy);
            });
            if let Some(error) = &edit.error {
                failure(ui, error);
            }
            let (cancel, save) = buttons(ui, text, "basket.actions.save", false, busy);
            cancelled = cancel;
            if save || entered {
                actions.push(Action::SaveServer);
            }
        });
    });
    closed || cancelled
}

/// The two buttons at the end of a dialog: whether it is cancelled, and whether it is confirmed.
pub fn buttons(
    ui: &mut Ui<'_>,
    text: &Strings,
    confirm: &str,
    danger: bool,
    busy: bool,
) -> (bool, bool) {
    ui.row().w_fill().gap(8).justify_end().children(|ui| {
        let cancel = ui.button(text.get("basket.actions.cancel")).outline();
        let cancel = cancel.disabled(busy).clicked();
        let button = ui.button(text.get(confirm)).loading(busy);
        let button = if danger {
            button.danger()
        } else {
            button.primary()
        };
        (cancel, button.clicked())
    })
}

/// Returns true when the dialog is closed without removing.
pub fn remove_dialog(
    ui: &mut Ui<'_>,
    removal: &Removal,
    selected: bool,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let mut cancelled = false;
    let title = text.get("serverHub.remove_title");
    let closed = dialog(ui, REMOVE_DIALOG, &title, removal.busy, |ui| {
        ui.column().w_fill().gap(16).children(|ui| {
            if selected {
                ui.alert(text.get("serverHub.remove_selected_warning"))
                    .warning();
            }
            let server = removal.server.label(text);
            ui.text(text.with("serverHub.remove_confirm", &[("server", &server)]));
            let (cancel, remove) = buttons(ui, text, "serverHub.remove", true, removal.busy);
            cancelled = cancel;
            if remove {
                actions.push(Action::ConfirmRemoval);
            }
        });
    });
    closed || cancelled
}
