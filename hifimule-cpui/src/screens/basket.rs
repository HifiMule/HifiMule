//! The basket panel: what is chosen, and its total.

use cpui::{IconName, Ui};

use crate::images::Images;
use crate::state::basket::{Basket, BasketItem, format_size};
use crate::text::Strings;
use crate::theme;
use crate::widgets::media_card::artwork;

/// Shows the panel and returns the id of an item to remove.
pub fn basket(
    ui: &mut Ui<'_>,
    basket: &Basket,
    images: &mut Images,
    text: &Strings,
) -> Option<String> {
    let mut removed = None;
    let panel = ui.column().fill().px(24).pt(24).pb(16);
    panel.bg(theme::BASKET_BG).children(|ui| {
        ui.row().w_fill().pb(24).items_center().children(|ui| {
            ui.heading(text.get("basket.title"));
            ui.spacer();
            ui.badge(basket.items().len()).primary();
        });
        if basket.items().is_empty() {
            ui.column().fill().center().gap(12).children(|ui| {
                ui.icon(IconName::ShoppingCart)
                    .size(48)
                    .text_color(theme::INK.alpha(0.4));
                ui.text(text.get("basket.empty"))
                    .text_color(theme::INK.alpha(0.72));
            });
            return;
        }
        let list = ui.list(basket.items().len()).fill().row_height(78);
        list.show(|ui, row| {
            let item = &basket.items()[row];
            ui.key(&item.id, |ui| {
                if basket_row(ui, item, images, text) {
                    removed = Some(item.id.clone());
                }
            });
        });
        ui.row().w_fill().pt(16).children(|ui| {
            let count = basket
                .tracks()
                .map_or("…".to_owned(), |count| count.to_string());
            let total = match basket.size() {
                Some(size) => text.with(
                    "basket.summary.tracks_size",
                    &[("count", &count), ("size", &format_size(size))],
                ),
                // Sizes are looked up in a later phase; none is better than a wrong one.
                None => text.with(
                    "basket.summary.tracks_size",
                    &[("count", &count), ("size", "…")],
                ),
            };
            ui.text(total).text_size(14.4);
        });
    });
    removed
}

fn basket_row(ui: &mut Ui<'_>, item: &BasketItem, images: &mut Images, text: &Strings) -> bool {
    ui.column().w_fill().pb(12).children(|ui| {
        let card = ui.row().w_fill().h(66).p(8).gap(12).items_center();
        let card = card.bg(theme::FILL).rounded(8);
        let card = card.border(1, theme::BORDER_SOFT).hover(|style| {
            style
                .bg(theme::FILL_HOVER)
                .border(1, theme::ACCENT.alpha(0.26))
        });
        card.children(|ui| {
            ui.stack()
                .size(48, 48)
                .rounded(3)
                .overflow_hidden()
                .children(|ui| artwork(ui, item.cover.as_deref(), 48.0, &item.kind, images));
            ui.column().w_fill().children(|ui| {
                ui.text(&item.name).text_size(13.6).font_medium().truncate();
                ui.text(meta(item, text))
                    .text_size(12)
                    .text_color(theme::INK_DIM)
                    .truncate();
            });
            let label = text.with("basket.actions.remove_named", &[("name", &item.name)]);
            ui.button(&label)
                .icon(IconName::Close)
                .icon_only()
                .tooltip(&label)
                .ghost()
                .small()
                .clicked()
        })
    })
}

fn meta(item: &BasketItem, text: &Strings) -> String {
    let count = item.child_count.to_string();
    let size = format_size(item.size_bytes);
    let known = item.size_bytes > 0;
    if item.kind == "MusicArtist" && known {
        let values = [("count", count.as_str()), ("size", &size)];
        return text.with("basket.item.artist_meta", &values);
    }
    let label = match item.kind.as_str() {
        "MusicArtist" => text.get("library.mode.artists"),
        "MusicGenre" => text.get("library.mode.genres"),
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
    if known {
        let values = [
            ("label", label.as_str()),
            ("count", &count),
            ("size", &size),
        ];
        text.with("basket.item.meta", &values)
    } else if item.kind == "MusicArtist" {
        // The count of an artist is of albums until the tracks are looked up.
        label
    } else {
        text.with(
            "basket.item.track_count_type",
            &[("count", &count), ("type", &label)],
        )
    }
}
