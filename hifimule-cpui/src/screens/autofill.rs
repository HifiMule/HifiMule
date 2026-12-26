//! The dialog that sets how a server fills the device.

use cpui::{IconName, Response, Ui};

use super::device::hint;
use super::{Action, dialog, rule};
use crate::app::autofill::Fill;
use crate::state::autofill::{
    Field, Filler, Focus, KINDS, List, Preview, Rule, Source, Stage, UNITS, WINDOWS, after_move,
    after_removal,
};
use crate::text::Strings;
use crate::theme;
use crate::widgets::failure::failure;

pub const DIALOG: &str = "auto-fill";
/// The settings scroll, so that the buttons under them are always there.
const SETTINGS: f32 = 640.0;
/// What the dialog takes beside its settings.
const AROUND: f32 = 210.0;
/// The first entry of a list that adds what is picked.
const ADD: &str = "";

/// What every part of the form needs beside its own values.
struct Form<'a> {
    text: &'a Strings,
    focus: &'a mut Option<Focus>,
    changed: bool,
}

impl Form<'_> {
    fn t(&self, key: &str) -> String {
        self.text.get(&format!("basket.autofill.{key}"))
    }

    fn named(&self, key: &str, name: &str) -> String {
        let key = format!("basket.autofill.{key}");
        self.text.with(&key, &[("name", name)])
    }

    fn focus(&mut self, ui: &mut Ui<'_>, control: &Response, wanted: Focus) {
        if *self.focus == Some(wanted) {
            *self.focus = None;
            ui.focus(control);
            ui.scroll_into_view(control);
        }
    }

    fn changed(&mut self, changed: bool) -> bool {
        self.changed |= changed;
        changed
    }
}

pub fn filler(ui: &mut Ui<'_>, filler: &mut Filler, text: &Strings, actions: &mut Vec<Action>) {
    let title = text.with(
        "basket.autofill.configure_title",
        &[("server", &filler.name)],
    );
    let mut cancelled = false;
    let closed = dialog(ui, DIALOG, &title, filler.saving, |ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            let height = SETTINGS.min(ui.window_size().1 - AROUND);
            let mut focus = filler.focus.take();
            let mut form = Form {
                text,
                focus: &mut focus,
                changed: false,
            };
            ui.scroll().w_fill().max_h(height).children(|ui| {
                let column = ui.column().w_fill().pr(12).gap(12);
                column.disabled(filler.saving).children(|ui| {
                    settings(ui, filler, &mut form);
                });
            });
            let changed = form.changed;
            filler.focus = focus;
            if changed {
                filler.changed();
            }
            preview(ui, filler, text);
            if let Some(error) = filler.error {
                failure(ui, text.get(error));
            }
            ui.flow().w_fill().gap(8).justify_end().children(|ui| {
                let preview = ui.button(text.get("basket.autofill.preview"));
                let preview = preview.outline().icon(IconName::Eye);
                let preview = preview.disabled(filler.saving).loading(filler.busy);
                if preview.clicked() {
                    actions.push(Action::Fill(Fill::Preview));
                }
                let cancel = ui.button(text.get("basket.actions.cancel")).outline();
                cancelled = cancel.disabled(filler.saving).clicked();
                let save = ui.button(text.get("basket.actions.save")).primary();
                let save = save.icon(IconName::Check).loading(filler.saving);
                if save.clicked() {
                    actions.push(Action::Fill(Fill::Save));
                }
            });
        });
    });
    if closed || cancelled {
        actions.push(Action::Fill(Fill::Close));
    }
}

