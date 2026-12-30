//! The basket panel: what is chosen, whether it fits, and the device it goes to.

use cpui::accesskit::Role;
use cpui::{ButtonVariant, Color, IconName, Theme, Ui};

use super::library::LOW;
use super::servers::buttons;
use super::{Action, dialog, rule, server_icon, sync};
use crate::app::autofill::Fill;
use crate::app::desk::Desk;
use crate::images::Images;
use crate::state::basket::{Basket, BasketItem, format_size};
use crate::state::capacity::{Capacity, Size, Zone, format_reserve};
use crate::state::devices::{Destination, Folders, Pipeline, Place};
use crate::state::servers::Servers;
use crate::state::sync::Sync;
use crate::text::Strings;
use crate::theme;
use crate::widgets::fold::fold;
use crate::widgets::long_button::{self, Look, long_button};
use crate::widgets::media_card::artwork;

pub const CLEAR_DIALOG: &str = "clear-basket";
/// The title, and the space under it.
const HEADER: f32 = 52.0;
/// The least height the items keep.
const LEAST: f32 = 96.0;
/// Between two cards.
const GAP: f32 = 12.0;

pub struct Panel<'a> {
    pub basket: &'a Basket,
    pub desk: &'a mut Desk,
    pub sync: &'a Sync,
    pub servers: &'a Servers,
    pub text: &'a Strings,
    pub actions: &'a mut Vec<Action>,
}

/// A row of the list.
enum Row<'a> {
    /// The server of what follows, by its portable id.
    Server(Option<&'a str>),
    Item(&'a BasketItem),
    Fill(&'a str, &'a Pipeline),
}

impl<'a> Row<'a> {
    fn server(&self) -> Option<&'a str> {
        match self {
            Row::Server(server) => *server,
            Row::Item(item) => item.server_id.as_deref(),
            Row::Fill(server, _) => Some(server),
        }
    }

    fn key(&self) -> (u8, &'a str) {
        match self {
            Row::Server(server) => (0, server.unwrap_or_default()),
            Row::Item(item) => (1, &item.id),
            Row::Fill(server, _) => (2, server),
        }
    }
}

impl Panel<'_> {
    fn t(&self, key: &str) -> String {
        self.text.get(key)
    }

    /// The portable id of the server browsed.
    fn server(&self) -> Option<&str> {
        self.servers.current()?.server_id.as_deref()
    }

    fn is_locked(&self, server: Option<&str>) -> bool {
        let both = self.server().zip(server);
        both.is_some_and(|(browsed, own)| browsed != own)
    }

    fn server_name(&self, id: Option<&str>) -> (String, IconName) {
        let mut servers = self.servers.list.iter();
        match servers.find(|server| id.is_some() && server.server_id.as_deref() == id) {
            Some(server) => (server.label(self.text), server_icon(server.icon())),
            None => (self.t("basket.other_server"), IconName::HardDrive),
        }
    }

    /// Everything listed, under the names of the servers if there are several to tell apart.
    fn rows(&self) -> Vec<Row<'_>> {
        let items = self.basket.items().iter().map(Row::Item);
        let fills = self.desk.fills().into_iter();
        let fills = fills.map(|(server, pipeline)| Row::Fill(server, pipeline));
        let rows: Vec<Row<'_>> = items.chain(fills).collect();
        let mut servers: Vec<Option<&str>> = Vec::new();
        for row in &rows {
            if !servers.contains(&row.server()) {
                servers.push(row.server());
            }
        }
        if servers.len() < 2 && !servers.iter().any(|server| self.is_locked(*server)) {
            return rows;
        }
        let mut groups: Vec<Vec<Row<'_>>> = servers
            .iter()
            .map(|server| vec![Row::Server(*server)])
            .collect();
        for row in rows {
            let server = row.server();
            let place = servers.iter().position(|other| *other == server);
            groups[place.unwrap_or_default()].push(row);
        }
        groups.into_iter().flatten().collect()
    }
}

