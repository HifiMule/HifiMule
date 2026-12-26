//! The basket panel while a sync is under way, and what has to be confirmed before one.

use chrono::Utc;
use cpui::{Align, ButtonVariant, Color, IconName, Ui};

use super::servers::buttons;
use super::{Action, dialog};
use crate::state::basket::format_size;
use crate::state::sync::{Blocked, Operation, Question, Stage, Summary, Sync};
use crate::text::Strings;
use crate::theme;
use crate::widgets::long_button::{Look, long_button, width};

pub const DIALOG: &str = "sync-risk";

pub fn panel(ui: &mut Ui<'_>, sync: &Sync, text: &Strings, actions: &mut Vec<Action>) {
    match (&sync.stage, &sync.shown) {
        _ if sync.is_lost() => lost(ui, sync, text, actions),
        (Stage::Complete(summary), _) => complete(ui, summary, text, actions),
        (Stage::Failed(errors), _) => failed(ui, errors, text, actions),
        (Stage::Running, Some(operation)) => {
            progress(ui, operation, text);
            cancel(ui, sync, text, actions);
        }
        _ => {
            title(ui, &text.get("basket.title"), None);
            ui.column().fill().center().gap(16).children(|ui| {
                ui.spinner().size(32);
                ui.text(text.get("basket.sync.starting")).muted();
            });
            cancel(ui, sync, text, actions);
        }
    }
}

fn title(ui: &mut Ui<'_>, words: &str, badge: Option<String>) {
    let row = ui.row().w_fill().h(52).pb(16).gap(12).items_center();
    row.children(|ui| {
        // Beside a badge, the longest titles need all the width of the narrowest basket.
        let room = ui.available_width() - if badge.is_some() { 76.0 } else { 0.0 };
        let fits = width(words, 25.0) <= room;
        ui.heading(words).when(!fits, |title| title.text_size(21));
        if let Some(badge) = badge {
            ui.badge(badge).tone(cpui::Tone::Accent);
        }
    });
}

/// A picture with words under it, and then maybe a list of messages.
fn outcome(
    ui: &mut Ui<'_>,
    (icon, color): (IconName, Color),
    words: &str,
    more: Option<&str>,
    messages: &[String],
) {
    ui.column().fill().center().gap(12).children(|ui| {
        ui.icon(icon).size(40).text_color(color);
        ui.text(words).text_align(Align::Center).font_semibold();
        if let Some(more) = more {
            ui.text(more).text_align(Align::Center).muted();
        }
        if !messages.is_empty() {
            ui.scroll().fill().children(|ui| {
                // One text, so that all of it can be selected and copied.
                let messages = ui.text(messages.join("\n\n")).selectable();
                messages.text_size(13).text_color(theme::INK_DIM);
            });
        }
    });
}

fn wide(ui: &mut Ui<'_>, icon: IconName, label: &str) -> bool {
    let look = Look {
        icon: Some(icon),
        ..Look::new(ButtonVariant::Primary)
    };
    let room = ui.available_width();
    long_button(ui, label, look, room)
}

fn lost(ui: &mut Ui<'_>, sync: &Sync, text: &Strings, actions: &mut Vec<Action>) {
    title(ui, &text.get("basket.title"), None);
    outcome(
        ui,
        (IconName::Warning, theme::AMBER),
        &text.get("basket.sync.status_unavailable"),
        Some(&text.get("basket.sync.status_unavailable_help")),
        &[],
    );
    let label = text.get(if sync.is_looking() {
        "basket.sync.checking_status"
    } else {
        "basket.sync.check_status"
    });
    if wide(ui, IconName::Refresh, &label) {
        actions.push(Action::CheckSync);
    }
}

fn complete(ui: &mut Ui<'_>, summary: &Summary, text: &Strings, actions: &mut Vec<Action>) {
    title(ui, &text.get("basket.title"), None);
    let clean = summary.warnings.is_empty();
    let (icon, key) = if clean {
        ((IconName::Success, theme::ACCENT), "basket.sync.complete")
    } else {
        (
            (IconName::Warning, theme::AMBER),
            "basket.sync.complete_with_warnings",
        )
    };
    let told = summary.told(text);
    outcome(ui, icon, &text.get(key), told.as_deref(), &summary.warnings);
    if wide(ui, IconName::Check, &text.get("basket.actions.done")) {
        actions.push(Action::FinishSync);
    }
}

fn failed(ui: &mut Ui<'_>, errors: &[String], text: &Strings, actions: &mut Vec<Action>) {
    title(ui, &text.get("basket.title"), None);
    let icon = (IconName::Warning, theme::DANGER);
    outcome(ui, icon, &text.get("basket.sync.failed"), None, errors);
    ui.column().w_fill().gap(8).children(|ui| {
        if wide(
            ui,
            IconName::Refresh,
            &text.get("basket.actions.retry_sync"),
        ) {
            actions.push(Action::RetrySync);
        }
        let dismiss = ui.button(text.get("basket.actions.dismiss")).ghost();
        if dismiss.w_fill().clicked() {
            actions.push(Action::FinishSync);
        }
    });
}