fn settings(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let enable = ui.switch(&mut filler.draft.enabled, form.t("enable"));
    let enable = enable.changed();
    form.changed(enable);
    if filler.offers.podcasts {
        podcasts(ui, filler, form);
        return budget(ui, filler, form);
    }
    if filler.offers.genres {
        label(ui, &form.t("filter"));
        let genres = &mut filler.draft.exclude_genres;
        let hint = Some("genres_hint");
        words(ui, genres, "exclude_genres", hint, form);
    }
    rule(ui, theme::BORDER_SOFT);
    let mut advanced = filler.advanced;
    let folded = ui.collapsible(form.t("advanced")).open(&mut advanced);
    folded.children(|ui| {
        ui.column()
            .w_fill()
            .pt(8)
            .gap(16)
            .children(|ui| stages(ui, filler, form));
    });
    filler.advanced = advanced;
    budget(ui, filler, form);
}

fn podcasts(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    let modes = [
        (false, form.t("podcast_latest")),
        (true, form.t("podcast_selected")),
    ];
    ui.field(form.t("podcast_mode")).children(|ui| {
        let select = ui.select(&mut draft.picks_shows, &modes).w_fill();
        let select = select.changed();
        form.changed(select);
    });
    if draft.picks_shows {
        ui.text(form.t("podcast_pick_shows")).font_semibold();
        let shows = &filler.offers.shows;
        if shows.is_empty() {
            hint(ui, &form.t("podcast_no_shows"));
        } else {
            let height = (shows.len() as f32 * 32.0).min(192.0);
            ui.column().w_fill().h(height).children(|ui| {
                let list = ui.list(shows.len()).fill().row_height(32);
                list.show(|ui, row| {
                    let (id, title) = &shows[row];
                    let mut picked = draft.has_show(id);
                    let changed = ui.key(id, |ui| ui.checkbox(&mut picked, title).changed());
                    if form.changed(changed) {
                        draft.pick_show(id, picked);
                    }
                });
            });
        }
    }
    let recent = if draft.picks_shows {
        "podcast_recent"
    } else {
        "podcast_latest_count"
    };
    number(ui, &mut draft.recent, recent, None, form);
    toggle(ui, &mut draft.unplayed, "podcast_unplayed", None, form);
    hint(ui, &form.t("podcast_progress_fallback"));
}

fn budget(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    rule(ui, theme::BORDER_SOFT);
    label(ui, &form.t("budget_advanced"));
    let size = Some("size_budget_hint");
    number(ui, &mut draft.size, "size_budget", size, form);
    if !filler.advanced || filler.offers.podcasts {
        return;
    }
    number(ui, &mut draft.hours, "target_duration_hours", None, form);
    number(ui, &mut draft.headroom, "headroom_gb", None, form);
    let help = Some("encoding_from_goals_hint");
    toggle(ui, &mut draft.encoding, "encoding_from_goals", help, form);
}

/// What the last preview found, if nothing was changed since.
fn preview(ui: &mut Ui<'_>, filler: &Filler, text: &Strings) {
    let Some(words) = filler.shown.told(text) else {
        return;
    };
    let color = match &filler.shown {
        Preview::NoRoom | Preview::Found(0, _) => theme::INK_DIM,
        Preview::Failed => theme::DANGER,
        _ => theme::INK,
    };
    rule(ui, theme::BORDER_SOFT);
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        if filler.shown == Preview::Computing {
            ui.spinner();
        }
        let words = ui.text(words).text_size(14).text_color(color);
        if matches!(filler.shown, Preview::Found(1.., _)) {
            words.font_semibold();
        }
    });
}

fn label(ui: &mut Ui<'_>, words: &str) {
    ui.text(words).text_size(12.8).font_semibold();
}

fn sublabel(ui: &mut Ui<'_>, words: &str) {
    let words = ui.text(words).text_size(12).font_semibold();
    words.text_color(theme::INK_DIM);
}

