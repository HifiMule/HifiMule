//! The dialogs of one device: setting it up, its settings, and looking through its music.

use cpui::{IconName, Ui};

use super::basket::device_icon;
use super::servers::buttons;
use super::{Action, dialog, pick_icon};
use crate::state::devices::{Mode, Rockbox};
use crate::state::profiles::{Profile, SIZES};
use crate::state::scan::{Scan, Stage as ScanStage};
use crate::state::setup::{Form, ICONS, Purpose, Setup, Stage};
use crate::text::Strings;
use crate::theme;
use crate::widgets::failure::failure;
use crate::widgets::fold::fold;

pub const DIALOG: &str = "device";
pub const SCAN_DIALOG: &str = "music-scan";

const NAME_LENGTH: usize = 40;
/// The fields scroll, so that the buttons under them are always there.
const FIELDS: f32 = 620.0;
/// What the dialog takes beside its fields.
const AROUND: f32 = 200.0;
/// Entries of the list of profiles that are none.
const CUSTOM: &str = "\0custom";
const SYSTEM: &str = "\0system";
const EDIT: &str = "\0edit";
const NEW: &str = "\0new";

pub fn setup_dialog(ui: &mut Ui<'_>, setup: &mut Setup, text: &Strings, actions: &mut Vec<Action>) {
    let new = setup.is_new();
    let title = text.get(if new {
        "device.init.title"
    } else {
        "basket.device.settings"
    });
    let busy = setup.is_busy();
    let mut close = false;
    let closed = dialog(ui, DIALOG, &title, busy, |ui| {
        ui.column()
            .w_fill()
            .gap(16)
            .children(|ui| match &setup.stage {
                Stage::Loading { .. } => waiting(ui, &text.get("device.init.loading")),
                Stage::Sending if new => waiting(ui, &text.get("device.init.submitting")),
                Stage::Unreadable(error) => {
                    let error = [("message", &**error)];
                    failure(ui, text.with("device.init.load_error", &error));
                    close = again(ui, text, actions);
                }
                Stage::SignedOut => {
                    ui.alert(text.get("device.init.login_required")).warning();
                    close = again(ui, text, actions);
                }
                Stage::Failed(error) => {
                    failure(ui, text.get("device.init.failed"));
                    ui.text(error).selectable();
                    close = again(ui, text, actions);
                }
                Stage::Warned(warning) => {
                    ui.alert(warning).warning();
                    ui.row().w_fill().justify_end().children(|ui| {
                        let done = ui.button(text.get("device.scan.done")).primary();
                        close = done.clicked();
                    });
                }
                Stage::Editing | Stage::Sending => {
                    let Some(form) = &mut setup.form else { return };
                    close = form_fields(
                        ui,
                        form,
                        (&setup.user, setup.error.as_deref()),
                        busy,
                        text,
                        actions,
                    );
                }
            });
    });
    if closed || close {
        actions.push(Action::CloseSetup);
    }
}

fn waiting(ui: &mut Ui<'_>, words: &str) {
    ui.row()
        .w_fill()
        .py(24)
        .gap(12)
        .justify_center()
        .items_center()
        .children(|ui| {
            ui.spinner();
            ui.text(words).muted();
        });
}

/// Returns true when the dialog is to be closed rather than tried again.
fn again(ui: &mut Ui<'_>, text: &Strings, actions: &mut Vec<Action>) -> bool {
    ui.row().w_fill().gap(8).justify_end().children(|ui| {
        let dismiss = ui.button(text.get("basket.actions.dismiss")).outline();
        let dismiss = dismiss.clicked();
        let retry = ui.button(text.get("repair.retry")).primary();
        if retry.clicked() {
            actions.push(Action::RetrySetup);
        }
        dismiss
    })
}

/// Returns true when the dialog is cancelled.
fn form_fields(
    ui: &mut Ui<'_>,
    form: &mut Form,
    (user, error): (&str, Option<&str>),
    busy: bool,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let new = form.is_new();
    let height = FIELDS.min(ui.window_size().1 - AROUND);
    ui.scroll().w_fill().h(height).children(|ui| {
        let column = ui.column().w_fill().pr(12).gap(16).disabled(busy);
        column.children(|ui| fields(ui, form, user, text, actions));
    });
    if let Some(error) = error {
        failure(ui, error);
    }
    let confirm = if new {
        "device.init.confirm"
    } else {
        "basket.actions.save"
    };
    let ready = form.is_ready();
    let (cancel, confirm) = buttons_when(ui, text, confirm, ready, busy);
    if confirm {
        actions.push(Action::SendSetup);
    }
    cancel
}