fn progress(ui: &mut Ui<'_>, operation: &Operation, text: &Strings) {
    let (done, total) = (operation.files_completed, operation.files_total);
    let heading = text.get("basket.sync.syncing_title");
    title(ui, &heading, Some(format!("{done}/{total}")));
    let percent = operation.percent();
    let told = [("pct", &*percent.to_string())];
    ui.column().fill().gap(8).children(|ui| {
        let bar = ui
            .progress(Some((percent as f64 / 100.0).min(1.0)))
            .w_fill();
        bar.aria_label(text.with("basket.sync.progress_percent", &told));
        ui.row()
            .w_fill()
            .pt(8)
            .gap(8)
            .items_center()
            .children(|ui| {
                ui.icon(IconName::Download)
                    .size(18)
                    .text_color(theme::PRIMARY);
                let preparing = text.get("basket.sync.preparing");
                let file = operation.file().unwrap_or(&preparing);
                ui.column().w_fill().children(|ui| {
                    ui.text(file).truncate();
                });
            });
        let (done, total) = (done.to_string(), total.to_string());
        let values = [("completed", &*done), ("total", &total)];
        let quiet = |ui: &mut Ui<'_>, words: String| {
            ui.text(words).text_size(13).text_color(theme::INK_DIM);
        };
        quiet(ui, text.with("basket.sync.file_counter", &values));
        quiet(ui, operation.time_left(Utc::now(), text));
        if let Some(speeds) = operation.speeds(text) {
            quiet(ui, speeds);
        }
    });
}

fn cancel(ui: &mut Ui<'_>, sync: &Sync, text: &Strings, actions: &mut Vec<Action>) {
    let label = text.get(if sync.cancelling {
        "basket.sync.cancelling"
    } else {
        "basket.actions.cancel_sync"
    });
    let look = Look {
        icon: Some(IconName::Close),
        busy: sync.cancelling,
        ..Look::new(ButtonVariant::Outline)
    };
    let room = ui.available_width();
    if long_button(ui, &label, look, room) {
        actions.push(Action::CancelSync);
    }
}

/// What has to be confirmed, one thing at a time.
pub fn risk(ui: &mut Ui<'_>, question: &Question, text: &Strings, actions: &mut Vec<Action>) {
    let start = "basket.actions.start_sync";
    let (title, danger) = match question {
        Question::Capacity { .. } => ("device.scan.capacityTitle", false),
        Question::Blocked(_) => ("basket.sync.compatibility_title", false),
        Question::Cleanup { .. } => (start, true),
    };
    let mut cancelled = false;
    let closed = dialog(ui, DIALOG, &text.get(title), false, |ui| {
        ui.column().w_fill().gap(16).children(|ui| {
            match question {
                Question::Capacity {
                    required,
                    available,
                } => {
                    let (required, available) = (format_size(*required), format_size(*available));
                    let values = [("required", &*required), ("available", &available)];
                    ui.text(text.with("device.scan.capacityWarning", &values));
                }
                Question::Blocked(blocked) => blocked_list(ui, blocked, text, actions),
                Question::Cleanup { count, reasons } => {
                    let count = count.to_string();
                    let values = [("count", &*count)];
                    ui.text(text.with("basket.confirm.remove_managed_files", &values));
                    if !reasons.is_empty() {
                        ui.text(text.get("basket.confirm.reason_summary"))
                            .font_semibold();
                        for entry in reasons {
                            ui.text(format!("{} {}", entry.count, entry.reason)).muted();
                        }
                    }
                }
            }
            let (cancel, accept) = buttons(ui, text, start, danger, false);
            cancelled = cancel;
            if accept {
                actions.push(Action::AcceptRisk);
            }
        });
    });
    if closed || cancelled {
        actions.push(Action::DeclineRisk);
    }
}

fn blocked_list(ui: &mut Ui<'_>, blocked: &Blocked, text: &Strings, actions: &mut Vec<Action>) {
    ui.text(text.get("basket.sync.blocked_help"));
    ui.scroll().w_fill().h(280).children(|ui| {
        let Some(page) = &blocked.page else {
            return super::waiting(ui, &text.get("basket.sync.preparing"));
        };
        ui.column().w_fill().pr(12).gap(10).children(|ui| {
            for item in &page.items {
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(&item.name).font_semibold();
                    let state = text.get("library.books.compatibility_blocked");
                    let why = ui.text(format!("{state} — {}", item.why(text)));
                    why.text_size(13).text_color(theme::INK_DIM);
                });
            }
        });
    });
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        ui.text(blocked.range()).muted();
        ui.spacer();
        for (label, forward, there) in [
            ("←", false, blocked.has_before()),
            ("→", true, blocked.has_next()),
        ] {
            if ui
                .button(label)
                .outline()
                .small()
                .disabled(!there)
                .clicked()
            {
                actions.push(Action::TurnBlocked(forward));
            }
        }
    });
}
