//! The manager of device profiles: the list at the left, the profile picked beside it.

use cpui::{ButtonVariant, IconName, Theme, Ui};

use super::device::{artwork_size, hint, pixels, rockbox_fields};
use super::{Action, dialog, rule};
use crate::state::manager::{Manager, Next};
use crate::state::profiles::{self, BITRATE, FORMATS, LIMITS, Mode};
use crate::text::Strings;
use crate::theme;
use crate::widgets::failure::failure;
use crate::widgets::fold::fold;
use crate::widgets::long_button::{Look, long_button};

pub const DIALOG: &str = "profiles";
const DISCARD: &str = "discard-profile";
/// Wide enough for the longest name of the profiles that come with the daemon.
const LIST: f32 = 340.0;
/// The profile picked, and what is around it and the list.
const EDITOR: f32 = 620.0;
/// What stays visible of the window beside the manager.
const ASIDE: f32 = 40.0;
/// Beside the names, for the scroll bar.
const BAR: f32 = 12.0;

pub fn manager(ui: &mut Ui<'_>, manager: &mut Manager, text: &Strings, actions: &mut Vec<Action>) {
    if !ui.is_dialog_open(DIALOG) {
        ui.open_dialog(DIALOG);
    }
    // In a small window, the list gives way and its names take more lines.
    let width = (LIST + EDITOR).min(ui.window_size().0 - ASIDE);
    let sheet = ui.sheet(DIALOG).title(text.get("profiles.title"));
    let sheet = sheet.description(text.get("profiles.intro")).size(width);
    sheet.children(|ui| {
        ui.column().fill().gap(12).children(|ui| {
            if let Some(error) = &manager.error {
                failure(ui, error);
                let id = manager.id().to_owned();
                if !id.is_empty() || manager.profile.is_none() {
                    let reload = ui.button(text.get("profiles.reload")).outline().small();
                    if reload.disabled(manager.busy).clicked() {
                        actions.push(Action::Manage(Next::Open(id)));
                    }
                }
            }
            ui.row().fill().gap(20).children(|ui| {
                list(ui, manager, width - EDITOR, text, actions);
                ui.scroll().fill().children(|ui| {
                    ui.column().w_fill().pr(12).pb(12).gap(16).children(|ui| {
                        editor(ui, manager, text);
                    });
                });
            });
            rule(ui, theme::BORDER);
            footer(ui, manager, text, actions);
        });
    });
    if ui.dialog_dismissed(DIALOG) {
        ui.open_dialog(DIALOG);
        actions.push(Action::Manage(Next::Close));
    }
    discard(ui, manager, text, actions);
}

fn discard(ui: &mut Ui<'_>, manager: &Manager, text: &Strings, actions: &mut Vec<Action>) {
    let Some(next) = &manager.asking else {
        return ui.close_dialog(DISCARD);
    };
    let title = text.get("profiles.unsaved");
    let mut keep = false;
    let closed = dialog(ui, DISCARD, &title, false, |ui| {
        ui.column().w_fill().gap(16).children(|ui| {
            ui.text(text.get("profiles.discard_help"));
            ui.row().w_fill().gap(8).justify_end().children(|ui| {
                keep = ui.button(text.get("profiles.keep")).outline().clicked();
                let discard = ui.button(text.get("profiles.discard")).danger();
                if discard.clicked() {
                    actions.push(Action::Manage(next.clone()));
                }
            });
        });
    });
    if closed || keep {
        actions.push(Action::KeepEditing);
    }
}

fn list(ui: &mut Ui<'_>, manager: &Manager, width: f32, text: &Strings, actions: &mut Vec<Action>) {
    let names = Theme {
        font_size: 14.0,
        ..ui.theme()
    };
    ui.column().w(width).h_fill().gap(12).children(|ui| {
        let new = ui.button(text.get("profiles.new")).icon(IconName::Plus);
        if new.outline().w_fill().disabled(manager.busy).clicked() {
            actions.push(Action::Manage(Next::New));
        }
        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().pr(BAR).gap(4).children(|ui| {
                for (key, system) in [("profiles.custom", false), ("profiles.system", true)] {
                    let mut group = manager.list.iter();
                    if !group.any(|profile| profile.system == system) {
                        continue;
                    }
                    let heading = ui.text(text.get(key)).text_size(12).font_semibold();
                    heading.text_color(theme::INK_DIM);
                    for profile in manager.list.iter().filter(|p| p.system == system) {
                        let shown = !manager.creating && manager.id() == profile.id;
                        let row = ui.key(&profile.id, |ui| {
                            let kind = match shown {
                                true => ButtonVariant::Primary,
                                false => ButtonVariant::Ghost,
                            };
                            let look = Look {
                                at_start: true,
                                enabled: !manager.busy,
                                ..Look::new(kind)
                            };
                            ui.with_theme(names, |ui| {
                                long_button(ui, &profile.name, look, width - BAR)
                            })
                        });
                        if row && !shown {
                            actions.push(Action::Manage(Next::Open(profile.id.clone())));
                        }
                    }
                }
            });
        });
    });
}

