//! The library panel: browse tabs, search, path, A–Z bar, and the grid or list of items.

use std::ops::Range;

use cpui::{IconName, Response, Theme, Ui};

use super::player::Do;
use super::{Action, Cx, empty, notice, rule, waiting};
use crate::app::player::QUEUE_AT_ONCE;
use crate::state::library::{Content, Item, Library, Mode, Target, View};
use crate::state::player::Press;
use crate::state::selection::Selection;
use crate::text::Strings;
use crate::theme;
use crate::widgets::fold::fold;
use crate::widgets::item_row::{DISC, Marks, check, item_row, words};
use crate::widgets::media_card::{
    artwork, basket_button, curate_button, media_card, playlist_button, playlist_menu,
};
use crate::widgets::play_buttons::play_buttons;

const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ#";
/// How tall a row of the list is.
pub const ROW: f32 = 56.0;
/// A list asks for its next page when this many rows are left.
const AHEAD: usize = 12;

/// One line of the grid or list.
enum Line {
    Truncated,
    Chapters,
    Heading(Mode),
    Cards(Range<usize>),
    Row(usize),
    More,
}

/// The grid for a panel `width` wide: how many columns, and how wide each is.
pub fn columns(width: f32, min: f32, gap: f32) -> (usize, f32) {
    let count = ((width + gap) / (min + gap)).floor().max(1.0);
    (count as usize, (width - gap * (count - 1.0)) / count)
}

/// How a panel is laid out: 2rem at its sides, less in a compact window or beside a wide basket.
#[derive(Clone, Copy)]
pub struct Sizes {
    pub width: f32,
    pub side: f32,
    pub card_min: f32,
    pub gap: f32,
}

impl Sizes {
    pub fn of(ui: &mut Ui<'_>) -> Sizes {
        let window = ui.window_size().0;
        let width = ui.available_width();
        let compact = window <= 1120.0;
        Sizes {
            width,
            side: match width {
                w if w <= 600.0 => 16.0,
                _ if compact => 24.0,
                _ => 32.0,
            },
            card_min: if compact { 170.0 } else { 190.0 },
            gap: if width <= 600.0 { 16.0 } else { 20.0 },
        }
    }

    pub fn columns(&self) -> (usize, f32) {
        columns(self.width - 2.0 * self.side, self.card_min, self.gap)
    }
}