pub fn basket(ui: &mut Ui<'_>, mut panel: Panel<'_>, images: &mut Images) {
    let height = ui.window_size().1;
    let (above, below) = if height <= LOW {
        (16.0, 16.0)
    } else {
        (24.0, 16.0)
    };
    let area = ui.column().fill().pt(above).pb(below);
    area.bg(theme::BASKET_BG).children(|ui| {
        if !panel.sync.is_idle() {
            let area = ui.column().fill().px(24);
            return area.children(|ui| sync::panel(ui, panel.sync, panel.text, panel.actions));
        }
        // What is under the items has a height of its own. The items get what that leaves, and
        // where it leaves them too little, everything scrolls.
        ui.scroll().fill().children(|ui| {
            let area = ui.column().w_fill().px(24).min_h(height - above - below);
            area.children(|ui| shown(ui, &mut panel, images));
        });
    });
}

/// The items, or what stands for them, and what is under them.
fn shown(ui: &mut Ui<'_>, panel: &mut Panel<'_>, images: &mut Images) {
    if panel.desk.devices.selected_path.is_none() {
        header(ui, panel, 0, false);
        placeholder(ui, IconName::Usb, &panel.t("basket.select_device"));
        footer(ui, |ui| {
            destinations(ui, panel);
            folders(ui, panel);
        });
        actions(ui, panel, false, false);
        return;
    }
    if panel.desk.is_loading() {
        header(ui, panel, 0, false);
        let area = ui.column().fill().min_h(LEAST);
        area.children(|ui| super::waiting(ui, &panel.t("library.loading.pending")));
        return footer(ui, |ui| destinations(ui, panel));
    }
    let rows = panel.rows();
    let listed = |row: &&Row<'_>| !matches!(row, Row::Server(_));
    let count = rows.iter().filter(listed).count();
    drop(rows);
    header(ui, panel, count, count > 0);
    if count == 0 {
        placeholder(ui, IconName::ShoppingCart, &panel.t("basket.empty"));
        footer(ui, |ui| {
            destinations(ui, panel);
            filling(ui, panel);
            proposed(ui, panel);
            folders(ui, panel);
        });
        let ready = panel.basket.proposed || panel.desk.devices.syncs_without_items();
        actions(ui, panel, ready, false);
        return;
    }
    list(ui, panel, images);
    footer(ui, |ui| {
        destinations(ui, panel);
        summary(ui, panel);
        capacity(ui, panel);
        filling(ui, panel);
        proposed(ui, panel);
        folders(ui, panel);
    });
    actions(ui, panel, true, true);
}

fn header(ui: &mut Ui<'_>, panel: &mut Panel<'_>, count: usize, full: bool) {
    let row = ui.row().w_fill().h(HEADER).pb(16).gap(12).items_center();
    row.children(|ui| {
        ui.heading(panel.t("basket.title"));
        let tone = if count > 0 {
            cpui::Tone::Accent
        } else {
            cpui::Tone::Neutral
        };
        let saves = full && panel.servers.writes_playlists;
        if !saves {
            ui.spacer();
        }
        ui.badge(count).tone(tone);
        if saves {
            ui.spacer();
            let label = panel.t("basket.actions.save_as_playlist");
            let button = ui.button(&label).icon(IconName::PlaySquare).icon_only();
            if button.tooltip(&label).ghost().small().clicked() {
                panel.actions.push(Action::SaveBasketAs);
            }
        }
    });
}

fn placeholder(ui: &mut Ui<'_>, icon: IconName, words: &str) {
    ui.column()
        .fill()
        .min_h(LEAST)
        .center()
        .gap(12)
        .children(|ui| {
            ui.icon(icon).size(40).text_color(theme::INK.alpha(0.4));
            ui.text(words).text_color(theme::INK.alpha(0.72));
        });
}

fn footer(ui: &mut Ui<'_>, content: impl FnOnce(&mut Ui<'_>)) {
    ui.column().w_fill().pt(12).gap(GAP).children(content);
}

fn list(ui: &mut Ui<'_>, panel: &mut Panel<'_>, images: &mut Images) {
    let mut chosen = Vec::new();
    let rows = panel.rows();
    ui.column().fill().min_h(LEAST).children(|ui| {
        let list = ui.list(rows.len()).fill().estimated_row_height(78);
        list.row_key(|row| rows[row].key()).show(|ui, row| {
            let area = ui.column().w_fill().pb(GAP);
            area.children(|ui| match &rows[row] {
                Row::Server(server) => group(ui, panel, *server),
                Row::Item(item) => {
                    if item_card(ui, panel, item, images) {
                        chosen.push(Action::TakeOut(item.id.clone()));
                    }
                }
                Row::Fill(server, pipeline) => {
                    if fill_card(ui, panel, server, pipeline) {
                        chosen.push(Action::StopFilling((*server).to_owned()));
                    }
                }
            });
        });
    });
    drop(rows);
    panel.actions.append(&mut chosen);
}