/// A number with what it can be, or with what is wrong with it.
fn number(
    ui: &mut Ui<'_>,
    field: &mut Field,
    label: &str,
    help: Option<&str>,
    form: &mut Form<'_>,
) {
    let error = field.told(form.text);
    let shown = ui.field(form.t(label)).description(field.hint(form.text));
    let shown = shown.when_some(error, |shown, error| shown.error(error));
    let input = shown.children(|ui| ui.text_input(&mut field.typed).w_fill().response());
    if form.changed(input.changed()) {
        field.checked = true;
    }
    form.focus(ui, &input, Focus::Field(field.key));
    if let Some(help) = help {
        hint(ui, &form.t(help));
    }
}

fn words(
    ui: &mut Ui<'_>,
    typed: &mut String,
    label: &str,
    help: Option<&str>,
    form: &mut Form<'_>,
) {
    let field = ui.field(form.t(label));
    let help = help.map(|help| form.t(help));
    let field = field.when_some(help, |field, help| field.description(help));
    let changed = field.children(|ui| ui.text_input(typed).w_fill().changed());
    form.changed(changed);
}

fn toggle(
    ui: &mut Ui<'_>,
    on: &mut bool,
    label: &str,
    help: Option<&str>,
    form: &mut Form<'_>,
) -> bool {
    let changed = ui.switch(on, form.t(label)).changed();
    if let Some(help) = help {
        hint(ui, &form.t(help));
    }
    form.changed(changed)
}

/// A share of the whole, in steps of so many percent. Returns true if it was moved.
fn slider(ui: &mut Ui<'_>, share: &mut f64, step: u32, name: &str, form: &mut Form<'_>) -> bool {
    let mut percent = (*share * 100.0).round() as u32;
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        let slider = ui.slider(&mut percent, 0..=100).step(step).w_fill();
        let moved = slider.aria_label(name).changed();
        value(ui, &format!("{percent}%"));
        if moved {
            *share = f64::from(percent) / 100.0;
        }
        form.changed(moved)
    })
}

fn value(ui: &mut Ui<'_>, words: &str) {
    ui.row().min_w(40).justify_end().children(|ui| {
        let words = ui.text(words).text_size(11.2).tabular_nums(true);
        words.text_color(theme::INK_DIM);
    });
}

fn share(
    ui: &mut Ui<'_>,
    share: &mut f64,
    step: u32,
    label: &str,
    help: Option<&str>,
    form: &mut Form<'_>,
) {
    let name = form.t(label);
    ui.column().w_fill().gap(4).children(|ui| {
        sublabel(ui, &name);
        slider(ui, share, step, &name, form);
        if let Some(help) = help {
            hint(ui, &form.t(help));
        }
    });
}

fn icon(ui: &mut Ui<'_>, icon: IconName, name: &str, disabled: bool) -> Response {
    let button = ui.button(name).ghost().icon(icon).icon_only();
    button.tooltip(name).disabled(disabled).response()
}

/// Takes an entry out of its list, if its button is pressed.
fn remover(
    ui: &mut Ui<'_>,
    list: List,
    (index, count): (usize, usize),
    name: &str,
    form: &mut Form<'_>,
) -> bool {
    let name = form.named("remove_named", name);
    let button = icon(ui, IconName::Trash, &name, false);
    form.focus(ui, &button, Focus::Remove(list, index));
    let removed = form.changed(button.clicked());
    if removed {
        *form.focus = Some(after_removal(list, index, count - 1));
    }
    removed
}

/// The buttons that move an entry. Returns whether it goes up, if it moves.
fn movers(
    ui: &mut Ui<'_>,
    list: List,
    (index, count): (usize, usize),
    name: &str,
    form: &mut Form<'_>,
) -> Option<bool> {
    let mut moved = None;
    for (up, key, picture, last) in [
        (true, "move_up_named", IconName::ArrowUp, index == 0),
        (
            false,
            "move_down_named",
            IconName::ArrowDown,
            index + 1 == count,
        ),
    ] {
        let button = icon(ui, picture, &form.named(key, name), last);
        form.focus(ui, &button, Focus::Move(list, index, up));
        if form.changed(button.clicked()) {
            moved = Some(up);
        }
    }
    if let Some(up) = moved {
        *form.focus = Some(after_move(list, index, up, count));
    }
    moved
}