fn fields(ui: &mut Ui<'_>, form: &mut Form, user: &str, text: &Strings, actions: &mut Vec<Action>) {
    let new = form.is_new();
    if new {
        ui.text(text.get("device.init.intro")).muted();
    }
    let name = text.get(if new {
        "device.init.name"
    } else {
        "basket.device.name"
    });
    let field = ui.field(name);
    let field = field.when(new, |field| {
        field
            .required()
            .description(text.get("device.init.name_hint"))
    });
    field.children(|ui| {
        let input = ui
            .text_input(&mut form.name)
            .w_fill()
            .max_length(NAME_LENGTH);
        input
            .placeholder(text.get("device.init.default_name"))
            .clearable();
    });
    let icon = text.get(if new {
        "device.init.icon"
    } else {
        "basket.device.icon"
    });
    ui.field(icon).children(|ui| {
        pick_icon(ui, &mut form.icon, &ICONS, |id, key| {
            (device_icon(Some(id)), text.get(key))
        });
    });
    profile(ui, form, text, actions);
    keeping(ui, form, text, actions);
    let over_mtp = matches!(form.purpose, Purpose::Change { over_mtp: true, .. });
    mode(ui, form, over_mtp, text);
    // An iPod has its own places for everything, and a library of its own.
    if form.values.mode != Mode::Apple {
        folders(ui, form, text);
        let reconcile = text.get("basket.device.reconcile_before_sync");
        ui.checkbox(&mut form.reconcile, reconcile);
        hint(ui, &text.get("basket.device.reconcile_hint"));
        ui.checkbox(&mut form.values.artwork, text.get("basket.device.artwork"));
        hint(ui, &text.get("basket.device.artwork_hint"));
        if form.values.artwork {
            artwork_size(ui, &mut form.values.artwork_size, &SIZES, text);
        }
        let rockbox = &mut form.values.rockbox;
        let open = &mut form.rockbox_open;
        rockbox_fields(ui, rockbox, open, false, over_mtp, text);
    }
    if matches!(form.purpose, Purpose::Change { stranger: true, .. }) {
        let label = text.get("basket.device.allow_scrobbling");
        ui.checkbox(&mut form.scrobble, label);
    }
    if new {
        let area = ui.row().w_fill().p(12).gap(8).rounded(8).items_center();
        area.bg(theme::FILL).children(|ui| {
            ui.icon(IconName::User).size(16).text_color(theme::INK_DIM);
            ui.column().w_fill().children(|ui| {
                hint(ui, &text.get("device.init.linked_profile"));
                ui.text(user).truncate();
            });
        });
    }
}

fn buttons_when(
    ui: &mut Ui<'_>,
    text: &Strings,
    confirm: &str,
    ready: bool,
    busy: bool,
) -> (bool, bool) {
    if ready {
        return buttons(ui, text, confirm, false, busy);
    }
    ui.row().w_fill().gap(8).justify_end().children(|ui| {
        let cancel = ui.button(text.get("basket.actions.cancel")).outline();
        let cancel = cancel.clicked();
        ui.button(text.get(confirm)).primary().disabled(true);
        (cancel, false)
    })
}

/// The size of thumbnails. Returns whether another was chosen.
pub(super) fn artwork_size(ui: &mut Ui<'_>, size: &mut u32, sizes: &[u32], text: &Strings) -> bool {
    let choices: Vec<_> = sizes
        .iter()
        .map(|size| (*size, pixels(*size, text)))
        .collect();
    let field = ui.field(text.get("artwork_size.label"));
    field
        .description(text.get("artwork_size.help"))
        .children(|ui| ui.select(size, &choices).w_fill().changed())
}

pub(super) fn pixels(size: u32, text: &Strings) -> String {
    text.with("cover_size.pixels", &[("size", &size.to_string())])
}

pub(super) fn hint(ui: &mut Ui<'_>, words: &str) {
    ui.text(words).text_size(12).text_color(theme::INK_DIM);
}

