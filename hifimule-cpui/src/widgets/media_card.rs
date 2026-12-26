//! One item in the grid: artwork, the buttons over it, and its title. Its buttons and menu are
//! those of a row in the list as well.

use cpui::{ButtonVariant, Color, CursorIcon, IconName, Response, Theme, Ui};

use crate::app::curation::Curate;
use crate::images::{Art, Images};
use crate::screens::{Action, Cx};
use crate::state::library::Item;
use crate::theme;
use crate::widgets::play_buttons::play_buttons;
use crate::widgets::press::under;

/// The space around what a card holds.
const PADDING: f32 = 20.0;

/// Shows the card. A click on it opens the item, if there is something inside.
pub fn media_card(ui: &mut Ui<'_>, item: &Item, width: f32, cx: &mut Cx<'_>) {
    media_card_with(ui, item, width, cx, |_, _| ());
}

/// A card with more below its words.
pub fn media_card_with(
    ui: &mut Ui<'_>,
    item: &Item,
    width: f32,
    cx: &mut Cx<'_>,
    more: impl FnOnce(&mut Ui<'_>, &mut Cx<'_>),
) {
    let hovered = ui.local(("hovered", &item.id), || false);
    let rises = hovered && ui.theme().motion > 0.0;
    let lift = ui.animate(("lift", &item.id), if rises { 1.0 } else { 0.0 });
    let border = if hovered {
        theme::ACCENT.alpha(0.35)
    } else {
        theme::BORDER
    };
    let card = ui.column().w(width).self_stretch().bg(theme::SURFACE);
    let card = card.rounded(8).border(1, border).p(PADDING);
    let card = card.when(lift > 0.0, |card| {
        card.translate(0, -2.0 * lift)
            .shadow(24, 10, Color::hex(0).alpha(0.28 * lift))
    });
    let (cover, response): (Response, Response) = card.children_with_response(|ui| {
        let cover = cover(ui, item, width - 2.0 - 2.0 * PADDING, hovered, cx);
        let words = ui.column().w_fill().px(12).pt(10.4).pb(11.2).min_h(56);
        words.children(|ui| {
            ui.text(&item.name)
                .text_size(14.4)
                .font_semibold()
                .truncate();
            if let Some(subtitle) = &item.subtitle {
                ui.text(subtitle)
                    .text_size(12.8)
                    .text_color(theme::INK_DIM)
                    .line_clamp(3);
            }
            if let Some(year) = item.year {
                ui.text(year).text_size(12).text_color(theme::INK_DIM);
            }
            ui.flow().w_fill().children(|ui| {
                play_buttons(ui, item, cx);
                curate_button(ui, item, cx);
                playlist_button(ui, item, cx);
            });
            more(ui, cx);
        });
        cover
    });
    ui.local_mut(
        ("hovered", &item.id),
        || false,
        |kept| *kept = response.hovered(),
    );
    playlist_menu(ui, &response, item, cx);
    if opens(item) {
        if response.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        if response.clicked() || cover.clicked() {
            cx.act(Action::Enter(item.clone()));
        }
    }
}

fn opens(item: &Item) -> bool {
    item.target().is_some() || item.kind == "PodcastShow"
}

fn cover(ui: &mut Ui<'_>, item: &Item, side: f32, hovered: bool, cx: &mut Cx<'_>) -> Response {
    let selected = cx.basket.has(item.basket_id());
    let shown = ui.animate(
        ("overlay", &item.id),
        if hovered || selected { 1.0 } else { 0.0 },
    );
    // The clip is here, at a fixed size: a clipped card would not grow with its words.
    let cover = ui.stack().size(side, side).bg(theme::ARTWORK_BG);
    let cover = cover.rounded_t(7).overflow_hidden();
    cover.children(|ui| {
        artwork(ui, item.cover.as_deref(), side, item.kind, cx.images);
        if opens(item) && under(ui, &item.name, side, side) {
            cx.act(Action::Enter(item.clone()));
        }
        // Not quite invisible: the keyboard skips what is, and focus is what shows the button.
        let overlay = ui.row().size(side, side).center().gap(12);
        let overlay = overlay
            .bg(Color::hex(0).alpha(0.4))
            .opacity(shown.max(0.004));
        let overlay = overlay
            .border(
                4,
                if selected {
                    theme::PRIMARY
                } else {
                    theme::PRIMARY.alpha(0.0)
                },
            )
            .focus_within(|style| style.opacity(1.0));
        let ((), overlay) = overlay.children_with_response(|ui| {
            basket_button(ui, item, 28.0, cx);
        });
        overlay
    })
}

