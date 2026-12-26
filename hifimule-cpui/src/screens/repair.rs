//! The side panel that shows where a device and its record differ.

use cpui::{IconName, Ui};

use super::{Action, rule, waiting};
use crate::state::repair::{Entry, Found, Repair};
use crate::text::Strings;
use crate::theme;
use crate::widgets::failure::failure;

pub const DIALOG: &str = "repair";
const WIDTH: f32 = 820.0;

pub fn repair(ui: &mut Ui<'_>, repair: &mut Repair, text: &Strings, actions: &mut Vec<Action>) {
    if !ui.is_dialog_open(DIALOG) {
        ui.open_dialog(DIALOG);
    }
    let sheet = ui.sheet(DIALOG).title(text.get("repair.title")).size(WIDTH);
    sheet.children(|ui| {
        ui.column()
            .fill()
            .gap(16)
            .disabled(repair.busy)
            .children(|ui| {
                let Repair {
                    found,
                    busy,
                    linking,
                    picked,
                } = repair;
                match found {
                    None => waiting(ui, &text.get("repair.scanning")),
                    Some(Err(error)) => {
                        failure(ui, text.with("repair.scan_failed", &[("message", error)]));
                        ui.row().w_fill().h_fill().children(|ui| {
                            if ui.button(text.get("repair.retry")).primary().clicked() {
                                actions.push(Action::OpenRepair);
                            }
                        });
                    }
                    Some(Ok(found)) if found.is_clean() => clean(ui, *busy, text, actions),
                    Some(Ok(found)) => {
                        let mut link = Link { linking, picked };
                        differences(ui, found, &mut link, text, actions);
                    }
                }
                let found = found.as_ref().and_then(|found| found.as_ref().ok());
                let differ = found.filter(|found| !found.is_clean());
                footer(ui, differ, *busy, text, actions);
            });
    });
    if ui.dialog_dismissed(DIALOG) {
        if repair.busy {
            ui.open_dialog(DIALOG);
        } else {
            actions.push(Action::CloseRepair);
        }
    }
}

struct Link<'a> {
    linking: &'a mut Option<String>,
    picked: &'a mut String,
}

fn clean(ui: &mut Ui<'_>, busy: bool, text: &Strings, actions: &mut Vec<Action>) {
    ui.column().fill().center().gap(12).children(|ui| {
        ui.icon(IconName::Success)
            .size(48)
            .text_color(theme::ACCENT);
        ui.heading(text.get("repair.no_discrepancies"));
        ui.text(text.get("repair.manifest_matches")).muted();
        let clear = ui.button(text.get("repair.clear_dirty_flag")).primary();
        if clear.icon(IconName::Check).loading(busy).clicked() {
            actions.push(Action::ClearDirty);
        }
    });
}

fn differences(
    ui: &mut Ui<'_>,
    found: &Found,
    link: &mut Link<'_>,
    text: &Strings,
    actions: &mut Vec<Action>,
) {
    let (missing, orphaned) = (&found.missing, &found.orphaned);
    ui.row().fill().gap(20).children(|ui| {
        ui.column().fill().gap(8).children(|ui| {
            let tone = cpui::Tone::Danger;
            heading(
                ui,
                "repair.missing_files",
                "repair.missing_desc",
                missing.len(),
                tone,
                text,
            );
            list(ui, missing, &text.get("repair.no_missing"), |ui, entry| {
                let prune = ui.button(text.get("repair.prune")).icon(IconName::Trash);
                let prune = prune.small().outline();
                if prune
                    .tooltip(text.get("repair.remove_from_manifest"))
                    .clicked()
                {
                    actions.push(Action::Prune(vec![entry.id.clone()]));
                }
            });
        });
        ui.column().fill().gap(8).children(|ui| {
            let tone = cpui::Tone::Warning;
            let count = orphaned.len();
            heading(
                ui,
                "repair.orphaned_files",
                "repair.orphaned_desc",
                count,
                tone,
                text,
            );
            let none = missing.is_empty();
            if none && !orphaned.is_empty() {
                let note = text.get("repair.orphan_note");
                ui.alert(note.replace("<strong>", "").replace("</strong>", ""));
            }
            let entries: Vec<_> = missing.iter().map(|m| (m.id.clone(), &*m.name)).collect();
            list(
                ui,
                orphaned,
                &text.get("repair.no_orphaned"),
                |ui, entry| {
                    if link.linking.as_ref() == Some(&entry.local_path) {
                        let select = ui.select(link.picked, &entries).small().w(150);
                        if select.aria_label(text.get("repair.link_to")).changed() {
                            let to = link.picked.clone();
                            actions.push(Action::RelinkTo(to, entry.local_path.clone()));
                        }
                        return;
                    }
                    let button = ui.button(text.get("repair.relink")).icon(IconName::Link);
                    let button = button.small().outline().disabled(none);
                    let why = if none {
                        "repair.relink_unavailable"
                    } else {
                        "repair.relink_title"
                    };
                    if button.tooltip(text.get(why)).clicked() {
                        actions.push(Action::Relink(entry.local_path.clone()));
                    }
                },
            );
        });
    });
}

fn heading(
    ui: &mut Ui<'_>,
    title: &str,
    words: &str,
    count: usize,
    tone: cpui::Tone,
    text: &Strings,
) {
    ui.row().gap(8).items_center().children(|ui| {
        ui.text(text.get(title)).font_semibold();
        ui.badge(count).tone(tone);
    });
    ui.text(text.get(words))
        .text_size(13)
        .text_color(theme::INK_DIM);
}

fn list(
    ui: &mut Ui<'_>,
    entries: &[Entry],
    none: &str,
    mut button: impl FnMut(&mut Ui<'_>, &Entry),
) {
    if entries.is_empty() {
        ui.text(none).muted();
        return;
    }
    let list = ui.list(entries.len()).fill().estimated_row_height(66);
    // A path is on one side only once; an entry without one goes by its id.
    let list = list.row_key(|row| (&entries[row].id, &entries[row].local_path));
    list.show(|ui, row| {
        let entry = &entries[row];
        ui.column().w_fill().pb(8).children(|ui| {
            let area = ui.row().w_fill().p(8).gap(8).items_center().rounded(8);
            area.bg(theme::FILL).children(|ui| {
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(&entry.name)
                        .text_size(13.6)
                        .font_medium()
                        .truncate();
                    let (folder, file) = entry.place();
                    let place = ui.text(format!("{folder}/{file}")).text_size(12);
                    place.text_color(theme::INK_DIM).line_clamp(2);
                });
                button(ui, entry);
            });
        });
    });
}

/// Leaving, and what can be done about all that differs.
fn footer(
    ui: &mut Ui<'_>,
    differ: Option<&Found>,
    busy: bool,
    text: &Strings,
    actions: &mut Vec<Action>,
) {
    rule(ui, theme::BORDER);
    ui.row().w_fill().gap(8).children(|ui| {
        if ui.button(text.get("profiles.close")).outline().clicked() {
            actions.push(Action::CloseRepair);
        }
        ui.spacer();
        let Some(found) = differ else {
            return;
        };
        let count = found.missing.len();
        let all = text.with("repair.prune_all", &[("count", &count.to_string())]);
        let all = ui.button(all).icon(IconName::Trash).danger();
        if all.disabled(count == 0).clicked() {
            actions.push(Action::PruneAll);
        }
        let done = ui.button(text.get("repair.finish_clear_dirty")).primary();
        if done.icon(IconName::Check).loading(busy).clicked() {
            actions.push(Action::ClearDirty);
        }
    });
}
