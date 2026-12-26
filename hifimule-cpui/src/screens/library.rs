//! The library panel: header, browse tabs, A–Z bar and the grid.

use cpui::{IconName, Response, Theme, Ui};

use crate::images::Images;
use crate::state::basket::Basket;
use crate::state::library::{Item, Library, Mode};
use crate::text::Strings;
use crate::theme;
use crate::widgets::media_card::media_card;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Open(Mode, Option<char>),
    LoadMore,
    Retry,
    Toggle(Item),
}

const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ#";

/// The grid for a panel `width` wide: how many columns, and how wide each is.
fn columns(width: f32, min: f32, gap: f32) -> (usize, f32) {
    let count = ((width + gap) / (min + gap)).floor().max(1.0);
    (count as usize, (width - gap * (count - 1.0)) / count)
}

/// Shows the panel. Returns what was asked for, and the grid if there is one.
pub fn library(
    ui: &mut Ui<'_>,
    library: &Library,
    server_selected: bool,
    basket: &Basket,
    images: &mut Images,
    text: &Strings,
) -> (Option<Action>, Option<Response>) {
    let mut action = None;
    let mut grid = None;
    // Sideways padding: 2rem, less in a compact window or beside a wide basket.
    let window = ui.window_size().0;
    let panel = ui.column().fill().bg(theme::LIBRARY_BG);
    panel.children(|ui| {
        let width = ui.available_width();
        let side = match width {
            w if w <= 600.0 => 16.0,
            _ if window <= 1120.0 => 24.0,
            _ => 32.0,
        };
        header(ui, side, text);
        if !server_selected {
            empty(ui, &text.get("library.selectServerEmpty"));
            return;
        }
        if !library.modes.is_empty() {
            tabs(ui, library, text, &mut action);
        }
        if library.shows_quick_nav() {
            quick_nav(ui, library, side, &mut action);
        }
        if library.items.is_empty() {
            placeholder(ui, library, text, &mut action);
        } else {
            let min = if window <= 1120.0 { 170.0 } else { 190.0 };
            let gap = if width <= 600.0 { 16.0 } else { 20.0 };
            let (count, card) = columns(width - 2.0 * side, min, gap);
            let rows = library.items.len().div_ceil(count);
            let more = library.remaining() > 0 || library.error.is_some();
            // Keyed by list: another mode or letter starts from its own top.
            ui.key((library.mode.map(Mode::wire), library.letter), |ui| {
                let list = ui.list(rows + usize::from(more)).fill();
                let list = list.estimated_row_height(card + 100.0 + gap);
                grid = Some(list.show(|ui, row| {
                    if row == rows {
                        load_more(ui, library, text, &mut action);
                        return;
                    }
                    let line = ui.row().w_fill().px(side).items_stretch().gap(gap);
                    let line = line.pt(if row == 0 { 17.6 } else { 0.0 }).pb(gap);
                    line.children(|ui| {
                        let from = row * count;
                        let to = (from + count).min(library.items.len());
                        for item in &library.items[from..to] {
                            ui.key(&item.id, |ui| {
                                let selected = basket.has(&item.id);
                                if media_card(ui, item, card, selected, images, text) {
                                    action = Some(Action::Toggle(item.clone()));
                                }
                            });
                        }
                    });
                }));
            });
        }
    });
    (action, grid)
}

fn header(ui: &mut Ui<'_>, side: f32, text: &Strings) {
    let header = ui.column().w_fill().px(side).pt(32).pb(22.4).gap(4);
    header.bg(theme::HEADER_BG).children(|ui| {
        ui.title(text.get("ui.library.title"));
        ui.text(text.get("ui.library.subtitle"))
            .font_semibold()
            .text_color(theme::INK.alpha(0.88));
    });
    rule(ui, theme::BORDER_FAINT);
}

fn rule(ui: &mut Ui<'_>, color: cpui::Color) {
    ui.row().w_fill().h(1).bg(color).children(|_| {});
}

fn mode_icon(mode: &str) -> IconName {
    match mode {
        "artists" => IconName::Mic,
        "authors" => IconName::Edit,
        "podcasts" => IconName::Rss,
        "playlists" | "collections" => IconName::Layers,
        "tracks" => IconName::MusicNote,
        "genres" => IconName::Tag,
        "recentlyAdded" | "recentEpisodes" => IconName::PlusCircle,
        "frequentlyPlayed" => IconName::Repeat,
        "recentlyPlayed" => IconName::History,
        "favorites" => IconName::Heart,
        "search" => IconName::Search,
        _ => IconName::Music,
    }
}

fn mode_label(mode: &str, text: &Strings) -> String {
    text.get(&format!("library.mode.{mode}"))
}