fn editor(ui: &mut Ui<'_>, manager: &mut Manager, text: &Strings) {
    if manager.draft.is_none() {
        if manager.busy {
            super::waiting(ui, &text.get("profiles.loading"));
        }
        return;
    }
    let system = manager.is_system();
    let unsupported = manager.unsupported();
    let name = if manager.creating {
        manager
            .draft
            .as_ref()
            .map(|draft| draft.name.clone())
            .unwrap_or_default()
    } else {
        manager.name(text)
    };
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        ui.heading(name);
        ui.badge(text.get(if system {
            "profiles.system"
        } else {
            "profiles.custom"
        }));
    });
    if system {
        hint(ui, &text.get("profiles.system_help"));
    }
    if !unsupported.is_empty() {
        let rules = [("rules", &*unsupported.join(", "))];
        ui.alert(text.with("profiles.unsupported", &rules))
            .warning();
    }
    hint(ui, &manager.summary(text));
    let still = system || manager.busy;
    ui.column().w_fill().gap(16).disabled(still).children(|ui| {
        about(ui, manager, text);
        ui.column()
            .w_fill()
            .gap(16)
            .disabled(!unsupported.is_empty())
            .children(|ui| {
                audio(ui, manager, text);
            });
        covers(ui, manager, text);
        folders(ui, manager, text);
        let Some(draft) = &mut manager.draft else {
            return;
        };
        rockbox_fields(
            ui,
            &mut draft.rockbox,
            &mut manager.open[2],
            true,
            false,
            text,
        );
    });
    if let Some(usage) = manager.usage(text) {
        hint(ui, &usage);
    }
}

fn about(ui: &mut Ui<'_>, manager: &mut Manager, text: &Strings) {
    let shown = manager.is_system().then(|| {
        // The program's own are told in the language of the interface.
        let id = manager.id();
        manager
            .list
            .iter()
            .find(|profile| profile.id == id)
            .cloned()
    });
    let Some(draft) = &mut manager.draft else {
        return;
    };
    let mut told = shown
        .flatten()
        .map(|profile| (profile.name, profile.description));
    let (name, description) = match &mut told {
        Some((name, description)) => (name, description),
        None => (&mut draft.name, &mut draft.description),
    };
    ui.field(text.get("profiles.name"))
        .required()
        .children(|ui| {
            ui.text_input(name).w_fill().max_length(120);
        });
    ui.field(text.get("profiles.description")).children(|ui| {
        ui.textarea(description)
            .multiline(2)
            .max_length(2000)
            .w_fill();
    });
}

fn audio(ui: &mut Ui<'_>, manager: &mut Manager, text: &Strings) {
    let Some(draft) = &mut manager.draft else {
        return;
    };
    let audio = &mut draft.audio;
    let choosing = audio.mode == Mode::Compatible;
    ui.field(text.get("profiles.formats")).children(|ui| {
        ui.flow()
            .w_fill()
            .gap(12)
            .disabled(!choosing)
            .children(|ui| {
                for format in FORMATS {
                    let mut on = audio.formats.contains(&format.id);
                    if ui.checkbox(&mut on, format.label).changed() {
                        audio.formats.retain(|id| *id != format.id);
                        if on {
                            audio.formats.push(format.id);
                        }
                    }
                }
            });
    });
    let mut otherwise = false;
    ui.field(text.get("profiles.conversion")).children(|ui| {
        let modes = [
            (Mode::Originals, text.get("profiles.originals")),
            (Mode::Compatible, text.get("profiles.compatible")),
            (Mode::Always, text.get("profiles.always")),
        ];
        otherwise |= ui.select(&mut audio.mode, &modes).w_fill().changed();
    });
    let converts = audio.mode != Mode::Originals;
    if converts {
        ui.field(text.get("profiles.output")).children(|ui| {
            let outputs = FORMATS.iter().filter(|format| format.is_output());
            let outputs: Vec<_> = outputs.map(|format| (format.id, format.label)).collect();
            otherwise |= ui.select(&mut audio.output, &outputs).w_fill().changed();
        });
    }
    let lossless = profiles::is_lossless(audio.output);
    if otherwise {
        manager.converted_otherwise();
    }
    if converts && !lossless {
        number(ui, manager, BITRATE, text);
    }
    let mut open = manager.open[0];
    fold(ui, text.get("profiles.limits"), Some(&mut open), |ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            hint(ui, &text.get("profiles.unlimited_help"));
            for key in LIMITS {
                number(ui, manager, key, text);
            }
        });
    });
    manager.open[0] = open;
}

