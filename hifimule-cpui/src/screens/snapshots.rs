//! Saving what is listened to, and what is shown in place of the queue: what was saved.

use cpui::{Response, Theme, Ui};

use super::Action;
use super::player::Do;
use super::playing::Playing;
use super::servers::buttons;
use crate::app::snapshots::Keep;
use crate::state::saves::{Saving, Summary};
use crate::state::snapshots::{Entry, Exports, Into, NAME, Part, Rows, Turn};
use crate::text::Strings;
use crate::theme;

pub const DIALOG: &str = "export";

impl Playing<'_> {
    fn keep(&mut self, keep: Keep) {
        self.act(Do::Keep(keep));
    }

    /// The words under `playback.snapshots`.
    fn s(&self, key: &str) -> String {
        self.t(&format!("playback.snapshots.{key}"))
    }
}

fn dim(ui: &mut Ui<'_>, words: &str) {
    let words = ui.text(words).w_fill().text_size(14);
    words.text_color(theme::INK_DIM);
}

/// Saves what is listened to under a name, and shows what was saved in place of the queue.
pub fn snapshots(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    super::radio::panel(ui, |ui| {
        let look = Theme {
            surface: theme::FILL_HOVER,
            ..ui.theme()
        };
        ui.with_theme(look, |ui| {
            saving(ui, page);
            if page.browser.is_open() {
                saved(ui, page);
            }
        });
    });
}

fn saving(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    let pending = page.saves.is_pending();
    let fresh = page.player.is_fresh();
    let can = fresh && page.player.session().is_some() && page.saves.can_save();
    let label = page.s("name");
    // Side by side where there is room.
    let wide = ui.available_width() >= 600.0;
    let line = if wide { ui.row() } else { ui.column() };
    line.w_fill().gap(10).items_end().children(|ui| {
        ui.column().w_fill().children(|ui| {
            let input = ui.field(&label).children(|ui| {
                let input = ui.text_input(&mut page.browser.name).w_fill();
                input.disabled(pending).response()
            });
            limit(&mut page.browser.name, &input);
        });
        let save = ui.button(page.s("save")).outline();
        let save = save.loading(page.saves.is_busy()).disabled(!can);
        if save.clicked() {
            page.keep(Keep::Save);
        }
        if ui.button(page.s("browse")).outline().clicked() {
            page.keep(Keep::Browse);
        }
    });
    let session = page.player.session();
    let preview = session.filter(|session| session.mode == "preview");
    let about = match preview {
        _ if !fresh => "stale",
        Some(session) if session.main_current.is_some() => "previewMain",
        Some(_) => "previewOnly",
        None => "localOnly",
    };
    dim(ui, &page.s(about));
    status(ui, page, fresh);
}

/// A name is at most so long; what is typed beyond that is not taken.
fn limit(name: &mut String, input: &Response) {
    if input.changed()
        && let Some((end, _)) = name.char_indices().nth(NAME)
    {
        name.truncate(end);
    }
}

fn status(ui: &mut Ui<'_>, page: &mut Playing<'_>, fresh: bool) {
    let failed = page.saves.failed();
    if let Some(told) = page.saves.status(page.text) {
        let told = ui.text(told).w_fill();
        if failed || matches!(&page.saves.saving, Saving::Done(done) if !done.is_known()) {
            told.text_color(theme::AMBER);
        }
    }
    let saved = page.saves.saved().cloned();
    let again = !fresh || failed || page.saves.wants_look;
    let pending = page.saves.is_pending();
    if saved.is_none() && !again && !pending {
        return;
    }
    ui.flow().w_fill().gap(8).children(|ui| {
        if pending {
            let recover = ui.button(page.s("recover")).outline();
            if recover.loading(page.saves.is_busy()).clicked() {
                page.keep(Keep::Recover);
            }
        }
        if again && ui.button(page.t("playback.retry")).outline().clicked() {
            page.keep(Keep::LookAgain);
        }
        if let Some(saved) = saved
            && ui.button(page.s("viewSaved")).outline().clicked()
        {
            page.keep(Keep::Open(saved));
        }
    });
}