fn group(ui: &mut Ui<'_>, panel: &Panel<'_>, server: Option<&str>) {
    let (name, icon) = panel.server_name(server);
    ui.row().w_fill().gap(6).items_center().children(|ui| {
        ui.icon(icon).size(13).text_color(theme::INK.alpha(0.5));
        let name = ui.text(name).text_size(11.2).font_semibold();
        name.text_color(theme::INK.alpha(0.5)).truncate();
        ui.column()
            .w_fill()
            .children(|ui| rule(ui, theme::BORDER_SOFT));
    });
}

/// A card of the list. Returns true when it is to be taken out.
fn card(
    ui: &mut Ui<'_>,
    border: (f32, Color),
    remove: Option<&str>,
    picture: impl FnOnce(&mut Ui<'_>),
    words: impl FnOnce(&mut Ui<'_>),
) -> bool {
    let card = ui.row().w_fill().min_h(66).p(8).gap(12).items_center();
    let card = card.bg(theme::FILL).rounded(8).border(border.0, border.1);
    card.hover(|style| {
        style
            .bg(theme::FILL_HOVER)
            .border(border.0, theme::ACCENT.alpha(0.26))
    })
    .children(|ui| {
        picture(ui);
        ui.column().w_fill().children(words);
        remove.is_some_and(|label| {
            let button = ui.button(label).icon(IconName::Close).icon_only();
            button.tooltip(label).ghost().small().clicked()
        })
    })
}

/// An icon in place of artwork.
fn picture(ui: &mut Ui<'_>, icon: IconName, color: Color) {
    let area = ui.column().size(48, 48).center().rounded(3);
    area.bg(color.alpha(0.12)).children(|ui| {
        ui.icon(icon).size(22).text_color(color);
    });
}

fn item_card(ui: &mut Ui<'_>, panel: &Panel<'_>, item: &BasketItem, images: &mut Images) -> bool {
    let text = panel.text;
    let locked = panel.is_locked(item.server_id.as_deref());
    let size = panel.desk.item_size(item, panel.server());
    let remove = text.with("basket.actions.remove_named", &[("name", &item.name)]);
    let border = match &*item.kind {
        "MusicArtist" | "MusicGenre" => (1.5, theme::ACCENT.alpha(0.2)),
        _ => (1.0, theme::BORDER_SOFT),
    };
    card(
        ui,
        border,
        (!locked).then_some(&*remove),
        |ui| match &*item.kind {
            "MusicArtist" => picture(ui, IconName::User, theme::ACCENT),
            "MusicGenre" => picture(ui, IconName::MusicNote, theme::ACCENT),
            _ if locked => {
                let area = ui.column().size(48, 48).center().rounded(3);
                let area = area.bg(theme::FILL_HOVER);
                let ((), area) = area.children_with_response(|ui| {
                    ui.icon(IconName::Lock).size(18).text_color(theme::INK_DIM);
                });
                ui.hover_card(&area).children(|ui| {
                    ui.text(text.get("basket.locked_hint")).text_size(13);
                });
            }
            kind => {
                let art = ui.stack().size(48, 48).rounded(3).overflow_hidden();
                art.children(|ui| artwork(ui, item.cover.as_deref(), 48.0, kind, images));
            }
        },
        |ui| {
            ui.text(&item.name).text_size(13.6).font_medium().truncate();
            let meta = ui.text(meta(item, size, text)).text_size(12);
            meta.text_color(theme::INK_DIM).truncate();
            reserve(ui, size, text);
        },
    )
}

fn fill_card(ui: &mut Ui<'_>, panel: &Panel<'_>, server: &str, pipeline: &Pipeline) -> bool {
    let text = panel.text;
    let (name, icon) = panel.server_name(Some(server));
    let title = text.get("basket.autofill.slot");
    let remove = text.with("basket.actions.remove_named", &[("name", &title)]);
    let locked = panel.is_locked(Some(server));
    let size = format_size(panel.desk.fill_size(pipeline));
    let hours = pipeline.seconds / 3600.0;
    let hours = if hours < 10.0 {
        format!("{hours:.1}")
    } else {
        format!("{hours:.0}")
    };
    let values = [("server", &*name), ("size", &size), ("hours", &hours)];
    let readout = if pipeline.seconds > 0.0 {
        text.with("basket.autofill.slot_readout_duration", &values)
    } else {
        text.with("basket.autofill.slot_readout", &values)
    };
    card(
        ui,
        (1.5, theme::ACCENT.alpha(0.35)),
        (!locked).then_some(&*remove),
        |ui| picture(ui, IconName::Sparkle, theme::ACCENT),
        |ui| {
            ui.row().gap(6).items_center().children(|ui| {
                ui.icon(icon).size(13).text_color(theme::INK_DIM);
                ui.text(&title).text_size(13.6).font_medium().truncate();
            });
            ui.text(&readout).text_size(12).text_color(theme::INK_DIM);
            if pipeline.falls_back {
                let hint = ui.text(text.get("basket.autofill.fallback_hint"));
                hint.text_size(12).text_color(theme::INK.alpha(0.5));
            }
        },
    )
}

/// In place of what the daemon has yet to count.
const UNKNOWN: &str = "…";

/// The size that is expected, or what is set aside while that is not known.
fn told(size: Size, text: &Strings) -> String {
    if size.bytes == 0 {
        return UNKNOWN.into();
    }
    match size.split {
        Some((expected, _)) => format_size(expected),
        None => text.with(
            "basket.size.reserved",
            &[("size", &format_size(size.bytes))],
        ),
    }
}

fn reserve(ui: &mut Ui<'_>, size: Size, text: &Strings) {
    if let Some(reserve) = size.reserve() {
        let size = format_reserve(reserve);
        let line = ui.text(text.with("basket.size.reserve", &[("size", &size)]));
        line.text_size(12).text_color(theme::INK_DIM);
    }
}

fn meta(item: &BasketItem, size: Size, text: &Strings) -> String {
    let count = item.tracks();
    let count = count.map_or(UNKNOWN.into(), |count| count.to_string());
    let size = told(size, text);
    let label = match item.kind.as_str() {
        "MusicArtist" => {
            let values = [("count", &*count), ("size", &size)];
            return text.with("basket.item.artist_meta", &values);
        }
        "MusicGenre" => {
            let values = [("count", &*count), ("size", &size)];
            return text.with("basket.item.genre_meta", &values);
        }
        "Book" => text.get("basket.item.type.book"),
        "BookAuthor" => text.get("basket.item.type.book_author"),
        "BookPart" => text.get("basket.item.type.book_part"),
        "PodcastShow" => text.get("basket.item.type.podcast_show"),
        "PodcastEpisode" => text.get("basket.item.type.podcast_episode"),
        "Playlist" => text.get("basket.item.type.playlist"),
        "FavoriteArtist" => text.get("basket.item.type.favorites"),
        "MusicAlbum" | "FavoriteAlbum" => text.get("basket.item.type.album"),
        other => other.to_owned(),
    };
    let values = [("label", &*label), ("count", &count), ("size", &size)];
    text.with("basket.item.meta", &values)
}

/// The icon of a device, by the name the current UI saves.
pub fn device_icon(name: Option<&str>) -> IconName {
    match name {
        Some("phone-fill") => IconName::Smartphone,
        Some("watch") => IconName::Clock,
        Some("sd-card") => IconName::Save,
        Some("headphones") => IconName::Headphones,
        Some("music-note-list") => IconName::ListOrdered,
        _ => IconName::Usb,
    }
}

/// The devices to choose from, and those that could not be opened.
fn destinations(ui: &mut Ui<'_>, panel: &mut Panel<'_>) {
    let devices = &panel.desk.devices;
    let to_devices = |to: &&Destination| to.place != Place::Playback;
    let places: Vec<&Destination> = devices.destinations.iter().filter(to_devices).collect();
    if places.is_empty() && devices.issues.is_empty() {
        return;
    }
    let text = panel.text;
    ui.column().w_fill().gap(6).children(|ui| {
        ui.flow().w_fill().gap(8).children(|ui| {
            for to in places {
                ui.key(&to.name, |ui| {
                    if let Some(action) = destination(ui, to, panel.desk.is_going(), text) {
                        panel.actions.push(action);
                    }
                });
            }
        });
        for issue in &devices.issues {
            let device = text.get("destination.device");
            let name = issue.display_name.as_ref().unwrap_or(&device);
            let key = format!("destination.failure.{}", issue.code);
            let told = ui.text(text.with(&key, &[("name", name)]));
            told.text_size(12.8).text_color(theme::AMBER);
        }
    });
}

fn destination(ui: &mut Ui<'_>, to: &Destination, busy: bool, text: &Strings) -> Option<Action> {
    let new = matches!(to.place, Place::Pending(_));
    let named = text.with("destination.setup_named", &[("name", &to.name)]);
    let label = if new {
        format!("{} — {}", to.name, text.get("destination.setup"))
    } else {
        to.name.clone()
    };
    let chip = Theme {
        border: if to.selected {
            theme::ACCENT
        } else {
            theme::BORDER
        },
        border_strong: if to.selected {
            theme::ACCENT
        } else {
            theme::BORDER
        },
        foreground: if to.selected {
            theme::INK
        } else {
            theme::INK_DIM
        },
        surface: if to.selected {
            theme::FILL_HOVER
        } else {
            theme::FILL
        },
        ..ui.theme()
    };
    let mut pressed = false;
    ui.with_theme(chip, |ui| {
        let button = ui.button(label).outline();
        let button = button.when(new, |button| button.aria_label(named));
        let button = button.when(!new, |button| button.icon(device_icon(to.icon.as_deref())));
        pressed = button.loading(busy && to.selected).clicked();
    });
    if to.selected && !new {
        let label = text.get("basket.device.settings");
        let gear = ui
            .button(&label)
            .icon(IconName::Gear)
            .icon_only()
            .tooltip(&label);
        return gear.ghost().clicked().then_some(Action::DeviceSettings);
    }
    pressed.then(|| match &to.place {
        Place::Pending(id) => Action::SetUp(id.clone()),
        place => Action::Choose(place.clone()),
    })
}

fn summary(ui: &mut Ui<'_>, panel: &Panel<'_>) {
    let text = panel.text;
    ui.column().w_fill().gap(2).children(|ui| {
        let count = panel.basket.tracks();
        let count = count.map_or(UNKNOWN.into(), |count| count.to_string());
        let size = if panel.basket.items().is_empty() {
            format_size(0)
        } else {
            told(panel.desk.size, text)
        };
        let values = [("count", &*count), ("size", &size)];
        ui.text(text.with("basket.summary.tracks_size", &values))
            .text_size(14.4);
        reserve(ui, panel.desk.size, text);
        if panel.desk.kbps().is_some() {
            let note = ui.text(text.get("device.scan.estimate")).text_size(12);
            note.text_color(theme::INK_DIM);
        }
    });
}

fn capacity(ui: &mut Ui<'_>, panel: &Panel<'_>) {
    let text = panel.text;
    let size = panel.desk.size;
    let Some(capacity) = panel.desk.capacity else {
        if panel.desk.storage.is_none() && size.bytes > 0 {
            ui.column().w_fill().gap(6).children(|ui| {
                bar(ui, &[], text.get("basket.no_device_connected"));
                let words = ui.text(text.get("basket.no_device_connected"));
                words.text_size(12).text_color(theme::INK_DIM);
            });
        }
        return;
    };
    let with = |key: &str, size: String| text.with(key, &[("size", &size)]);
    let (status, color) = status(&capacity, text);
    let fills = (capacity.autofill_bytes > 0).then(|| {
        let size = format_size(capacity.autofill_bytes);
        with("basket.capacity.autofill_used", size)
    });
    let mut told = vec![with("basket.capacity.selection", self::told(size, text))];
    if let Some((expected, _)) = size.split {
        told.push(with("basket.size.expected", format_size(expected)));
    }
    if let Some(reserve) = size.reserve() {
        told.push(with("basket.size.reserve", format_reserve(reserve)));
    }
    told.extend(fills.clone());
    told.push(status.clone());
    let faint = theme::ACCENT.alpha(0.35);
    ui.column().w_fill().gap(6).children(|ui| {
        let parts = [
            (capacity.used, theme::INK.alpha(0.25)),
            (capacity.selected, color),
            (capacity.autofill, faint),
        ];
        bar(ui, &parts, told.join("; "));
        ui.row().gap(6).items_center().children(|ui| {
            let icon = if capacity.zone == Zone::Fits {
                IconName::Success
            } else {
                IconName::Warning
            };
            ui.icon(icon).size(14).text_color(color);
            let ink = if capacity.zone == Zone::Fits {
                theme::INK_DIM
            } else {
                color
            };
            ui.text(status).text_size(12.8).text_color(ink);
        });
        if let Some(fills) = fills {
            ui.row().gap(6).items_center().children(|ui| {
                ui.row().size(8, 8).rounded(2).bg(faint).children(|_| {});
                ui.text(fills).text_size(12.8).text_color(theme::INK_DIM);
            });
        }
    });
}

fn status(capacity: &Capacity, text: &Strings) -> (String, Color) {
    let left = capacity.remaining.unsigned_abs();
    let left = u64::try_from(left).unwrap_or(u64::MAX);
    let (key, size, color) = match capacity.zone {
        Zone::Over => ("basket.capacity.exceeds", left, theme::DANGER),
        Zone::Tight => ("basket.capacity.tight_fit", left, theme::AMBER),
        Zone::Fits if capacity.autofill_bytes > 0 => {
            let free = left.saturating_sub(capacity.autofill_bytes);
            ("basket.capacity.available", free, theme::ACCENT)
        }
        Zone::Fits => ("basket.capacity.remaining", left, theme::ACCENT),
    };
    (text.with(key, &[("size", &format_size(size))]), color)
}

/// Parts of the whole, one after the other.
fn bar(ui: &mut Ui<'_>, parts: &[(f64, Color)], told: String) {
    let area = ui.canvas(cpui::Sizing::FILL, 8).rounded(4);
    let area = area.aria_role(cpui::accesskit::Role::Image);
    area.aria_label(told).paint(|painter| {
        let (all, h) = painter.size();
        let rect = |x, w| cpui::Rect { x, y: 0.0, w, h };
        painter.rect(rect(0.0, all), theme::BORDER_SOFT);
        let mut x = 0.0;
        for (part, color) in parts {
            let w = all * *part as f32;
            painter.rect(rect(x, w), *color);
            x += w;
        }
    });
}

/// Auto-fill, and syncing without being asked.
fn filling(ui: &mut Ui<'_>, panel: &mut Panel<'_>) {
    let ready = panel.desk.folders.as_ref();
    if !ready.is_some_and(|folders| folders.has_manifest) {
        return;
    }
    let text = panel.text;
    module(ui, |ui| {
        let server = panel.server();
        let on = server.is_some_and(|server| panel.desk.fills().contains_key(server));
        let caption = text.get(match server {
            None => "basket.autofill.select_server",
            Some(_) if on => "basket.autofill.enabled_summary",
            Some(_) => "basket.autofill.hint",
        });
        let look = Look {
            icon: Some(IconName::Sparkle),
            small: true,
            wide: false,
            enabled: server.is_some(),
            busy: panel.desk.configuring,
            ..Look::new(ButtonVariant::Outline)
        };
        let room = ui.available_width();
        let label = text.get("basket.autofill.configure");
        // Its caption goes beside it where there is room for a word or two.
        let beside = room - long_button::width(&label, 13.0) - 48.0 >= 80.0;
        let area = if beside {
            ui.row().w_fill().gap(8).items_center()
        } else {
            ui.column().w_fill().gap(8)
        };
        let pressed = area.children(|ui| {
            let pressed = long_button(ui, &label, look, room);
            let caption = ui.text(caption).text_size(12).text_color(theme::INK_DIM);
            caption.w_fill();
            pressed
        });
        if pressed {
            panel.actions.push(Action::Fill(Fill::Open));
        }
        let mut auto = panel.desk.devices.auto_sync;
        let label = text.get("basket.autofill.auto_sync_on_connect");
        let line = ui.row().w_fill().gap(8).items_center();
        let (switched, line) = line.children_with_response(|ui| {
            // Beside it and not on it, where the words would not go to the next line.
            let switch = ui.switch(&mut auto, "").aria_label(&label);
            let changed = switch.changed();
            let words = ui.text(&label).aria_role(Role::GenericContainer);
            words.w_fill();
            changed
        });
        if switched || line.clicked() {
            panel.actions.push(Action::AutoSync(auto == switched));
        }
        let hint = ui.text(text.get("basket.autofill.auto_sync_hint"));
        hint.text_size(12).text_color(theme::INK_DIM);
    });
}

fn module(ui: &mut Ui<'_>, content: impl FnOnce(&mut Ui<'_>)) {
    let area = ui.column().w_fill().p(12).gap(8).rounded(8);
    let area = area.bg(theme::FILL).border(1, theme::BORDER_SOFT);
    area.children(content);
}

fn proposed(ui: &mut Ui<'_>, panel: &Panel<'_>) {
    if !panel.basket.proposed {
        return;
    }
    let area = ui.row().w_fill().px(12).py(8).gap(9.6).items_center();
    let area = area.rounded(4).bg(theme::FILL);
    area.border(1, theme::BORDER_SOFT).children(|ui| {
        ui.icon(IconName::Sync).size(16).text_color(theme::PRIMARY);
        let words = ui.text(panel.t("basket.sync.proposed"));
        words.text_size(12.8).text_color(theme::INK_DIM);
    });
}

/// A warning in two lines. Returns whether its button, if it has one, is pressed.
fn banner(
    ui: &mut Ui<'_>,
    icon: IconName,
    title: &str,
    words: &str,
    button: Option<(&str, bool)>,
) -> bool {
    // Long words beside the others would leave these no room.
    let room = ui.available_width() * 0.33;
    let is_long = button.is_some_and(|(label, _)| long_button::width(label, 13.0) > room);
    let (below, beside) = if is_long {
        (button, None)
    } else {
        (None, button)
    };
    let press = |ui: &mut Ui<'_>, (label, primary): (&str, bool)| {
        let button = ui.button(label).small();
        let button = if primary {
            button.primary()
        } else {
            button.outline()
        };
        button.clicked()
    };
    let area = ui.row().w_fill().px(12).py(8).gap(8).items_center();
    let area = area.rounded(4).bg(theme::AMBER.alpha(0.12));
    area.border(1, theme::AMBER.alpha(0.3)).children(|ui| {
        ui.icon(icon).size(16).text_color(theme::AMBER);
        let pressed = ui.column().w_fill().gap(4).children(|ui| {
            let title = ui.text(title).text_size(13.6).font_semibold();
            title.text_color(theme::AMBER);
            ui.text(words).text_size(12.8).text_color(theme::AMBER);
            below.is_some_and(|button| press(ui, button))
        });
        pressed || beside.is_some_and(|button| press(ui, button))
    })
}