fn adder(ui: &mut Ui<'_>, list: List, label: &str, of: &str, form: &mut Form<'_>) -> bool {
    let name = form.t(label);
    let button = ui.button(&name).outline().small().icon(IconName::Plus);
    let button = button.aria_label(format!("{name}: {of}")).response();
    form.focus(ui, &button, Focus::Add(list));
    form.changed(button.clicked())
}

/// Adds what is picked from what is left.
fn picker(
    ui: &mut Ui<'_>,
    list: List,
    label: &str,
    left: &[&str],
    name: impl Fn(&str) -> String,
    form: &mut Form<'_>,
) -> Option<String> {
    if left.is_empty() {
        return None;
    }
    let label = form.t(label);
    let mut picked = ADD.to_owned();
    let first = std::iter::once((ADD.to_owned(), label.clone()));
    let rest = left.iter().map(|key| ((*key).to_owned(), name(key)));
    let options: Vec<_> = first.chain(rest).collect();
    let select = ui.select(&mut picked, &options).w_fill();
    let select = select.disabled_options(&[ADD.to_owned()]);
    let select = select.aria_label(&label).response();
    form.focus(ui, &select, Focus::Add(list));
    form.changed(select.changed() && picked != ADD)
        .then_some(picked)
}

/// A part of the advanced settings, which can be folded.
fn stage(
    ui: &mut Ui<'_>,
    filler: &mut Filler,
    which: Stage,
    title: &str,
    form: &mut Form<'_>,
    content: impl FnOnce(&mut Ui<'_>, &mut Filler, &mut Form<'_>),
) {
    let mut open = filler.open[which as usize];
    let title = form.t(title);
    ui.key(which as usize, |ui| {
        ui.collapsible(title).open(&mut open).children(|ui| {
            let area = ui.column().w_fill().pt(4).gap(10);
            area.children(|ui| content(ui, filler, form));
        });
    });
    filler.open[which as usize] = open;
}

fn stages(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    stage(ui, filler, Stage::Sources, "sources", form, sources);
    stage(ui, filler, Stage::Unit, "unit", form, |ui, filler, form| {
        let units = UNITS.map(|unit| (unit.to_owned(), form.t(&format!("unit_{unit}"))));
        let select = ui.select(&mut filler.draft.unit, &units).w_fill();
        let changed = select.aria_label(form.t("unit")).changed();
        form.changed(changed);
    });
    stage(ui, filler, Stage::Promotion, "promotion", form, promotion);
    stage(ui, filler, Stage::Ordering, "ordering", form, ordering);
    stage(ui, filler, Stage::Memory, "memory", form, memory);
    let quality_title = "quality_version";
    stage(ui, filler, Stage::Quality, quality_title, form, quality);
    stage(ui, filler, Stage::Rarity, "rarity", form, rarity);
    stage(ui, filler, Stage::Pity, "pity", form, pity);
    stage(ui, filler, Stage::Context, "context", form, context);
}

fn sources(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let playlists = filler.offers.playlists.as_deref();
    let draft = &mut filler.draft;
    entries(ui, &mut draft.sources, List::Sources, playlists, form);
    sublabel(ui, &form.t("fallback"));
    entries(ui, &mut draft.fallback, List::Fallback, playlists, form);
    if playlists.is_some() {
        hint(ui, &form.t("acclaimed_classics_hint"));
    }
}