/// What was saved: all of it, or what is in one.
fn saved(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    let of = page.browser.of().cloned();
    ui.flow().w_fill().gap(8).children(|ui| {
        let back = ui.button(page.s("live")).outline().response();
        if std::mem::take(&mut page.browser.entered) {
            ui.focus(&back);
            ui.scroll_into_view(&back);
        }
        if back.clicked() {
            page.keep(Keep::Live);
        }
    });
    match &of {
        Some(summary) => {
            ui.heading(&summary.name);
            let about = format!("{} · {}", summary.when(page.text), summary.count(page.text));
            dim(ui, &about);
            basket(ui, page);
            playlists(ui, page);
        }
        None => {
            ui.heading(page.s("browse"));
        }
    }
    let browser = &page.browser;
    if browser.loading {
        dim(ui, &page.s("loading"));
    } else if let Some(error) = &browser.error {
        ui.text(error).w_fill().text_color(theme::AMBER);
        if ui.button(page.t("playback.retry")).outline().clicked() {
            page.keep(Keep::Turn(Turn::Again));
        }
    } else if browser.rows.is_empty() {
        dim(ui, &page.s("none"));
    }
    let rows = std::mem::take(&mut page.browser.rows);
    ui.column().w_fill().gap(1).children(|ui| match &rows {
        Rows::Lists(rows) => {
            for row in rows {
                ui.key(&row.snapshot_id, |ui| summary(ui, row, page));
            }
        }
        Rows::Entries(rows) => {
            for row in rows {
                ui.key(&row.ordinal, |ui| entry(ui, row, page));
            }
        }
    });
    page.browser.rows = rows;
    paging(ui, page);
}

fn summary(ui: &mut Ui<'_>, row: &Summary, page: &mut Playing<'_>) {
    let label = format!(
        "{} · {} · {}",
        row.name,
        row.count(page.text),
        row.when(page.text)
    );
    if ui.button(label).outline().w_fill().clicked() {
        page.keep(Keep::Open(row.clone()));
    }
}

fn entry(ui: &mut Ui<'_>, row: &Entry, page: &mut Playing<'_>) {
    let line = ui.row().w_fill().px(10).py(10).gap(12).bg(theme::FILL);
    line.children(|ui| {
        let number = ui.text(row.number()).text_size(14).tabular_nums(true);
        number.text_color(theme::INK_DIM);
        ui.column().w_fill().gap(2).children(|ui| {
            let unknown = || {
                format!(
                    "{} · {}",
                    page.t("playback.unknown_track"),
                    row.source.track_id
                )
            };
            let title = row.title.clone().unwrap_or_else(unknown);
            ui.text(title).w_fill().text_size(14).font_semibold();
            let about = row.about();
            if !about.is_empty() {
                dim(ui, &about);
            }
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                if let Some(icon) = &row.source_icon {
                    ui.icon(super::server_icon(icon)).size(14);
                }
                dim(ui, &row.source_label);
            });
            if !row.source_available {
                let told = ui.text(page.s("sourceUnavailable")).text_size(14);
                told.text_color(theme::AMBER);
            }
        });
    });
    super::rule(ui, theme::BORDER_SOFT);
}

fn paging(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    let browser = &page.browser;
    let turns = [
        ("playback.snapshots.first", browser.has_first(), Turn::First),
        (
            "playback.queue.previous",
            browser.has_previous(),
            Turn::Previous,
        ),
        ("playback.queue.next", browser.has_next(), Turn::Next),
    ];
    ui.flow().gap(10).items_center().children(|ui| {
        for (key, can, turn) in turns {
            let button = ui.button(page.t(key)).small().outline();
            let button = button.disabled(!can).focusable_when_disabled(true);
            if button.clicked() {
                page.keep(Keep::Turn(turn));
            }
        }
    });
}

