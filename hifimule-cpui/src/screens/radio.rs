//! The settings of the radio.

use cpui::accesskit::Role;
use cpui::{Align, IconName, Key, Place, Response, Side, Theme, Ui};

use super::playing::Playing;
use crate::app::radio::Set;
use crate::state::radio::{Focus, KINDS, LIBRARY, ORDERS, Source};
use crate::theme;

/// Below this everything is in one column.
const NARROW: f32 = 560.0;

/// A panel of the page, with a border.
pub fn panel(ui: &mut Ui<'_>, content: impl FnOnce(&mut Ui<'_>)) {
    let look = Theme {
        control_height: 37.0,
        font_size: 14.0,
        ..ui.theme()
    };
    ui.with_theme(look, |ui| {
        let panel = ui.column().w_fill().p(16).gap(11).bg(theme::FILL);
        panel.border(1, theme::BORDER).rounded(8).children(content);
    });
}

fn focus(ui: &mut Ui<'_>, page: &mut Playing<'_>, control: &Response, wanted: Focus) {
    if page.radio.focus == Some(wanted) {
        page.radio.focus = None;
        ui.focus(control);
        ui.scroll_into_view(control);
    }
}

pub fn settings(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    panel(ui, |ui| {
        ui.heading(page.t("playback.selection.title"));
        let about = ui.text(page.t("playback.selection.description"));
        about.text_size(14).text_color(theme::INK_DIM);
        let mut sources = std::mem::take(&mut page.radio.sources);
        for (index, source) in sources.iter_mut().enumerate() {
            ui.key(source.key, |ui| row(ui, index, source, page));
        }
        page.radio.sources = sources;
        let orders = ORDERS.map(|order| {
            let label = page.t(&format!("playback.selection.order.{order}"));
            (order.to_owned(), label)
        });
        let loaded = page.radio.is_loaded();
        let label = page.t("playback.selection.order");
        let changed = ui.field(&label).children(|ui| {
            let select = ui.select(&mut page.radio.order, &orders).w_fill();
            let select = select.disabled(!loaded);
            select.aria_label(&label).changed()
        });
        if changed {
            page.set(Set::Changed);
        }
        let error = page.radio.seed_error.clone();
        let field = ui.field(page.t("playback.selection.seed"));
        let field = field.description(page.t("numeric.seed_hint"));
        let field = match &error {
            Some(error) => field.error(error),
            None => field,
        };
        let seed = field.children(|ui| {
            let input = ui.text_input(&mut page.radio.seed).w_fill();
            input.disabled(!loaded).response()
        });
        if seed.changed() {
            page.set(Set::Seed);
        }
        focus(ui, page, &seed, Focus::Seed);
        controls(ui, page);
        if let Some(told) = page.radio.told {
            ui.text(page.t(told)).w_fill();
        }
    });
}

fn controls(ui: &mut Ui<'_>, page: &mut Playing<'_>) {
    let has_servers = page.servers.music().next().is_some();
    ui.flow().w_fill().gap(8).children(|ui| {
        let add = ui.button(page.t("playback.selection.add")).outline();
        let add = add.disabled(!page.radio.can_add(has_servers)).response();
        if add.clicked() {
            page.set(Set::Add);
        }
        focus(ui, page, &add, Focus::Add);
        let save = ui.button(page.t("playback.selection.save")).outline();
        let save = save.loading(page.radio.saving);
        if save.disabled(!page.radio.can_save()).clicked() {
            page.set(Set::Save);
        }
        let start = ui.button(page.t("playback.selection.start")).primary();
        if start.disabled(!page.radio.can_start()).clicked() {
            page.set(Set::Start);
        }
        let cancel = ui.button(page.t("playback.selection.cancel")).outline();
        if cancel.disabled(!page.radio.can_cancel()).clicked() {
            page.set(Set::Cancel);
        }
    });
}