fn folders(ui: &mut Ui<'_>, panel: &mut Panel<'_>) {
    let text = panel.text;
    let Some(found) = panel.desk.folders.clone() else {
        return module(ui, |ui| {
            ui.row().gap(6).items_center().children(|ui| {
                ui.icon(IconName::Usb).size(14).text_color(theme::INK_DIM);
                let words = ui.text(text.get("basket.device.connect_to_view_folders"));
                words.text_size(12.8).text_color(theme::INK_DIM);
            });
        });
    };
    if panel.desk.devices.dirty && found.has_manifest {
        let label = text.get("basket.manifest.open_repair");
        let pressed = banner(
            ui,
            IconName::Warning,
            &text.get("basket.manifest.dirty"),
            &text.get("basket.manifest.interrupted"),
            Some((&label, false)),
        );
        if pressed {
            panel.actions.push(Action::OpenRepair);
        }
    }
    if !found.has_manifest {
        let label = text.get("basket.device.initialize");
        let pressed = banner(
            ui,
            IconName::Usb,
            &text.get("basket.device.new_detected"),
            &text.get("basket.device.click_initialize"),
            Some((&label, true)),
        );
        if pressed
            && let Some(Place::Pending(id)) = panel.desk.devices.pending().map(|to| &to.place)
        {
            panel.actions.push(Action::SetUp(id.clone()));
        }
        return;
    }
    if panel.desk.relocated.as_ref() == Some(&found.device_path) {
        let title = text.get("basket.device.folder_layout_changed");
        let words = text.get("basket.device.relocation_hint");
        banner(ui, IconName::Sync, &title, &words, None);
    }
    module(ui, |ui| {
        folder_list(ui, &found, &mut panel.desk.folders_open, text)
    });
}