/// Puts what was saved into the basket of the device chosen.
fn basket(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    let target = page.target.clone();
    let told = match &target {
        Some((name, id)) => {
            let values = [("name", &**name), ("id", &**id)];
            page.text.with("playback.snapshots.basket.target", &values)
        }
        None => page.s("basket.unavailable"),
    };
    ui.column().w_fill().gap(8).children(|ui| {
        dim(ui, &told);
        let can = target.is_some() && !page.syncing && !page.browser.exports.filling;
        ui.flow().w_fill().gap(8).children(|ui| {
            let add = ui.button(page.s("basket.add")).outline();
            if add.disabled(!can).clicked() {
                page.keep(Keep::Fill(Into::Add));
            }
            let warned = Theme {
                border: theme::AMBER,
                border_strong: theme::AMBER,
                ..ui.theme()
            };
            ui.with_theme(warned, |ui| {
                let replace = ui.button(page.s("basket.replace")).outline();
                if replace.disabled(!can).clicked() {
                    page.keep(Keep::Fill(Into::Replace));
                }
            });
        });
        if let Some(told) = &page.browser.exports.basket_told {
            ui.text(told).w_fill();
        }
        for (change, told) in page.browser.exports.uncertain.clone() {
            ui.key(&change.operation_id, |ui| {
                let status = change.status(page.text);
                if !status.is_empty() {
                    ui.text(status).w_fill();
                }
                if change.is_uncertain() {
                    let ask = ui.button(page.s("export.reconcile")).outline();
                    if ask.loading(told.is_none()).clicked() {
                        page.keep(Keep::Settle(change.operation_id.clone()));
                    }
                }
                let told = told.unwrap_or_else(|| page.s("recoveryPending"));
                if !told.is_empty() {
                    dim(ui, &told);
                }
            });
        }
    });
}

/// Makes playlists of what was saved, one on each server it came from.
fn playlists(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    ui.column().w_fill().gap(8).children(|ui| {
        let label = page.s("export.name");
        let exports = &mut page.browser.exports;
        let busy = exports.exporting;
        let input = ui.field(&label).children(|ui| {
            let input = ui.text_input(&mut exports.name).w_fill();
            input.disabled(busy).response()
        });
        limit(&mut exports.name, &input);
        let export = ui.button(page.s("export.action")).outline();
        if export.loading(busy).clicked() {
            page.keep(Keep::ExportPlaylists);
        }
        if let Some(told) = &page.browser.exports.playlists_told {
            ui.text(told).w_fill();
        }
        let Some(made) = page.browser.exports.playlists.clone() else {
            return;
        };
        ui.text(page.s(&format!("export.aggregate.{}", made.status)))
            .w_fill();
        for part in &made.parts {
            ui.key(&part.server_id, |ui| {
                line(ui, part, made.operation_id.is_some(), page)
            });
        }
    });
}

fn line(ui: &mut Ui<'_>, part: &Part, made: bool, page: &mut Playing<'_>) {
    let busy = page.browser.exports.recovering;
    ui.flow().w_fill().gap(8).items_center().children(|ui| {
        dim(ui, &part.line(page.text));
        let retry = made && part.safe_to_retry;
        let look = made && part.is_uncertain();
        for (key, shown, again) in [
            ("playback.retry", retry, true),
            ("playback.snapshots.export.reconcile", look, false),
        ] {
            if shown
                && ui
                    .button(page.t(key))
                    .small()
                    .outline()
                    .loading(busy)
                    .clicked()
            {
                page.keep(Keep::Part(part.server_id.clone(), again));
            }
        }
    });
}

/// Nothing is made before the user agrees to it.
pub fn question(ui: &mut Ui<'_>, exports: &Exports, text: &Strings, actions: &mut Vec<Action>) {
    let Some(question) = &exports.question else {
        return ui.close_dialog(DIALOG);
    };
    let mut answer = None;
    let title = text.get(question.title());
    let closed = super::dialog(ui, DIALOG, &title, false, |ui| {
        ui.column().w_fill().gap(16).children(|ui| {
            ui.scroll().w_fill().max_h(360).children(|ui| {
                ui.text(question.ask(text)).w_fill();
            });
            let (cancel, agree) = buttons(ui, text, question.title(), question.is_loss(), false);
            answer = (cancel || agree).then_some(agree);
        });
    });
    if let Some(agreed) = answer.or(closed.then_some(false)) {
        actions.push(Action::Player(Do::Keep(Keep::Answer(agreed))));
    }
}