/// An icon that can be pressed, without a frame.
pub fn quiet_button(ui: &mut Ui<'_>, label: &str, icon: IconName) -> bool {
    let quiet = Theme {
        foreground: theme::QUIET,
        control_height: 32.0,
        ..ui.theme()
    };
    ui.with_theme(quiet, |ui| {
        let button = ui.button(label).icon(icon).icon_only().tooltip(label);
        button.ghost().clicked()
    })
}

/// Puts the item into the basket, or takes it out: a disc of the size given.
pub fn basket_button(ui: &mut Ui<'_>, item: &Item, size: f32, cx: &mut Cx<'_>) {
    let selected = cx.basket.has(item.basket_id());
    let (action, icon) = if selected {
        ("tracks.view.remove_from_basket", IconName::Minus)
    } else {
        ("tracks.view.add_to_basket", IconName::Plus)
    };
    let label = format!("{} — {}", cx.t(action), item.name);
    let disc = Theme {
        radius: size / 2.0,
        control_height: size,
        secondary: theme::QUIET,
        secondary_foreground: theme::SURFACE,
        ..ui.theme()
    };
    let clicked = ui.with_theme(disc, |ui| {
        let button = ui.button(&label).icon(icon).icon_only().tooltip(&label);
        let button = button.variant(ButtonVariant::Secondary);
        button.loading(cx.adding.contains(&item.id)).clicked()
    });
    if clicked {
        cx.act(Action::ToggleBasket(item.clone()));
    }
}

fn to_playlist(item: &Item) -> Action {
    Action::ToPlaylist(vec![item.id.clone()], item.name.clone())
}

/// Opens a playlist to change it, where playlists are listed and the server lets it.
pub fn curate_button(ui: &mut Ui<'_>, item: &Item, cx: &mut Cx<'_>) {
    if !cx.curates || item.kind != "Playlist" {
        return;
    }
    let label = format!("{} — {}", cx.t("playlist.curation.curate_btn"), item.name);
    if quiet_button(ui, &label, IconName::Edit) {
        cx.act(Action::Curate(Curate::Open(item.clone())));
    }
}

/// Adds the item to a playlist, where the server lets it.
pub fn playlist_button(ui: &mut Ui<'_>, item: &Item, cx: &mut Cx<'_>) {
    if !cx.writes_playlists || !item.goes_in_playlists() {
        return;
    }
    let label = format!(
        "{} — {}",
        cx.t("playlist.context.add_to_playlist"),
        item.name
    );
    if quiet_button(ui, &label, IconName::PlaySquare) {
        cx.act(to_playlist(item));
    }
}

/// The same from the secondary button of the mouse.
pub fn playlist_menu(ui: &mut Ui<'_>, target: &Response, item: &Item, cx: &mut Cx<'_>) {
    if !cx.writes_playlists || !item.goes_in_playlists() {
        return;
    }
    let label = cx.t("playlist.context.add_to_playlist");
    ui.context_menu(target).children(|ui| {
        if ui.menu_item(label).icon(IconName::PlaySquare).clicked() {
            cx.act(to_playlist(item));
        }
    });
}

/// A square of artwork, or a stand-in while it loads and when there is none.
pub fn artwork(ui: &mut Ui<'_>, id: Option<&str>, side: f32, kind: &str, images: &mut Images) {
    match id.map_or(Art::Missing, |id| images.get(id)) {
        Art::Ready(bitmap) => {
            ui.image(bitmap).size(side, side);
        }
        Art::Loading => {
            ui.column()
                .size(side, side)
                .bg(theme::FILL_HOVER)
                .children(|_| {});
        }
        Art::Missing => {
            let icon = match kind {
                "MusicArtist" => IconName::Mic,
                "Playlist" => IconName::List,
                "MusicGenre" => IconName::Tag,
                "Book" | "BookPart" => IconName::Bookmark,
                "PodcastShow" | "PodcastEpisode" => IconName::Rss,
                _ => IconName::Music,
            };
            ui.column().size(side, side).center().children(|ui| {
                ui.icon(icon)
                    .size(side * 0.3)
                    .text_color(theme::INK_DIM.alpha(0.5));
            });
        }
    }
}