/// The profiles under what they are, then what can be done about them.
fn choices(profiles: &[Profile], text: &Strings) -> Vec<(String, String)> {
    let mut choices = Vec::new();
    for (heading, key, system) in [
        (CUSTOM, "profiles.custom", false),
        (SYSTEM, "profiles.system", true),
    ] {
        let group = profiles.iter().filter(|profile| profile.system == system);
        let mut group = group
            .map(|profile| (profile.id.clone(), profile.name.clone()))
            .peekable();
        if group.peek().is_some() {
            choices.push((heading.into(), text.get(key)));
            choices.extend(group);
        }
    }
    choices.push((EDIT.into(), text.get("profiles.edit_selected")));
    choices.push((NEW.into(), text.get("profiles.new")));
    choices
}

fn profile(ui: &mut Ui<'_>, form: &mut Form, text: &Strings, actions: &mut Vec<Action>) {
    let choices = choices(&form.profiles, text);
    let mut picked = form.profile.clone();
    let label = text.get("basket.device.transcoding_profile");
    let field = ui.field(label).description(form.description());
    let changed = field.children(|ui| {
        let select = ui.select(&mut picked, &choices).w_fill();
        select
            .disabled_options(&[CUSTOM.into(), SYSTEM.into()])
            .changed()
    });
    if changed {
        match &*picked {
            EDIT => actions.push(Action::EditProfile(form.profile.clone())),
            NEW => actions.push(Action::NewProfile(form.profile.clone())),
            CUSTOM | SYSTEM => {}
            _ => form.choose(picked),
        }
    }
}

/// What the player's firmware expects. Choosing Rockbox is also what keeps its database.
fn mode(ui: &mut Ui<'_>, form: &mut Form, over_mtp: bool, text: &Strings) {
    let mut modes = vec![
        (Mode::Default, text.get("device.mode.default")),
        (Mode::Rockbox, text.get("device.mode.rockbox")),
    ];
    if form.apple {
        modes.push((Mode::Apple, text.get("device.mode.apple")));
    }
    let help = text.get(match form.values.mode {
        Mode::Default => "device.mode.default_help",
        Mode::Rockbox => "device.mode.rockbox_help",
        Mode::Apple => "device.mode.apple_help",
    });
    let field = ui.field(text.get("device.mode.label")).description(help);
    field.children(|ui| {
        let select = ui.select(&mut form.values.mode, &modes).w_fill();
        let off: &[Mode] = if over_mtp { &[Mode::Rockbox] } else { &[] };
        if select.disabled_options(off).changed() {
            form.follow_mode();
        }
    });
}

/// Declaring that the files on the device are the originals.
fn keeping(ui: &mut Ui<'_>, form: &mut Form, text: &Strings, actions: &mut Vec<Action>) {
    if !form.can_keep() {
        return;
    }
    let area = ui
        .column()
        .w_fill()
        .p(12)
        .gap(12)
        .rounded(8)
        .bg(theme::FILL);
    area.children(|ui| {
        hint(ui, &text.get("basket.device.profile_recovery_description"));
        let label = text.get("basket.device.profile_recovery_confirmation");
        ui.checkbox(&mut form.originals, label);
        let keep = ui.button(text.get("basket.device.profile_recovery_action"));
        if keep.outline().small().disabled(!form.originals).clicked() {
            actions.push(Action::KeepFiles);
        }
    });
}

fn folders(ui: &mut Ui<'_>, form: &mut Form, text: &Strings) {
    let inherit = "basket.device.media_folder_inherit";
    let (music, playlists) = if form.is_new() {
        (
            ("device.init.music_folder", "device.init.music_placeholder"),
            (
                "device.init.playlist_folder",
                "device.init.playlist_placeholder",
            ),
        )
    } else {
        (
            ("basket.device.music_folder", ""),
            ("basket.device.playlist_folder", ""),
        )
    };
    let new = form.is_new();
    let values = &mut form.values;
    let beside = values.music.clone();
    for (value, (label, placeholder)) in [
        (&mut values.music, music),
        (
            &mut values.audiobooks,
            ("basket.device.audiobook_folder", inherit),
        ),
        (
            &mut values.podcasts,
            ("basket.device.podcast_folder", inherit),
        ),
        (&mut values.playlists, playlists),
    ] {
        let is_music = label == music.0;
        let placeholder = match placeholder {
            "" if is_music => String::new(),
            // Playlists go where the music is.
            "" => beside.clone(),
            key => text.get(key),
        };
        let field = ui.field(text.get(label));
        let field = field.when(new && is_music, |field| {
            field.description(text.get("device.init.music_hint"))
        });
        field.children(|ui| {
            ui.text_input(value).w_fill().placeholder(placeholder);
        });
    }
}

