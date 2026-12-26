//! What is shown in place of the library: the queue, what was heard, and what a radio does.

use cpui::{IconName, Theme, Ui};

use super::Action;
use super::player::{Do, source_of};
use super::radio::settings;
use super::snapshots::snapshots;
use crate::app::radio::Set;
use crate::state::player::Player;
use crate::state::queue::{Edit, Queue, Row, Section, radio};
use crate::state::radio::Settings;
use crate::state::saves::Saves;
use crate::state::servers::Servers;
use crate::state::snapshots::Browser;
use crate::text::Strings;
use crate::theme;

/// All the page is made of.
pub struct Playing<'a> {
    pub player: &'a Player,
    pub queue: &'a mut Queue,
    pub radio: &'a mut Settings,
    pub saves: &'a Saves,
    pub browser: &'a mut Browser,
    /// The name and the id of the device chosen.
    pub target: Option<(String, String)>,
    /// A sync goes by the basket as it is: it is not filled meanwhile.
    pub syncing: bool,
    pub servers: &'a Servers,
    pub text: &'a Strings,
    pub actions: &'a mut Vec<Action>,
}

impl Playing<'_> {
    pub fn t(&self, key: &str) -> String {
        self.text.get(key)
    }

    pub fn act(&mut self, act: Do) {
        self.actions.push(Action::Player(act));
    }

    pub fn set(&mut self, set: Set) {
        self.act(Do::Set(set));
    }
}

pub fn playing(ui: &mut Ui<'_>, mut page: Playing<'_>) {
    ui.scroll().fill().p(16).gap(12).children(|ui| {
        snapshots(ui, &mut page);
        if page.browser.is_open() {
            return;
        }
        settings(ui, &mut page);
        states(ui, &mut page);
        region(ui, Section::Upcoming, &mut page);
        region(ui, Section::History, &mut page);
    });
}

/// What the radio does, and what came of the last change.
fn states(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    let session = page.player.session().cloned();
    if let Some((keys, waits)) = session.as_deref().and_then(radio) {
        let told: Vec<String> = keys.iter().map(|key| page.t(key)).collect();
        ui.text(told.join(" ")).w_fill();
        if waits {
            let retry = ui.button(page.t("playback.radio.retry")).outline();
            let ready = page.player.is_ready() && !page.queue.retrying_radio;
            if retry.disabled(!ready).clicked() {
                page.act(Do::RetryRadio);
            }
        }
    }
    if let Some(told) = page.queue.told {
        ui.text(page.t(told)).w_fill().text_color(theme::INK_DIM);
    }
    let regions = [&page.queue.upcoming, &page.queue.history];
    let failed = regions.iter().any(|region| region.failed);
    let retry = regions.iter().any(|region| region.wants_retry);
    if failed {
        let told = ui.text(page.t("playback.queue.recoverable_error"));
        told.w_fill().text_color(theme::AMBER);
    }
    if retry {
        let busy = page.queue.is_busy();
        let retry = ui.button(page.t("playback.retry")).outline().loading(busy);
        if retry.clicked() {
            page.act(Do::RetryQueue);
        }
    }
}

fn region(ui: &mut Ui<'_>, section: Section, page: &mut Playing<'_>) {
    let name = section.wire();
    ui.key(name, |ui| {
        ui.column().w_fill().gap(6).children(|ui| {
            ui.heading(page.t(&format!("playback.queue.{name}")));
            let rows = page.queue.region(section).rows.clone();
            let known = page.queue.region(section).count.is_some();
            if rows.is_empty() && known {
                let empty = ui.text(page.t(&format!("playback.queue.{name}_empty")));
                empty.text_color(theme::INK_DIM);
            }
            for (index, row) in rows.iter().enumerate() {
                ui.key(&row.occurrence, |ui| line(ui, section, index, row, page));
            }
            paging(ui, section, page);
        });
    });
}

fn line(ui: &mut Ui<'_>, section: Section, index: usize, row: &Row, page: &mut Playing<'_>) {
    let or = |words: &Option<String>, key: &str| words.clone().unwrap_or_else(|| page.t(key));
    let title = or(&row.title, &format!("playback.queue.{}", row.status));
    let artist = or(&row.artist, "playback.queue.unknown_artist");
    let (source, _) = source_of(&row.source.server_id, page.servers, page.text);
    ui.column().w_fill().bg(theme::FILL).children(|ui| {
        let line = ui.row().w_fill().px(10).py(10).gap(8).items_center();
        line.children(|ui| {
            ui.column().w_fill().children(|ui| {
                ui.text(format!("{title} — {artist} · {source}"))
                    .text_size(14);
            });
            if section == Section::Upcoming {
                edits(ui, index, row, page);
            }
        });
        super::rule(ui, theme::BORDER_SOFT);
    });
}

fn edits(ui: &mut Ui<'_>, index: usize, row: &Row, page: &mut Playing<'_>) {
    let queue = &page.queue;
    let free = !queue.is_busy() && page.player.is_fresh();
    let (up, down) = (
        queue.upcoming.can_move_up(index),
        queue.upcoming.can_move_down(index),
    );
    let wanted = queue
        .focus
        .as_ref()
        .filter(|(id, _)| free && id.as_ref() == Some(&row.occurrence))
        .map(|(_, edit)| *edit);
    let look = Theme {
        control_height: 44.0,
        ..ui.theme()
    };
    ui.with_theme(look, |ui| {
        for (edit, key, icon, can) in [
            (Edit::Up, "move_up", IconName::ArrowUp, up),
            (Edit::Down, "move_down", IconName::ArrowDown, down),
            (Edit::Remove, "remove", IconName::Close, true),
        ] {
            let label = page.t(&format!("playback.queue.{key}"));
            let button = ui.button(&label).icon(icon).icon_only().outline();
            let button = button.tooltip(&label).disabled(!can || !free);
            let button = button.focusable_when_disabled(true).response();
            if wanted == Some(edit) {
                ui.focus(&button);
                ui.scroll_into_view(&button);
                page.queue.focus = None;
            }
            if button.clicked() {
                page.act(Do::EditQueue(row.occurrence.clone(), edit));
            }
        }
    });
}

fn paging(ui: &mut Ui<'_>, section: Section, page: &mut Playing<'_>) {
    let region = page.queue.region(section);
    let free = !page.queue.is_busy();
    let count = region.count.unwrap_or(0).to_string();
    let (previous, next) = (free && region.has_previous(), free && region.has_next());
    ui.flow().gap(10).items_center().children(|ui| {
        let button = ui.button(page.t("playback.queue.previous")).small();
        if button.outline().disabled(!previous).clicked() {
            page.act(Do::TurnQueue(section, false));
        }
        let count = page.text.with("playback.queue.count", &[("count", &count)]);
        ui.text(count).text_sm().text_color(theme::INK_DIM);
        let button = ui.button(page.t("playback.queue.next")).small();
        if button.outline().disabled(!next).clicked() {
            page.act(Do::TurnQueue(section, true));
        }
    });
}