/// Shows the lists of a server. Returns the grid or list itself, if there is one.
pub fn library(
    ui: &mut Ui<'_>,
    library: &mut Library,
    sizes: Sizes,
    cx: &mut Cx<'_>,
) -> Option<Response> {
    let books = library.content == Content::Books && library.mode == Some(Mode::Albums);
    if library.path.is_empty() && (books || library.mode == Some(Mode::Search)) {
        search_form(ui, library, sizes.side, books, cx);
    }
    if !library.path.is_empty() {
        path(ui, library, sizes.side, cx);
    }
    if library.shows_quick_nav() {
        quick_nav(ui, library, sizes.side, cx);
    }
    bulk_bar(ui, &library.selection, &library.shown.items, sizes.side, cx);
    if library.shown.items.is_empty() {
        placeholder(ui, library, cx);
        return None;
    }
    let (count, card) = sizes.columns();
    let lines = lines(library, count);
    let place = library.place();
    let key = (place, library.view as u8);
    let grid = ui.key(key, |ui| {
        let list = ui.list(lines.len()).fill();
        let list = list.estimated_row_height(match library.view {
            View::Grid => card + 140.0 + sizes.gap,
            View::List => ROW,
        });
        let mut near_end = false;
        let grid = list.show(|ui, line| {
            near_end |= line + AHEAD >= lines.len();
            match &lines[line] {
                Line::Truncated => {
                    let key = if books {
                        "library.books.search_truncated"
                    } else {
                        "library.search.truncated"
                    };
                    let row = ui.row().w_fill().px(sizes.side).pt(16);
                    row.children(|ui| {
                        ui.text(cx.t(key)).text_color(theme::INK_DIM);
                    });
                }
                Line::Chapters => chapters(ui, &library.shown.chapters, sizes.side, cx.text),
                Line::Heading(mode) => {
                    let row = ui.row().w_fill().px(sizes.side).pt(20).pb(8);
                    row.children(|ui| {
                        ui.heading(mode_label(*mode, library.content, cx.text));
                    });
                }
                Line::Cards(range) => {
                    let row = ui
                        .row()
                        .w_fill()
                        .px(sizes.side)
                        .items_stretch()
                        .gap(sizes.gap);
                    let row = row.pt(if line == 0 { 17.6 } else { 0.0 }).pb(sizes.gap);
                    row.children(|ui| {
                        for item in &library.shown.items[range.clone()] {
                            ui.key(&item.id, |ui| media_card(ui, item, card, cx));
                        }
                    });
                }
                Line::Row(index) => {
                    let item = &library.shown.items[*index];
                    ui.key(&item.id, |ui| {
                        let checked = library.selection.has(item.basket_id());
                        list_row(
                            ui,
                            item,
                            *index,
                            checked,
                            !library.selection.is_empty(),
                            sizes.side,
                            cx,
                        );
                    });
                }
                Line::More => load_more(ui, library, cx),
            }
        });
        if near_end
            && library.view == View::List
            && library.remaining() > 0
            && library.error.is_none()
        {
            cx.act(Action::LoadMore);
        }
        grid
    });
    match library.take_scroll() {
        Some((row, offset)) => ui.set_top_row(&grid, row, offset),
        None => library.keep_scroll(ui.top_row(&grid)),
    }
    Some(grid)
}

fn lines(library: &Library, columns: usize) -> Vec<Line> {
    let shown = &library.shown;
    let mut lines = Vec::new();
    if shown.truncated {
        lines.push(Line::Truncated);
    }
    if !shown.chapters.is_empty() {
        lines.push(Line::Chapters);
    }
    let whole = [(None, shown.items.len())];
    let sections = shown
        .sections
        .iter()
        .map(|(mode, count)| (Some(*mode), *count));
    let sections: Vec<_> = if shown.sections.is_empty() {
        whole.into()
    } else {
        sections.collect()
    };
    let mut from = 0;
    for (heading, count) in sections {
        lines.extend(heading.map(Line::Heading));
        let to = from + count;
        if library.view == View::List && library.mode != Some(Mode::Search) {
            lines.extend((from..to).map(Line::Row));
        } else {
            let rows = (from..to).step_by(columns);
            lines.extend(rows.map(|start| Line::Cards(start..to.min(start + columns))));
        }
        from = to;
    }
    if library.remaining() > 0 || library.error.is_some() {
        lines.push(Line::More);
    }
    lines
}

/// Up to this width of the library, its header is one column.
const NARROW: f32 = 760.0;
/// Up to this height of the window, there is less space above and below.
pub const LOW: f32 = 720.0;

