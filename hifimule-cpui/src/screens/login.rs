//! The form that signs in to a server, in a window of its own at first and in a dialog later.

use cpui::{Gradient, IconName, Ui};

use super::{Action, dialog, icon_picker};
use crate::state::login::{Login, Provider, Purpose, Step, sends_cleartext};
use crate::state::servers::{NAME_LENGTH, type_label};
use crate::text::Strings;
use crate::theme;
use crate::widgets::failure::failure;

pub const DIALOG: &str = "login";

/// The whole window, while no server is known.
pub fn first_login(ui: &mut Ui<'_>, login: &mut Login, text: &Strings, actions: &mut Vec<Action>) {
    let ground = Gradient::linear(45.0, theme::APP_BG_START, theme::APP_BG_END);
    ui.scroll().fill().bg_gradient(ground).children(|ui| {
        ui.column().w_fill().p(32).items_center().children(|ui| {
            let card = ui.column().w(400).bg(theme::SURFACE).rounded(8);
            card.border(1, theme::BORDER).children(|ui| {
                ui.row().w_fill().py(12).justify_center().children(|ui| {
                    ui.heading(text.get("login.title")).text_size(20);
                });
                super::rule(ui, theme::BORDER);
                let body = ui.column().w_fill().p(20);
                body.children(|ui| form(ui, login, text, actions));
            });
        });
    });
}

pub fn login_dialog(ui: &mut Ui<'_>, login: &mut Login, text: &Strings, actions: &mut Vec<Action>) {
    let again = matches!(login.purpose, Purpose::Renew { .. });
    let title = text.get(if again {
        "login.reauth_title"
    } else {
        "serverHub.add"
    });
    let busy = login.busy;
    let closed = dialog(ui, DIALOG, &title, busy, |ui| {
        ui.column().w_fill().gap(16).children(|ui| {
            if again {
                warning(ui, &text.get("login.reauth_hint"));
            }
            form(ui, login, text, actions);
        });
    });
    if closed {
        actions.push(Action::CloseLogin);
    }
}

fn warning(ui: &mut Ui<'_>, message: &str) {
    ui.alert(message).warning();
}

fn form(ui: &mut Ui<'_>, login: &mut Login, text: &Strings, actions: &mut Vec<Action>) {
    ui.column()
        .w_fill()
        .gap(16)
        .children(|ui| match login.step {
            Step::Form => account(ui, login, text, actions),
            Step::Choose { .. } => libraries(ui, login, text, actions),
        });
}

fn account(ui: &mut Ui<'_>, login: &mut Login, text: &Strings, actions: &mut Vec<Action>) {
    let mut entered = false;
    let busy = login.busy;
    if login.password_only() {
        ui.text(text.get("login.audiobookshelf.reauth_password_only"));
    } else {
        let providers = [
            (Provider::Auto, text.get("login.provider_auto")),
            (Provider::Jellyfin, "Jellyfin".to_owned()),
            (Provider::Subsonic, "Subsonic / OpenSubsonic".to_owned()),
            (Provider::Audiobookshelf, "Audiobookshelf".to_owned()),
        ];
        ui.field(text.get("login.provider"))
            .required()
            .children(|ui| {
                let select = ui.select(&mut login.provider, &providers).w_fill();
                if select.disabled(busy).changed() {
                    actions.push(Action::LoginProvider);
                }
            });
        let known = matches!(login.purpose, Purpose::Renew { .. });
        ui.field(text.get("login.server_url"))
            .required()
            .children(|ui| {
                let input = ui.text_input(&mut login.url).w_fill();
                let input = input.placeholder(text.get("login.server_url_placeholder"));
                let input = if known { input.read_only() } else { input };
                let input = input.disabled(busy).response();
                if input.changed() {
                    actions.push(Action::LoginUrl);
                }
                entered |= input.submitted();
                if let Some(found) = &login.detected {
                    ui.badge(type_label(found, None, text)).primary();
                }
            });
        ui.field(text.get("login.username"))
            .required()
            .children(|ui| {
                let input = ui.text_input(&mut login.username).w_fill();
                entered |= input.disabled(busy).submitted();
            });
    }
    if sends_cleartext(&login.url) {
        warning(ui, &text.get("login.cleartext_warning"));
    }
    ui.field(text.get("login.password"))
        .required()
        .children(|ui| {
            let input = ui.text_input(&mut login.password).password().revealable();
            entered |= input.w_fill().disabled(busy).submitted();
        });
    if login.names_server() {
        ui.field(text.get("login.server_name")).children(|ui| {
            let input = ui.text_input(&mut login.name).max_length(NAME_LENGTH);
            entered |= input.w_fill().disabled(busy).submitted();
        });
        ui.field(text.get("login.server_icon")).children(|ui| {
            login.icon_edited |= icon_picker(ui, &mut login.icon);
        });
    }
    error(ui, login);
    let connect = ui.button(text.get("login.connect")).primary().w_fill();
    if connect.loading(busy).clicked() || entered {
        actions.push(Action::LoginSubmit);
    }
}

fn error(ui: &mut Ui<'_>, login: &Login) {
    if let Some(error) = &login.error {
        failure(ui, error);
    }
}

/// Which library of an Audiobookshelf account to add.
fn libraries(ui: &mut Ui<'_>, login: &mut Login, text: &Strings, actions: &mut Vec<Action>) {
    let busy = login.busy;
    let Step::Choose {
        libraries, choice, ..
    } = &mut login.step
    else {
        return;
    };
    let none = libraries.is_empty();
    if none {
        warning(ui, &text.get("login.audiobookshelf.empty"));
    } else {
        ui.heading(text.get("login.audiobookshelf.choose_library"));
        ui.text(text.get("login.audiobookshelf.choose_library_hint"));
        let label = text.get("login.audiobookshelf.library_label");
        ui.radio_group(choice).aria_label(label).children(|group| {
            for library in &*libraries {
                let role = text.get(if library.role == "podcast" {
                    "login.audiobookshelf.role_podcasts"
                } else {
                    "login.audiobookshelf.role_books"
                });
                let name = format!("{} · {role}", library.name);
                group.item(library.choice_id.clone(), name);
            }
        });
    }
    error(ui, login);
    ui.row().w_fill().gap(8).justify_end().children(|ui| {
        let back = ui.button(text.get("login.audiobookshelf.back")).outline();
        if back.icon(IconName::ArrowLeft).disabled(busy).clicked() {
            actions.push(Action::LoginBack);
        }
        if !none {
            let add = ui.button(text.get("login.audiobookshelf.add_library"));
            if add.primary().loading(busy).clicked() {
                actions.push(Action::LoginCommit);
            }
        }
    });
}
