//! Podcast shows and episodes.

use cpui::{IconName, Ui};

use super::library::{ROW, Sizes, search_bar};
use super::{Action, Cx, notice, waiting};
use crate::state::description::{Block, describe};
use crate::state::library::{Item, Mode, View};
use crate::state::podcasts::{Episode, Podcasts};
use crate::theme;
use crate::widgets::item_row::{DISC, Marks, item_row, words};
use crate::widgets::media_card::{
    artwork, basket_button, media_card, media_card_with, quiet_button,
};
use crate::widgets::play_buttons::play_buttons;

/// One line of a page.
enum Line<'a> {
    About,
    Truncated,
    /// Shows, by where the line starts.
    Shows(usize),
    Show(usize),
    /// Episodes side by side, by where the line starts.
    Episodes(&'a [Episode]),
    Episode(&'a Episode),
    More(&'static str, fn() -> Action),
}

pub fn podcasts(
    ui: &mut Ui<'_>,
    podcasts: &mut Podcasts,
    mode: Mode,
    view: View,
    sizes: Sizes,
    cx: &mut Cx<'_>,
) {
    let recent = mode == Mode::RecentEpisodes;
    if podcasts.show.is_some() {
        ui.row().w_fill().px(sizes.side).pt(16).children(|ui| {
            if quiet_button(ui, &cx.t("library.podcast.back"), IconName::ArrowLeft) {
                cx.act(Action::CloseShow);
            }
        });
    } else if !recent {
        let (hint, button) = (
            cx.t("library.podcast.search"),
            cx.t("library.podcast.search_button"),
        );
        if search_bar(
            ui,
            &mut podcasts.draft,
            (&hint, &button),
            sizes.side,
            podcasts.loading,
        ) {
            cx.act(Action::SearchPodcasts);
        }
        if podcasts.query.is_some() {
            ui.row().w_fill().px(sizes.side).pt(8).children(|ui| {
                let clear = ui.button(cx.t("library.books.clear_search"));
                if clear.small().ghost().clicked() {
                    cx.act(Action::ClearPodcastSearch);
                }
            });
        }
    }

    let (columns, card) = sizes.columns();
    let mut lines = Vec::new();
    if let Some(open) = &podcasts.show {
        lines.push(Line::About);
        lines.extend(episode_lines(open.shown(), view, columns));
        if open.has_more() {
            lines.push(Line::More("library.podcast.load_more_episodes", || {
                Action::MoreEpisodes
            }));
        }
    } else if recent {
        lines.extend(episode_lines(&podcasts.recent.episodes, view, columns));
        if podcasts.has_more_recent() {
            lines.push(Line::More("library.podcast.load_more_episodes", || {
                Action::MoreRecent
            }));
        }
    } else {
        if podcasts.truncated {
            lines.push(Line::Truncated);
        }
        let shows = 0..podcasts.shows.len();
        match view {
            View::Grid => lines.extend(shows.step_by(columns).map(Line::Shows)),
            View::List => lines.extend(shows.map(Line::Show)),
        }
        lines.extend(episode_lines(&podcasts.episodes, view, columns));
        if podcasts.has_more_shows() {
            lines.push(Line::More("library.podcast.load_more", || {
                Action::MoreShows
            }));
        }
    }

    let retry = if recent {
        "library.podcast.retry"
    } else {
        "library.error.retry"
    };
    let nothing = !lines
        .iter()
        .any(|line| !matches!(line, Line::More(..) | Line::Truncated));
    if let (Some(error), true) = (podcasts.error, nothing) {
        if notice(ui, IconName::Warning, &cx.t(error), Some(&cx.t(retry))) {
            cx.act(Action::RetryPodcasts);
        }
        return;
    }
    if nothing {
        let (loading, empty) = if recent {
            (
                "library.podcast.loading_recent",
                "library.podcast.recent_empty",
            )
        } else {
            ("library.podcast.loading_shows", "library.podcast.empty")
        };
        return if podcasts.loading {
            waiting(ui, &cx.t(loading));
        } else {
            super::empty(ui, &cx.t(empty));
        };
    }
    if let Some(error) = podcasts.error {
        let row = ui
            .row()
            .w_fill()
            .px(sizes.side)
            .pt(12)
            .gap(12)
            .items_center();
        row.children(|ui| {
            ui.text(cx.t(error)).text_color(theme::DANGER).w_fill();
            if ui.button(cx.t(retry)).small().outline().clicked() {
                cx.act(Action::RetryPodcasts);
            }
        });
    }
    let page = podcasts.show.as_ref().map(|open| &open.show.id);
    ui.key((mode.wire(), page, &podcasts.query, view as u8), |ui| {
        let list = ui.list(lines.len()).fill();
        list.estimated_row_height(96.0).show(|ui, row| {
            let line = ui.row().w_fill().px(sizes.side).gap(sizes.gap);
            let line = line.items_stretch().pt(if row == 0 { 17.6 } else { 0.0 });
            let close = matches!(lines[row], Line::Show(_) | Line::Episode(_));
            let line = line.pb(if close { 0.0 } else { sizes.gap });
            line.children(|ui| match &lines[row] {
                Line::About => about(ui, podcasts, cx),
                Line::Truncated => {
                    ui.text(cx.t("library.podcast.truncated"))
                        .text_color(theme::INK_DIM);
                }
                Line::Shows(from) => {
                    for show in podcasts.shows.iter().skip(*from).take(columns) {
                        let mut item = show.item();
                        item.subtitle = show.episode_count.map(|count| count.to_string());
                        ui.key(&show.id, |ui| media_card(ui, &item, card, cx));
                    }
                }
                Line::Show(index) => ui.key(&podcasts.shows[*index].id, |ui| {
                    show_row(ui, podcasts, *index, cx);
                }),
                Line::Episodes(episodes) => {
                    for episode in *episodes {
                        ui.key(&episode.id, |ui| {
                            let unfolded = podcasts.unfolded.contains(&episode.id);
                            let item = episode.item(cx.text);
                            media_card_with(ui, &item, card, cx, |ui, cx| {
                                fold(ui, episode, unfolded, cx);
                                if unfolded {
                                    details(ui, episode, cx);
                                }
                            });
                        });
                    }
                }
                Line::Episode(episode) => ui.key(&episode.id, |ui| {
                    let unfolded = podcasts.unfolded.contains(&episode.id);
                    episode_row(ui, episode, unfolded, cx);
                }),
                Line::More(label, action) => {
                    ui.column().w_fill().items_center().py(16).children(|ui| {
                        let more = ui.button(cx.t(label)).outline();
                        if more.loading(podcasts.loading).clicked() {
                            cx.act(action());
                        }
                    });
                }
            });
        });
    });
}

fn episode_lines(episodes: &[Episode], view: View, columns: usize) -> Vec<Line<'_>> {
    match view {
        View::Grid => episodes.chunks(columns).map(Line::Episodes).collect(),
        View::List => episodes.iter().map(Line::Episode).collect(),
    }
}

fn about(ui: &mut Ui<'_>, podcasts: &Podcasts, cx: &mut Cx<'_>) {
    let Some(open) = &podcasts.show else { return };
    ui.column().w_fill().gap(16).children(|ui| {
        ui.heading(&open.show.title);
        if let Some(text) = &open.show.description {
            description(ui, &describe(text), cx);
        }
        if open.truncated {
            ui.text(cx.t("library.podcast.truncated"))
                .text_color(theme::INK_DIM);
        }
    });
}

/// The artwork and words every row starts with.
fn start(ui: &mut Ui<'_>, item: &Item, about: Option<&str>, cx: &mut Cx<'_>) {
    let thumb = ui.stack().size(36, 36).rounded(3).overflow_hidden();
    thumb.children(|ui| artwork(ui, item.cover.as_deref(), 36.0, item.kind, cx.images));
    words(ui, &item.name, about);
}

fn marks(item: &Item, cx: &Cx<'_>) -> Marks {
    Marks {
        kept: cx.basket.has(item.basket_id()),
        line: true,
        ..Marks::default()
    }
}

fn show_row(ui: &mut Ui<'_>, podcasts: &Podcasts, index: usize, cx: &mut Cx<'_>) {
    let show = &podcasts.shows[index];
    let item = show.item();
    let opens = Some(&*item.name);
    let (pressed, row) = item_row(ui, ROW, marks(&item, cx), opens, |ui, _| {
        let count = show.episode_count.map(|count| count.to_string());
        start(ui, &item, count.as_deref(), cx);
        basket_button(ui, &item, DISC, cx);
    });
    if pressed || row.clicked() {
        cx.act(Action::OpenShow(item.id));
    }
}

fn episode_row(ui: &mut Ui<'_>, episode: &Episode, unfolded: bool, cx: &mut Cx<'_>) {
    let item = episode.item(cx.text);
    ui.column().w_fill().children(|ui| {
        item_row(ui, ROW, marks(&item, cx), None, |ui, _| {
            start(ui, &item, item.subtitle.as_deref(), cx);
            play_buttons(ui, &item, cx);
            basket_button(ui, &item, DISC, cx);
            fold(ui, episode, unfolded, cx);
        });
        if unfolded {
            let text = ui.column().w_fill().pl(62.4).pr(12).py(12);
            text.children(|ui| details(ui, episode, cx));
            super::rule(ui, theme::BORDER_SOFT);
        }
    });
}

/// Shows or hides what an episode says about itself, if it does.
fn fold(ui: &mut Ui<'_>, episode: &Episode, unfolded: bool, cx: &mut Cx<'_>) {
    let text = episode.description.as_deref().unwrap_or_default();
    if text.trim().is_empty() {
        return;
    }
    let (label, icon) = if unfolded {
        ("library.podcast.hide_description", IconName::ChevronUp)
    } else {
        ("library.podcast.show_description", IconName::Info)
    };
    if quiet_button(ui, &cx.t(label), icon) {
        cx.act(Action::Unfold(episode.id.clone()));
    }
}

fn details(ui: &mut Ui<'_>, episode: &Episode, cx: &mut Cx<'_>) {
    let text = episode.description.as_deref().unwrap_or_default();
    description(ui, &describe(text), cx);
}

fn description(ui: &mut Ui<'_>, blocks: &[Block], cx: &mut Cx<'_>) {
    ui.column().w_fill().gap(6).children(|ui| {
        for block in blocks {
            let line = ui.rich_text(|line| {
                for span in &block.spans {
                    let mut run = match &span.link {
                        Some(address) => line.link(&span.text, address.clone()),
                        None => line.text(&span.text),
                    };
                    if span.bold {
                        run = run.font_bold();
                    }
                    if span.italic {
                        run.italic();
                    }
                }
            });
            if let Some(address) = line.text_sm().w_fill().clicked_key() {
                cx.act(Action::Link(address));
            }
        }
    });
}