/// The servers have no place beside what plays.
pub fn header(
    ui: &mut Ui<'_>,
    side: f32,
    text: &Strings,
    playing: bool,
    servers: impl FnOnce(&mut Ui<'_>, bool),
) {
    let (window, height) = ui.window_size();
    let narrow = ui.available_width() <= NARROW;
    let (above, below) = match (height <= LOW, window <= 1120.0) {
        (true, _) => (16.0, 16.0),
        (_, true) => (28.0, 19.2),
        _ => (32.0, 22.4),
    };
    let header = if narrow {
        ui.column().gap(8)
    } else {
        ui.row().gap(16)
    };
    let header = header.w_fill().px(side).pt(above).pb(below);
    header.bg(theme::HEADER_BG).children(|ui| {
        ui.column().w_fill().gap(4).children(|ui| {
            if playing {
                ui.title(text.get("playback.playing_title"));
                return;
            }
            ui.title(text.get("ui.library.title"));
            ui.text(text.get("ui.library.subtitle"))
                .font_semibold()
                .text_color(theme::INK.alpha(0.88));
        });
        if !playing {
            servers(ui, narrow);
        }
    });
    rule(ui, theme::BORDER_FAINT);
}

fn mode_icon(mode: Mode) -> IconName {
    match mode {
        Mode::Artists => IconName::Mic,
        Mode::Authors => IconName::Edit,
        Mode::Podcasts => IconName::Rss,
        Mode::Playlists | Mode::Series | Mode::Collections => IconName::Layers,
        Mode::Tracks => IconName::MusicNote,
        Mode::Genres => IconName::Tag,
        Mode::RecentlyAdded | Mode::RecentEpisodes => IconName::PlusCircle,
        Mode::FrequentlyPlayed => IconName::Repeat,
        Mode::RecentlyPlayed => IconName::History,
        Mode::Favorites => IconName::Heart,
        Mode::Search => IconName::Search,
        Mode::Albums => IconName::Music,
    }
}

fn mode_label(mode: Mode, content: Content, text: &Strings) -> String {
    if (mode, content) == (Mode::Albums, Content::Books) {
        return text.get("library.books.mode");
    }
    text.get(&format!("library.mode.{}", mode.wire()))
}

pub fn tabs(ui: &mut Ui<'_>, library: &Library, cx: &mut Cx<'_>) {
    let bar = ui.row().w_fill().px(16).py(4).gap(8).items_center();
    bar.bg(theme::BROWSE_BAR_BG).children(|ui| {
        ui.flow().w_fill().gap(4).children(|ui| {
            for &mode in &library.modes {
                tab(ui, mode, library, cx);
            }
        });
        let own = matches!(library.mode, Some(Mode::Tracks | Mode::Search) | None);
        if !library.loading && !own {
            for (view, icon, name) in [
                (View::Grid, IconName::Table, "library.viewToggle.grid"),
                (View::List, IconName::List, "library.viewToggle.list"),
            ] {
                let mut on = library.view == view;
                let lit = Theme {
                    secondary: theme::PRIMARY,
                    muted: theme::HOVER,
                    foreground: if on { theme::APP_BG } else { theme::INK },
                    ..ui.theme()
                };
                ui.with_theme(lit, |ui| {
                    let toggle = ui.toggle(&mut on, cx.t(name)).tooltip(cx.t(name)).small();
                    let toggle = toggle.outline().icon(icon).icon_only();
                    if toggle.clicked() && library.view != view {
                        cx.act(Action::View(view));
                    }
                });
            }
        }
    });
    rule(ui, theme::BORDER_SOFT);
}

fn tab(ui: &mut Ui<'_>, mode: Mode, library: &Library, cx: &mut Cx<'_>) {
    let current = library.mode == Some(mode);
    let ink = if current { theme::ACCENT } else { theme::INK };
    let small = Theme {
        font_size: 11.0,
        font_size_sm: 11.0,
        foreground: ink,
        muted_foreground: ink,
        secondary_foreground: ink,
        secondary: theme::ACCENT.alpha(0.09),
        muted: theme::HOVER,
        ..ui.theme()
    };
    ui.with_theme(small, |ui| {
        ui.column().children(|ui| {
            let mut pressed = current;
            let tab = ui.toggle(&mut pressed, mode_label(mode, library.content, cx.text));
            if tab.small().icon(mode_icon(mode)).clicked() && !library.loading {
                cx.act(Action::Open(mode));
            }
            let line = theme::PRIMARY.alpha(if current { 1.0 } else { 0.0 });
            ui.row().w_fill().h(2).bg(line).children(|_| {});
        });
    });
}

/// The path to what is shown: the mode, then each item opened.
fn path(ui: &mut Ui<'_>, library: &Library, side: f32, cx: &mut Cx<'_>) {
    let Some(mode) = library.mode else { return };
    ui.row().w_fill().px(side).py(16).children(|ui| {
        ui.breadcrumb().children(|ui| {
            let home = ui
                .item(mode_label(mode, library.content, cx.text))
                .icon(IconName::Home);
            if home.clicked() {
                cx.act(Action::Home);
            }
            let last = library.path.len() - 1;
            for (index, crumb) in library.path.iter().enumerate() {
                if index == last {
                    ui.current(&crumb.name);
                } else if ui.item(&crumb.name).clicked() {
                    cx.act(Action::Crumb(index));
                }
            }
        });
    });
    rule(ui, theme::BORDER_SOFT);
}

fn search_form(ui: &mut Ui<'_>, library: &mut Library, side: f32, books: bool, cx: &mut Cx<'_>) {
    let (hint, button) = if books {
        ("library.books.search", "library.books.search_button")
    } else {
        ("library.search.placeholder", "library.search.button")
    };
    let searched = library.target() != Target::Root;
    if search_bar(
        ui,
        &mut library.query,
        (&cx.t(hint), &cx.t(button)),
        side,
        library.loading,
    ) {
        cx.act(Action::Search);
    }
    if books && searched {
        ui.row().w_fill().px(side).pt(8).children(|ui| {
            let clear = ui.button(cx.t("library.books.clear_search"));
            if clear.small().ghost().clicked() {
                cx.act(Action::ClearSearch);
            }
        });
    }
}

/// A search field and its button; true when a search is asked for.
pub fn search_bar(
    ui: &mut Ui<'_>,
    query: &mut String,
    (hint, button): (&str, &str),
    side: f32,
    loading: bool,
) -> bool {
    let row = ui.row().w_fill().px(side).pt(16).gap(12).items_center();
    row.children(|ui| {
        let input = ui.text_input(query).placeholder(hint).aria_label(hint);
        let input = input.max_length(256).w_fill();
        let entered = input.submitted();
        let pressed = ui.button(button).outline().loading(loading).clicked();
        (entered || pressed) && !loading
    })
}

pub fn letter_button(ui: &mut Ui<'_>, letter: char, current: bool, width: f32) -> bool {
    let button = ui.button(letter).small().w(width);
    let button = if current {
        button.primary()
    } else {
        button.ghost()
    };
    button.clicked()
}

pub fn letters() -> impl Iterator<Item = char> {
    LETTERS.chars()
}

fn quick_nav(ui: &mut Ui<'_>, library: &Library, side: f32, cx: &mut Cx<'_>) {
    let bar = ui.flow().w_fill().px(side).py(8).gap(2.4);
    bar.bg(theme::QUICK_NAV_BG).font_semibold().children(|ui| {
        let count = letters().count() as f32;
        let fit = (ui.available_width() - 2.4 * (count - 1.0)) / count;
        let quiet = Theme {
            foreground: theme::INK_DIM,
            secondary_foreground: theme::INK_DIM,
            control_height_sm: 36.0,
            font_size_sm: 13.0,
            font_size: 13.0,
            ..ui.theme()
        };
        ui.with_theme(quiet, |ui| {
            for letter in letters() {
                let current = library.letter == Some(letter);
                let pressed = letter_button(ui, letter, current, fit.floor().max(24.0));
                if pressed && !library.loading {
                    cx.act(Action::Filter(letter));
                }
            }
        });
    });
    rule(ui, theme::BORDER_SOFT);
}

/// What can be done with the rows checked.
pub fn bulk_bar(
    ui: &mut Ui<'_>,
    selection: &Selection,
    items: &[Item],
    side: f32,
    cx: &mut Cx<'_>,
) {
    if selection.is_empty() {
        return;
    }
    ui.row().w_fill().px(side).pt(12).pb(8).children(|ui| {
        let bar = ui.row().w_fill().px(12).py(8).gap(12).items_center();
        let bar = bar.bg(theme::SURFACE).rounded(8).border(1, theme::BORDER);
        bar.children(|ui| {
            let count = selection.len().to_string();
            let count = cx
                .text
                .with("library.selection.count", &[("count", &count)]);
            // They go to the next line where they do not fit beside each other.
            let first = ui.flow().w_fill().gap_x(12).gap_y(6).items_center();
            first.children(|ui| {
                ui.text(count).font_semibold().text_color(theme::PRIMARY);
                let add = ui.button(cx.t("library.selection.add_to_basket")).small();
                if add.primary().clicked() {
                    cx.act(Action::AddSelection);
                }
                if cx.writes_playlists {
                    let add = ui.button(cx.t("library.selection.add_to_playlist")).small();
                    if add.outline().clicked() {
                        cx.act(Action::SelectionToPlaylist);
                    }
                }
                queue_button(ui, selection, items, cx);
            });
            let clear = ui.button(cx.t("library.selection.clear")).small().link();
            if clear.clicked() {
                cx.act(Action::ClearSelection);
            }
        });
    });
}

/// Adds what is checked to what plays next, if it is all tracks and not too many.
fn queue_button(ui: &mut Ui<'_>, selection: &Selection, items: &[Item], cx: &mut Cx<'_>) {
    let count = selection.len();
    let label = if count > QUEUE_AT_ONCE {
        let count = count.to_string();
        let key = "playback.queue_limit_selection";
        cx.text.with(key, &[("count", &count)])
    } else {
        cx.t("playback.add_selection_to_queue")
    };
    let tracks = selection
        .of(items)
        .all(|item| item.kind == "Audio" && (item.server_id.is_some() || cx.playing.server));
    let waits = cx.playing.pressed.contains(&(Press::Queue, String::new()));
    let add = ui.button(label).small().outline().loading(waits);
    if add.disabled(count > QUEUE_AT_ONCE || !tracks).clicked() {
        cx.act(Action::Player(Do::QueueSelection));
    }
}

/// How a click on a row that can be checked is meant.
pub enum Click {
    Open,
    Check,
    CheckTo,
}

pub fn click_of(ui: &Ui<'_>, selectable: bool) -> Click {
    let input = ui.input();
    match selectable {
        true if input.command => Click::Check,
        true if input.shift => Click::CheckTo,
        _ => Click::Open,
    }
}

fn list_row(
    ui: &mut Ui<'_>,
    item: &Item,
    index: usize,
    checked: bool,
    choosing: bool,
    side: f32,
    cx: &mut Cx<'_>,
) {
    let marks = Marks {
        kept: cx.basket.has(item.basket_id()),
        checked,
        line: true,
    };
    let outer = ui.row().w_fill().px(side);
    let opens = item.target().is_some().then_some(&*item.name);
    let (pressed, row) = outer.children(|ui| {
        item_row(ui, ROW, marks, opens, |ui, hovered| {
            if item.selectable() && check(ui, &item.name, checked, hovered || choosing) {
                cx.act(Action::Check(index));
            }
            let thumb = ui.stack().size(36, 36).rounded(3).overflow_hidden();
            thumb.children(|ui| artwork(ui, item.cover.as_deref(), 36.0, item.kind, cx.images));
            words(ui, &item.name, item.subtitle.as_deref());
            play_buttons(ui, item, cx);
            curate_button(ui, item, cx);
            playlist_button(ui, item, cx);
            basket_button(ui, item, DISC, cx);
        })
    });
    playlist_menu(ui, &row, item, cx);
    if pressed {
        cx.act(Action::Enter(item.clone()));
    }
    if row.clicked() {
        match click_of(ui, item.selectable()) {
            Click::Check => cx.act(Action::Check(index)),
            Click::CheckTo if choosing => cx.act(Action::CheckTo(index)),
            _ if item.target().is_some() => cx.act(Action::Enter(item.clone())),
            _ => {}
        }
    }
}

/// `m:ss`, or `h:mm:ss` from an hour.
fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn chapters(ui: &mut Ui<'_>, chapters: &[(f64, f64)], side: f32, text: &Strings) {
    ui.column().w_fill().px(side).pt(16).children(|ui| {
        let title = format!(
            "{} ({})",
            text.get("library.books.chapters"),
            chapters.len()
        );
        fold(ui, title, None, |ui| {
            for (index, (start, end)) in chapters.iter().enumerate() {
                let (number, start, end) = ((index + 1).to_string(), clock(*start), clock(*end));
                let values = [("number", &*number), ("start", &start), ("end", &end)];
                ui.text(text.with("library.books.chapter_interval", &values))
                    .text_sm();
            }
        });
    });
}

/// What takes the grid's place while there is nothing to show in it.
fn placeholder(ui: &mut Ui<'_>, library: &Library, cx: &mut Cx<'_>) {
    let searching = matches!(library.target(), Target::Search(_));
    let books = library.content == Content::Books;
    if library.loading {
        return waiting(ui, &cx.t("library.loading.pending"));
    }
    if let Some(error) = &library.error {
        let title = if searching && !books {
            "library.search.error"
        } else {
            "library.error.title"
        };
        let message = format!("{}\n{error}", cx.t(title));
        let retry = cx.t("library.error.retry");
        if notice(ui, IconName::Warning, &message, Some(&retry)) {
            cx.act(Action::Retry);
        }
        return;
    }
    let message = if let Some(letter) = library.letter {
        let letter = letter.to_string();
        cx.text.with("library.empty.letter", &[("letter", &letter)])
    } else if searching {
        cx.t(if books {
            "library.books.no_matches"
        } else {
            "library.search.no_matches"
        })
    } else if !library.path.is_empty() {
        cx.t("library.empty.nested")
    } else {
        match library.mode {
            Some(Mode::Search) => cx.t("library.search.prompt"),
            Some(Mode::Albums) if books => cx.t("library.books.empty"),
            Some(mode) => cx.t(&format!("library.empty.{}", mode.wire())),
            None => return,
        }
    };
    empty(ui, &message);
}

fn load_more(ui: &mut Ui<'_>, library: &Library, cx: &mut Cx<'_>) {
    let row = ui.column().w_fill().py(32).gap(12).items_center();
    row.children(|ui| {
        let failed = library.error.is_some();
        if failed {
            ui.text(cx.t("library.loading.failed"))
                .text_color(theme::INK_DIM);
        }
        let label = if failed {
            cx.t("library.error.retry")
        } else {
            let count = library.remaining().to_string();
            cx.text.with("library.load_more", &[("count", &count)])
        };
        let button = ui.button(label).outline().loading(library.loading);
        if button.clicked() {
            cx.act(if failed {
                Action::Retry
            } else {
                Action::LoadMore
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_fills_the_width_like_auto_fill() {
        assert_eq!(columns(820.0, 190.0, 20.0), (4, 190.0));
        assert_eq!(columns(819.0, 190.0, 20.0).0, 3);
        assert_eq!(columns(100.0, 190.0, 20.0), (1, 100.0));
        let (count, width) = columns(819.0, 190.0, 20.0);
        assert!((width * count as f32 + 40.0 - 819.0).abs() < 0.01);
    }

    #[test]
    fn every_mode_has_a_label_in_every_language() {
        for language in ["en", "fr", "es", "de"] {
            for (mode, _) in Mode::ALL {
                let label = mode_label(mode, Content::Music, &Strings::new(language));
                assert!(!label.starts_with("library.mode."), "{label}");
            }
        }
    }

    #[test]
    fn chapters_are_timed_like_a_clock() {
        assert_eq!(clock(61.9), "1:01");
        assert_eq!(clock(3700.0), "1:01:40");
    }
}