/// `switch` shows whether the database is kept. For a device, its mode tells.
pub(super) fn rockbox_fields(
    ui: &mut Ui<'_>,
    rockbox: &mut Rockbox,
    open: &mut bool,
    switch: bool,
    disabled: bool,
    text: &Strings,
) {
    fold(ui, text.get("rockbox.title"), Some(open), |ui| {
        ui.column()
            .w_fill()
            .gap(12)
            .disabled(disabled)
            .children(|ui| {
                hint(ui, &text.get("rockbox.help"));
                if switch {
                    ui.checkbox(&mut rockbox.enabled, text.get("rockbox.maintain"));
                }
                ui.checkbox(&mut rockbox.import_ratings, text.get("rockbox.ratings"));
                hint(ui, &text.get("rockbox.ratings_help"));
                ui.field(text.get("rockbox.format")).children(|ui| {
                    let formats = [
                        ("4.0".to_owned(), "Rockbox 4.0"),
                        ("3.15".to_owned(), "Rockbox 3.15"),
                    ];
                    ui.select(&mut rockbox.format, &formats).w_fill();
                });
                let field = ui.field(text.get("rockbox.prefix"));
                field
                    .description(text.get("rockbox.prefix_help"))
                    .children(|ui| {
                        ui.text_input(&mut rockbox.path_prefix).w_fill();
                    });
            });
    });
}

pub fn scan_dialog(ui: &mut Ui<'_>, scan: &Scan, text: &Strings, actions: &mut Vec<Action>) {
    // It asks something that has to be answered.
    dialog(
        ui,
        SCAN_DIALOG,
        &text.get("device.scan.title"),
        true,
        |ui| {
            ui.column()
                .w_fill()
                .gap(16)
                .children(|ui| match &scan.stage {
                    ScanStage::Asking => asking(ui, scan, text, actions),
                    ScanStage::Running => running(ui, scan, text, actions),
                    ScanStage::Done(summary) => {
                        ui.text(summary);
                        trouble(ui, scan);
                        ui.row().w_fill().justify_end().children(|ui| {
                            let done = ui.button(text.get("device.scan.done")).primary();
                            if done.loading(scan.waiting).clicked() {
                                actions.push(Action::FinishScan);
                            }
                        });
                    }
                });
        },
    );
}

fn trouble(ui: &mut Ui<'_>, scan: &Scan) {
    if let Some(error) = &scan.error {
        failure(ui, error);
    }
}

fn asking(ui: &mut Ui<'_>, scan: &Scan, text: &Strings, actions: &mut Vec<Action>) {
    ui.text(text.get("device.scan.prompt"));
    ui.text(text.get("device.scan.ownership")).muted();
    trouble(ui, scan);
    ui.row().w_fill().gap(8).justify_end().children(|ui| {
        if scan.stuck {
            let dismiss = ui.button(text.get("basket.actions.dismiss")).ghost();
            if dismiss.disabled(scan.waiting).clicked() {
                actions.push(Action::CloseScan);
            }
        }
        let skip = ui.button(text.get("device.scan.skip")).outline();
        if skip.loading(scan.waiting).clicked() {
            actions.push(Action::CancelScan);
        }
        let start = ui.button(text.get("device.scan.start")).primary();
        if start.disabled(scan.waiting).clicked() {
            actions.push(Action::StartScan);
        }
    });
}

fn running(ui: &mut Ui<'_>, scan: &Scan, text: &Strings, actions: &mut Vec<Action>) {
    let words = if scan.is_cancelling() {
        text.get("device.scan.cancelling")
    } else if let Some((done, total)) = scan.progress {
        let (done, total) = (done.to_string(), total.to_string());
        text.with(
            "device.scan.progress",
            &[("count", &done), ("total", &total)],
        )
    } else {
        text.get("device.scan.scanning")
    };
    ui.text(words);
    let part = scan.progress.filter(|(_, total)| *total > 0);
    let part = part.map(|(done, total)| (done as f64 / total as f64).min(1.0));
    ui.progress(part).w_fill();
    if scan.is_stale() {
        ui.alert(text.get("device.scan.stale")).warning();
    }
    trouble(ui, scan);
    ui.row().w_fill().justify_end().children(|ui| {
        let cancel = ui.button(text.get("device.scan.cancel")).outline();
        if cancel.disabled(scan.is_cancelling()).clicked() {
            actions.push(Action::CancelScan);
        }
    });
}