/// A list of sources, with a button that adds one.
fn entries(
    ui: &mut Ui<'_>,
    entries: &mut Vec<Source>,
    list: List,
    playlists: Option<&[(String, String)]>,
    form: &mut Form<'_>,
) {
    let (title, add) = match list {
        List::Tiers => ("tiers", "tiers_add"),
        List::Fallback => ("fallback", "add_source"),
        _ => ("sources", "add_source"),
    };
    let title = form.t(title);
    if entries.is_empty() && list != List::Tiers {
        hint(ui, &form.t("no_sources"));
    }
    let count = entries.len();
    let mut removed = None;
    for (index, entry) in entries.iter_mut().enumerate() {
        ui.key(entry.key, |ui| {
            if source(ui, entry, list, (index, count), &title, playlists, form) {
                removed = Some(index);
            }
        });
    }
    if let Some(index) = removed {
        entries.remove(index);
    }
    if adder(ui, list, add, &title, form) {
        let playlist = list == List::Tiers && playlists.is_some();
        entries.push(Source::new(if playlist { "playlist" } else { KINDS[0] }));
    }
}

/// Returns true when it is to be removed.
fn source(
    ui: &mut Ui<'_>,
    entry: &mut Source,
    list: List,
    (index, count): (usize, usize),
    title: &str,
    playlists: Option<&[(String, String)]>,
    form: &mut Form<'_>,
) -> bool {
    let place = format!("{title} {}", index + 1);
    let offered = |kind: &&str| match *kind {
        // One that is set stays readable where it is not offered.
        "playlist" => playlists.is_some() || entry.is_playlist(),
        "favorites" | "history" => list != List::Tiers,
        _ => true,
    };
    let kinds = KINDS.into_iter().filter(offered);
    let kinds: Vec<_> = kinds
        .map(|kind| (kind.to_owned(), form.t(&format!("source_{kind}"))))
        .collect();
    let mut removed = false;
    ui.column().w_fill().gap(4).children(|ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let select = ui.select(&mut entry.kind, &kinds).w_fill();
            let changed = select.aria_label(&place).changed();
            form.changed(changed);
            let kind = form.t(&format!("source_{}", entry.kind));
            let name = format!("{place}: {kind}");
            removed = remover(ui, list, (index, count), &name, form);
        });
        if entry.is_playlist() {
            let pick = form.t("pick_playlist");
            let mut options = vec![(String::new(), pick.clone())];
            options.extend(playlists.unwrap_or_default().iter().cloned());
            let known = |id: &String| options.iter().any(|(option, _)| option == id);
            if !known(&entry.playlist) {
                options.push((entry.playlist.clone(), entry.playlist.clone()));
            }
            let select = ui.select(&mut entry.playlist, &options).w_fill();
            let changed = select.aria_label(format!("{place}: {pick}")).changed();
            form.changed(changed);
        }
        if count > 1 && list != List::Tiers {
            let set = entry.share.is_some();
            let mut share = entry.share.unwrap_or(0.0);
            let mut percent = (share * 100.0).round() as u32;
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                let slider = ui.slider(&mut percent, 0..=100).step(5).w_fill();
                if form.changed(slider.aria_label(&place).changed()) {
                    share = f64::from(percent) / 100.0;
                    entry.share = Some(share);
                }
                let shown = format!("{percent}%");
                value(ui, if set { &shown } else { "—" });
            });
        }
    });
    removed
}

fn promotion(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    hint(ui, &form.t("promotion_hint"));
    let mut on = draft.spotlight;
    let help = Some("spotlight_hint");
    if toggle(ui, &mut on, "spotlight_enable", help, form) {
        draft.set_spotlight(on);
    }
    if draft.spotlight {
        let reserved = &mut draft.spotlight_share;
        share(ui, reserved, 1, "spotlight_share", None, form);
    }
    let help = Some("album_track_ratio_hint");
    let ratio = &mut draft.album_ratio;
    share(ui, ratio, 5, "album_track_ratio", help, form);
    let help = Some("promote_min_favorites_hint");
    let favorites = &mut draft.min_favorites;
    number(ui, favorites, "promote_min_favorites", help, form);
    let help = Some("coherence_hint");
    toggle(ui, &mut draft.coherence, "coherence_enable", help, form);
}