fn folder_list(ui: &mut Ui<'_>, found: &Folders, open: &mut bool, text: &Strings) {
    let managed = found.managed_count.to_string();
    let protected = found.unmanaged_count.to_string();
    let others = if found.over_mtp() {
        text.get("basket.device.mtp_no_folder_enum")
    } else {
        text.with("basket.device.protected_count", &[("count", &protected)])
    };
    let managed = text.with("basket.device.managed_count", &[("count", &managed)]);
    let title = Theme {
        font_size: 13.6,
        foreground: theme::INK_DIM,
        ..ui.theme()
    };
    ui.with_theme(title, |ui| {
        fold(
            ui,
            text.get("basket.device.folders").to_uppercase(),
            Some(open),
            |ui| {
                if found.folders.is_empty() {
                    let none = ui.text(text.get("basket.device.no_folders_found"));
                    none.text_size(12.8).text_color(theme::INK_DIM);
                }
                let height = (found.folders.len() as f32 * 30.0).min(250.0);
                ui.scroll().w_fill().h(height).children(|ui| {
                    for folder in &found.folders {
                        let (icon, key, ink) = if folder.is_managed {
                            (IconName::Unlock, "basket.device.managed", theme::ACCENT)
                        } else {
                            (
                                IconName::ShieldCheck,
                                "basket.device.protected",
                                theme::INK_DIM,
                            )
                        };
                        let row = ui.row().w_fill().h(30).gap(8).items_center();
                        row.children(|ui| {
                            ui.icon(icon).size(14).text_color(ink);
                            ui.column().w_fill().children(|ui| {
                                ui.text(&folder.name).text_size(12.8).truncate();
                            });
                            ui.text(text.get(key)).text_size(12).text_color(ink);
                        });
                    }
                });
            },
        );
    });
    let counts = ui.text(format!("{managed} | {others}")).text_size(12);
    counts.text_color(theme::INK_DIM);
}