fn tabs(ui: &mut Ui<'_>, library: &Library, text: &Strings, action: &mut Option<Action>) {
    let bar = ui.flow().w_fill().px(16).py(4).gap(4);
    bar.bg(theme::BROWSE_BAR_BG).children(|ui| {
        for name in &library.modes {
            let mode = Mode::from_wire(name);
            let current = mode.is_some() && mode == library.mode;
            let ink = if current { theme::ACCENT } else { theme::INK };
            let small = Theme {
                font_size: 11.0,
                font_size_sm: 11.0,
                foreground: ink,
                secondary_foreground: ink,
                secondary: theme::ACCENT.alpha(0.09),
                ..ui.theme()
            };
            ui.with_theme(small, |ui| {
                ui.column().children(|ui| {
                    let mut pressed = current;
                    // Tabs of later phases are listed, but cannot be opened yet.
                    let tab = ui
                        .toggle(&mut pressed, mode_label(name, text))
                        .small()
                        .icon(mode_icon(name))
                        .disabled(mode.is_none());
                    if tab.clicked()
                        && !library.loading
                        && let Some(mode) = mode
                    {
                        *action = Some(Action::Open(mode, None));
                    }
                    let line = if current {
                        theme::PRIMARY
                    } else {
                        theme::PRIMARY.alpha(0.0)
                    };
                    ui.row().w_fill().h(2).bg(line).children(|_| {});
                });
            });
        }
    });
    rule(ui, theme::BORDER_SOFT);
}

fn quick_nav(ui: &mut Ui<'_>, library: &Library, side: f32, action: &mut Option<Action>) {
    let Some(mode) = library.mode else { return };
    let bar = ui.flow().w_fill().px(side).py(8).gap(2.4);
    bar.bg(theme::QUICK_NAV_BG).children(|ui| {
        let letters = LETTERS.chars().count() as f32;
        let fit = (ui.available_width() - 2.4 * (letters - 1.0)) / letters;
        let quiet = Theme {
            foreground: theme::INK_DIM,
            secondary_foreground: theme::INK_DIM,
            control_height_sm: 36.0,
            font_size_sm: 13.0,
            font_size: 13.0,
            ..ui.theme()
        };
        ui.with_theme(quiet, |ui| {
            for letter in LETTERS.chars() {
                let current = library.letter == Some(letter);
                let button = ui.button(letter).small().w(fit.floor().max(24.0));
                let button = if current {
                    button.primary()
                } else {
                    button.ghost()
                };
                if button.clicked() && !library.loading {
                    *action = Some(Action::Open(mode, Some(letter)));
                }
            }
        });
    });
    rule(ui, theme::BORDER_SOFT);
}

/// What takes the grid's place while there is nothing to show in it.
fn placeholder(ui: &mut Ui<'_>, library: &Library, text: &Strings, action: &mut Option<Action>) {
    if library.loading {
        ui.column().fill().center().children(|ui| {
            ui.spinner()
                .size(48)
                .aria_label(text.get("library.loading.pending"));
        });
    } else if library.error.is_some() {
        ui.column().fill().center().gap(16).children(|ui| {
            ui.icon(IconName::Warning)
                .size(40)
                .text_color(theme::INK_DIM);
            ui.text(text.get("library.error.title"));
            let retry = ui.button(text.get("library.error.retry")).outline();
            if retry.clicked() {
                *action = Some(Action::Retry);
            }
        });
    } else if let Some(letter) = library.letter {
        let letter = letter.to_string();
        empty(
            ui,
            &text.with("library.empty.letter", &[("letter", &letter)]),
        );
    } else if let Some(mode) = library.mode {
        empty(ui, &text.get(&format!("library.empty.{}", mode.wire())));
    }
}

fn empty(ui: &mut Ui<'_>, message: &str) {
    let area = ui.column().fill().center().p(32).gap(12);
    area.children(|ui| {
        ui.icon(IconName::Inbox)
            .size(40)
            .text_color(theme::INK_DIM.alpha(0.55));
        ui.text(message).text_color(theme::INK_DIM);
    });
}

fn load_more(ui: &mut Ui<'_>, library: &Library, text: &Strings, action: &mut Option<Action>) {
    let row = ui.column().w_fill().py(32).gap(12).items_center();
    row.children(|ui| {
        let failed = library.error.is_some();
        if failed {
            ui.text(text.get("library.loading.failed"))
                .text_color(theme::INK_DIM);
        }
        let label = if failed {
            text.get("library.error.retry")
        } else {
            let count = library.remaining().to_string();
            text.with("library.load_more", &[("count", &count)])
        };
        let button = ui.button(label).outline().loading(library.loading);
        if button.clicked() {
            *action = Some(if failed {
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
        let modes = [
            "artists",
            "authors",
            "albums",
            "podcasts",
            "recentEpisodes",
            "playlists",
            "series",
            "collections",
            "tracks",
            "genres",
            "recentlyAdded",
            "frequentlyPlayed",
            "recentlyPlayed",
            "favorites",
            "search",
        ];
        for language in ["en", "fr", "es", "de"] {
            for mode in modes {
                let label = mode_label(mode, &Strings::new(language));
                assert!(!label.starts_with("library.mode."), "{label}");
            }
        }
    }
}