/// An entry of a list that has an order: its name, and what can be done with it.
fn ordered(
    ui: &mut Ui<'_>,
    list: List,
    (index, count): (usize, usize),
    name: &str,
    form: &mut Form<'_>,
) -> (Option<bool>, bool) {
    ui.row().w_fill().gap(4).items_center().children(|ui| {
        ui.column().w_fill().min_w(0).children(|ui| {
            let words = ui.text(format!("{}. {name}", index + 1));
            words.text_size(13.6);
        });
        let moved = movers(ui, list, (index, count), name, form);
        (moved, remover(ui, list, (index, count), name, form))
    })
}

fn ordering(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    if draft.ordering.is_empty() {
        hint(ui, &form.t("no_ordering"));
    }
    let name = |key: &str, form: &Form<'_>| form.t(&format!("ordering_{key}"));
    let count = draft.ordering.len();
    for (index, key) in draft.ordering.clone().iter().enumerate() {
        let shown = name(key, form);
        let at = (index, count);
        let row = |ui: &mut Ui<'_>| ordered(ui, List::Ordering, at, &shown, form);
        let (moved, removed) = ui.key(key, row);
        if let Some(up) = moved {
            draft.move_order(index, up);
        } else if removed {
            draft.ordering.remove(index);
        }
    }
    let names = form.text;
    let name = |key: &str| names.get(&format!("basket.autofill.ordering_{key}"));
    let left = draft.orders_left();
    draft.ordering.extend(picker(
        ui,
        List::Ordering,
        "add_ordering",
        &left,
        name,
        form,
    ));
}

fn memory(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let playlists = filler.offers.playlists.as_deref();
    let draft = &mut filler.draft;
    number(ui, &mut draft.cooldown, "cooldown_weeks", None, form);
    let played = &mut draft.played_exclusion;
    toggle(ui, played, "played_exclusion", None, form);
    let help = Some("stable_core_pct_hint");
    share(ui, &mut draft.stable_core, 5, "stable_core_pct", help, form);
    let help = Some("repeat_tolerance_hint");
    let tolerance = &mut draft.repeat_tolerance;
    share(ui, tolerance, 5, "repeat_tolerance", help, form);
    sublabel(ui, &form.t("tiers"));
    hint(ui, &form.t("tiers_hint"));
    entries(ui, &mut draft.tiers, List::Tiers, playlists, form);
}

fn quality(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    let help = Some("best_version_hint");
    toggle(ui, &mut draft.best_version, "best_version", help, form);
    sublabel(ui, &form.t("version_preference"));
    if draft.versions.is_empty() {
        hint(ui, &form.t("no_version_preference"));
    }
    let count = draft.versions.len();
    for (index, key) in draft.versions.clone().iter().enumerate() {
        let name = form.t(&format!("version_trait_{key}"));
        let at = (index, count);
        let row = |ui: &mut Ui<'_>| ordered(ui, List::Versions, at, &name, form);
        let (moved, removed) = ui.key(key, row);
        if let Some(up) = moved {
            draft.move_version(index, up);
        } else if removed {
            draft.versions.remove(index);
        }
    }
    let names = form.text;
    let name = |key: &str| names.get(&format!("basket.autofill.version_trait_{key}"));
    let (left, add) = (draft.versions_left(), "version_preference_add");
    let picked = picker(ui, List::Versions, add, &left, name, form);
    draft.versions.extend(picked);
    hint(ui, &form.t("version_preference_hint"));
}

fn rarity(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    let (mut on, help) = (draft.rarity, Some("rarity_hint"));
    if toggle(ui, &mut on, "rarity_enable", help, form) {
        draft.set_rarity(on);
    }
    if draft.rarity {
        for (field, label) in [
            (&mut draft.legendary, "rarity_legendary_weight"),
            (&mut draft.rare, "rarity_rare_weight"),
            (&mut draft.common, "rarity_common_weight"),
            (&mut draft.rare_plays, "rarity_rare_max_plays"),
        ] {
            number(ui, field, label, None, form);
        }
    }
}

