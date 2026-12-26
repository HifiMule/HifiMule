//! The buttons beside an item that play it.

use std::collections::HashSet;

use cpui::{IconName, Theme, Ui};

use crate::screens::player::Do;
use crate::screens::{Action, Cx};
use crate::state::library::Item;
use crate::state::player::Press;
use crate::theme;

/// What these buttons depend on beside the item.
#[derive(Clone, Copy)]
pub struct Playing<'a> {
    pub pressed: &'a HashSet<(Press, String)>,
    /// One radio is started at a time, from wherever it was asked for.
    pub radio_starting: bool,
    /// The playlists shown are of music.
    pub playlists: bool,
    /// The server browsed can be named to the player.
    pub server: bool,
}

/// What an item offers, in the order of its buttons.
fn offers(item: &Item, playlists: bool) -> Vec<(Press, &'static str, IconName)> {
    let play = |key| (Press::Play, key, IconName::Play);
    match item.kind {
        "Audio" => vec![
            play("playback.play_track"),
            (
                Press::Preview,
                "playback.preview_track",
                IconName::Headphones,
            ),
            (Press::Queue, "playback.add_to_queue", IconName::List),
        ],
        "BookPart" => vec![play("library.books.play_part")],
        "MusicAlbum" => vec![play("playback.play_album")],
        "Book" => vec![play("library.books.play_book")],
        "PodcastEpisode" => vec![play("library.podcast.play")],
        "Playlist" if playlists => vec![play("playback.play_playlist")],
        _ => Vec::new(),
    }
}

/// The name of the button that starts a radio from this item, if one can be.
fn radio(item: &Item, playlists: bool) -> Option<&'static str> {
    match item.kind {
        "MusicArtist" if item.basket_kind() != "BookAuthor" => Some("playback.radio.start_artist"),
        "Playlist" if playlists && item.count > 0 => Some("playback.radio.start_playlist"),
        "MusicGenre" => Some("playback.radio.start_genre"),
        _ => None,
    }
}

fn button(ui: &mut Ui<'_>, label: &str, icon: IconName, enabled: bool, waits: bool) -> bool {
    let quiet = Theme {
        foreground: theme::QUIET,
        control_height: 32.0,
        ..ui.theme()
    };
    ui.with_theme(quiet, |ui| {
        let icon = if waits { IconName::Hourglass } else { icon };
        let button = ui.button(label).icon(icon).icon_only().tooltip(label);
        button.ghost().disabled(!enabled || waits).clicked()
    })
}

pub fn play_buttons(ui: &mut Ui<'_>, item: &Item, cx: &mut Cx<'_>) {
    let playing = cx.playing;
    let known = item.server_id.is_some() || playing.server;
    let named = |key: &str, cx: &Cx<'_>| cx.text.with(key, &[("title", &item.name)]);
    for (press, key, icon) in offers(item, playing.playlists) {
        let label = named(key, cx);
        let waits = playing.pressed.contains(&(press, item.id.clone()));
        let something = item.kind != "Playlist" || item.count > 0;
        if button(ui, &label, icon, known && something, waits) {
            let item = item.clone();
            cx.act(Action::Player(match press {
                Press::Play => Do::Play(item),
                Press::Preview => Do::Preview(item),
                Press::Queue => Do::Queue(item),
            }));
        }
    }
    if let Some(key) = radio(item, playing.playlists).filter(|_| known) {
        let waits = playing.radio_starting;
        let label = if waits {
            cx.t("playback.selection.starting")
        } else {
            named(key, cx)
        };
        if button(ui, &label, IconName::Rss, true, waits) {
            cx.act(Action::Player(Do::Radio(item.clone())));
        }
    }
}