/// The button that starts a sync, with a menu to copy everything again.
fn start(ui: &mut Ui<'_>, panel: &mut Panel<'_>, ready: bool, full: bool) {
    let text = panel.text;
    if panel.desk.devices.dirty && panel.desk.devices.selected_path.is_some() {
        let look = Look {
            icon: Some(IconName::Warning),
            enabled: false,
            ..Look::new(ButtonVariant::Secondary)
        };
        let room = ui.available_width();
        long_button(
            ui,
            &text.get("basket.actions.repair_manifest_first"),
            look,
            room,
        );
        return;
    }
    let menu = if full { 44.0 } else { 0.0 };
    let room = ui.available_width() - menu;
    ui.row().w_fill().gap(4).items_center().children(|ui| {
        let look = Look {
            icon: Some(IconName::Download),
            enabled: ready,
            ..Look::new(ButtonVariant::Primary)
        };
        if long_button(ui, &text.get("basket.actions.start_sync"), look, room) {
            panel.actions.push(Action::StartSync(false));
        }
        if !full {
            return;
        }
        let label = text.get("basket.actions.sync_options");
        let more = ui.button(&label).icon(IconName::ChevronDown).icon_only();
        let more = more.tooltip(&label).primary().disabled(!ready).response();
        ui.dropdown_menu(&more).children(|ui| {
            let force = ui.menu_item(text.get("basket.actions.force_sync"));
            if force.icon(IconName::Refresh).clicked() {
                panel.actions.push(Action::StartSync(true));
            }
        });
    });
}