fn pity(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    let (mut on, help) = (draft.pity, Some("pity_hint"));
    if toggle(ui, &mut on, "pity_enable", help, form) {
        draft.set_pity(on);
    }
    if draft.pity {
        number(ui, &mut draft.threshold, "pity_threshold", None, form);
        share(ui, &mut draft.pity_ratio, 5, "pity_ratio", None, form);
        let discovery = &mut draft.discovery;
        number(ui, discovery, "pity_discovery_max_plays", None, form);
    }
}

fn context(ui: &mut Ui<'_>, filler: &mut Filler, form: &mut Form<'_>) {
    let draft = &mut filler.draft;
    let (mut on, help) = (draft.context, Some("context_hint"));
    if toggle(ui, &mut on, "context_enable", help, form) {
        draft.set_context(on);
    }
    if !draft.context {
        return;
    }
    if draft.rules.is_empty() {
        hint(ui, &form.t("context_no_rules"));
    }
    let count = draft.rules.len();
    let mut removed = None;
    for (index, rule) in draft.rules.iter_mut().enumerate() {
        ui.key(rule.key, |ui| {
            if context_rule(ui, rule, (index, count), form) {
                removed = Some(index);
            }
        });
    }
    if let Some(index) = removed {
        draft.rules.remove(index);
    }
    let title = form.t("context");
    if adder(ui, List::Rules, "context_add_rule", &title, form) {
        draft.rules.push(Rule::read(&serde_json::Value::Null));
    }
}

/// Returns true when it is to be removed.
fn context_rule(ui: &mut Ui<'_>, rule: &mut Rule, at: (usize, usize), form: &mut Form<'_>) -> bool {
    let area = ui.column().w_fill().p(10).gap(8).rounded(8);
    let area = area.bg(theme::FILL).border(1, theme::BORDER_SOFT);
    area.children(|ui| {
        let windows = WINDOWS.map(|(window, name)| {
            let name = form.t(&format!("context_window_{name}"));
            (window.to_owned(), name)
        });
        let place = format!("{} {}", form.t("context"), at.0 + 1);
        let removed = ui.row().w_fill().gap(8).items_center().children(|ui| {
            let select = ui.select(&mut rule.window, &windows).w_fill();
            let changed = select.aria_label(&place).changed();
            form.changed(changed);
            remover(ui, List::Rules, at, &place, form)
        });
        let pair = |ui: &mut Ui<'_>, fields: [(&mut Field, &str); 2], form: &mut Form<'_>| {
            ui.row().w_fill().gap(8).children(|ui| {
                for (field, label) in fields {
                    ui.column().w_fill().min_w(0).children(|ui| {
                        number(ui, field, label, None, form);
                    });
                }
            });
        };
        match &*rule.window {
            "months" => number(ui, &mut rule.months, "context_months", None, form),
            "dateRange" => {
                let month = (&mut rule.start_month, "context_start_month");
                pair(
                    ui,
                    [month, (&mut rule.start_day, "context_start_day")],
                    form,
                );
                let month = (&mut rule.end_month, "context_end_month");
                pair(ui, [month, (&mut rule.end_day, "context_end_day")], form);
            }
            _ => {
                let start = (&mut rule.start_hour, "context_start_hour");
                pair(ui, [start, (&mut rule.end_hour, "context_end_hour")], form);
            }
        }
        words(ui, &mut rule.sources, "context_source_refs", None, form);
        number(ui, &mut rule.weight, "context_weight", None, form);
        for (typed, label) in [
            (&mut rule.include_genres, "context_include_genres"),
            (&mut rule.exclude_genres, "context_exclude_genres"),
            (&mut rule.include_tags, "context_include_tags"),
            (&mut rule.exclude_tags, "context_exclude_tags"),
        ] {
            words(ui, typed, label, None, form);
        }
        removed
    })
}