fn row(ui: &mut Ui<'_>, index: usize, source: &mut Source, page: &mut Playing<'_>) {
    let servers: Vec<(String, String)> = page
        .servers
        .music()
        .filter_map(|server| Some((server.server_id.clone()?, server.label(page.text))))
        .collect();
    // It can be kept where it was set, but not chosen.
    let library = source.is_library().then_some(LIBRARY);
    let kinds: Vec<(String, String)> = library
        .into_iter()
        .chain(KINDS)
        .map(|kind| {
            let label = page.t(&format!("playback.selection.kind.{kind}"));
            (kind.to_owned(), label)
        })
        .collect();
    let narrow = ui.available_width() < NARROW;
    let fields = |ui: &mut Ui<'_>| {
        let label = page.t("playback.selection.server");
        let server = ui.field(&label).children(|ui| {
            let select = ui.select(&mut source.server, &servers).w_fill();
            select.aria_label(&label).response()
        });
        focus(ui, page, &server, Focus::Source(source.key));
        let label = page.t("playback.selection.kind");
        let kind = ui.field(&label).children(|ui| {
            let select = ui.select(&mut source.kind, &kinds).w_fill();
            select.aria_label(&label).changed()
        });
        if server.changed() || kind {
            page.set(Set::Restart(source.key));
        }
        picker(ui, source, page);
    };
    if narrow {
        ui.column().w_fill().gap(8).children(fields);
    } else {
        ui.row().w_fill().gap(8).items_end().children(fields);
    }
    ui.flow().w_fill().gap(8).items_center().children(|ui| {
        if source.has_more {
            let more = ui.button(page.t("playback.selection.more"));
            let more = more.small().outline().disabled(source.loading);
            if more.clicked() {
                source.open = true;
                page.radio.focus = Some(Focus::Input(source.key));
                page.set(Set::More(source.key));
            }
        }
        let label = page.t("playback.selection.remove");
        let remove = ui.button(&label).icon(IconName::Close).small().outline();
        let remove = remove.aria_label(format!("{label} {}", index + 1));
        if remove.clicked() {
            page.set(Set::Remove(source.key));
        }
        if let Some(told) = source.told {
            ui.text(page.t(told)).text_sm().text_color(theme::INK_DIM);
        }
    });
}

/// The field a source is looked for in, with what is offered below it.
fn picker(ui: &mut Ui<'_>, source: &mut Source, page: &mut Playing<'_>) {
    let label = page.t("playback.selection.input");
    if source.is_library() {
        let mut library = page.t("playback.selection.kind.library");
        ui.field(&label).children(|ui| {
            let input = ui.text_input(&mut library).w_fill();
            input.disabled(true);
        });
        return;
    }
    if source.focused && !source.options.is_empty() {
        if ui.take_key(Key::Down) {
            source.step(true);
        } else if ui.take_key(Key::Up) {
            source.step(false);
        }
        if source.open {
            if ui.take_key(Key::Escape) {
                source.open = false;
            } else if let Some(active) = source.active
                && ui.take_key(Key::Enter)
            {
                page.set(Set::Choose(source.key, active));
            }
        }
    }
    let hint = page.t("playback.selection.choose");
    let input = ui.field(&label).children(|ui| {
        let input = ui.text_input(&mut source.typed).placeholder(hint);
        input.w_fill().response()
    });
    focus(ui, page, &input, Focus::Input(source.key));
    if input.changed() {
        page.set(Set::Typed(source.key));
    }
    let entered = input.focused() && !source.focused;
    if input.pressed() || (entered && !std::mem::take(&mut source.chosen)) {
        source.open = true;
    }
    source.focused = input.focused();
    if !source.open || source.options.is_empty() {
        return;
    }
    let place = Place::Anchored {
        anchor: input.rect(),
        side: Side::Bottom,
        align: Align::Start,
    };
    let list = ui.overlay_for(&input, place).w(input.rect().w).max_h(256);
    let list = list.bg(theme::SURFACE).rounded(8).shadow_lg();
    let list = list.border(1, theme::BORDER);
    let mut touched = false;
    let ((), list) = list.children_with_response(|ui| {
        ui.scroll().w_fill().max_h(254).children(|ui| {
            for index in 0..source.options.len() {
                touched |= ui.key(index, |ui| offer(ui, source, index, page));
            }
        });
    });
    // A press on the list takes the focus away before it is a click.
    if !input.focused() && !list.hovered() && !touched {
        source.open = false;
    }
}

/// Returns whether the pointer is on it.
fn offer(ui: &mut Ui<'_>, source: &Source, index: usize, page: &mut Playing<'_>) -> bool {
    let active = source.active == Some(index);
    let label = source.label(index);
    ui.stack().w_fill().h(34).children(|ui| {
        let fill = if active {
            theme::FILL_HOVER
        } else {
            theme::FILL
        };
        let row = ui.row().fill().px(11).items_center().bg(fill);
        row.children(|ui| {
            ui.text(&label).text_size(14).truncate();
        });
        let button = ui.button("").ghost().w_fill().aria_label(&label);
        let button = button.aria_role(Role::ListBoxOption).response();
        if active {
            ui.scroll_into_view(&button);
        }
        if button.clicked() {
            page.set(Set::Choose(source.key, index));
        }
        button.hovered() || button.pressed()
    })
}