/// Starting a sync, and emptying the basket if there is something in it.
fn actions(ui: &mut Ui<'_>, panel: &mut Panel<'_>, ready: bool, full: bool) {
    let text = panel.text;
    ui.column().w_fill().pt(12).gap(12).children(|ui| {
        rule(ui, theme::BORDER);
        ui.column().w_fill().gap(4).children(|ui| {
            start(ui, panel, ready, full);
            if full {
                let clear = ui.button(text.get("basket.actions.clear_all"));
                if clear.ghost().small().w_fill().clicked() {
                    panel.actions.push(Action::ClearBasket);
                }
            }
        });
    });
}

/// Returns true when the dialog is closed without clearing.
pub fn clear_dialog(
    ui: &mut Ui<'_>,
    items: usize,
    text: &Strings,
    actions: &mut Vec<Action>,
) -> bool {
    let mut cancelled = false;
    let title = text.get("basket.actions.clear_all");
    let closed = dialog(ui, CLEAR_DIALOG, &title, false, |ui| {
        ui.column().w_fill().gap(16).children(|ui| {
            let count = items.to_string();
            ui.text(text.with("basket.confirm.clear_all", &[("count", &count)]));
            let (cancel, clear) = buttons(ui, text, "basket.actions.clear_all", true, false);
            cancelled = cancel;
            if clear {
                actions.push(Action::ConfirmClear);
            }
        });
    });
    closed || cancelled
}