/// The size of the covers inside audio files. Rules that cannot be shown have no say in it.
fn covers(ui: &mut Ui<'_>, manager: &mut Manager, text: &Strings) {
    let Some(draft) = &mut manager.draft else {
        return;
    };
    let mut choices = vec![(0, text.get("cover_size.original"))];
    let sizes = manager.constraints.sizes().into_iter();
    choices.extend(sizes.map(|size| (size, pixels(size, text))));
    let mut size = draft.shown_cover_size(&manager.constraints);
    let field = ui.field(text.get("profiles.cover_size"));
    let field = field.description(text.get(match size {
        0 => "profiles.cover_size_kept",
        _ => "profiles.cover_size_help",
    }));
    if field.children(|ui| ui.select(&mut size, &choices).w_fill().changed()) {
        draft.cover_size = Some(size);
    }
}

/// A number with what it can be, or with what is wrong with it.
fn number(ui: &mut Ui<'_>, manager: &mut Manager, key: &'static str, text: &Strings) {
    let rules = manager.rules(key);
    let help = match key {
        "MaxAudioSampleRate" => text.get("numeric.hz_hint"),
        BITRATE | "MaxStreamingBitrate" => text.get("numeric.kbps_hint"),
        _ => {
            let (min, max) = (rules.min.to_string(), rules.max.to_string());
            text.with("numeric.whole_hint", &[("min", &min), ("max", &max)])
        }
    };
    let error = manager.error_of(key, text);
    let label = if key == BITRATE {
        text.get("profiles.bitrate")
    } else {
        text.get(&format!("profiles.{key}"))
    };
    let field = ui
        .field(label)
        .description(help)
        .when_some(error, |field, error| field.error(error));
    let place = LIMITS.iter().position(|limit| *limit == key);
    let Some(draft) = &mut manager.draft else {
        return;
    };
    let value = match place {
        Some(place) => &mut draft.audio.limits[place],
        None => &mut draft.audio.bitrate,
    };
    let changed = field.children(|ui| {
        let input = ui.text_input(value).w_fill();
        let input = input.when(place.is_some(), |input| {
            input.placeholder(text.get("profiles.unlimited"))
        });
        input.changed()
    });
    if changed {
        manager.typed(key);
    }
}

fn folders(ui: &mut Ui<'_>, manager: &mut Manager, text: &Strings) {
    let Some(draft) = &mut manager.draft else {
        return;
    };
    let open = &mut manager.open[1];
    fold(ui, text.get("profiles.folders"), Some(open), |ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            hint(ui, &text.get("profiles.folders_help"));
            for (value, label) in [
                (&mut draft.music, "basket.device.music_folder"),
                (&mut draft.playlists, "basket.device.playlist_folder"),
                (&mut draft.audiobooks, "basket.device.audiobook_folder"),
                (&mut draft.podcasts, "basket.device.podcast_folder"),
            ] {
                ui.field(text.get(label)).children(|ui| {
                    ui.text_input(value).w_fill();
                });
            }
            ui.checkbox(&mut draft.artwork, text.get("profiles.artwork"));
            hint(ui, &text.get("profiles.artwork_help"));
            if draft.artwork {
                let constraints = &manager.constraints;
                let mut size = draft.artwork_size.unwrap_or(constraints.thumbnail());
                if artwork_size(ui, &mut size, &constraints.sizes(), text) {
                    draft.artwork_size = Some(size);
                }
            }
        });
    });
}

fn footer(ui: &mut Ui<'_>, manager: &Manager, text: &Strings, actions: &mut Vec<Action>) {
    let system = manager.is_system();
    ui.row().w_fill().gap(8).justify_end().children(|ui| {
        let key = if system {
            "profiles.clone_customize"
        } else {
            "profiles.clone"
        };
        let copy = ui.button(text.get(key)).outline();
        let unsaved = manager.creating || manager.profile.is_none();
        if copy.disabled(manager.busy || unsaved).clicked() {
            actions.push(Action::Manage(Next::Clone));
        }
        if ui.button(text.get("profiles.close")).outline().clicked() {
            actions.push(Action::Manage(Next::Close));
        }
        if !system {
            let save = ui.button(text.get("profiles.save")).primary();
            let save = save.disabled(manager.draft.is_none()).loading(manager.busy);
            if save.clicked() {
                actions.push(Action::SaveProfile);
            }
        }
    });
}
