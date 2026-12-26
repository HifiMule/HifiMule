//! One artist or album in the grid: artwork, the basket button over it, and its title.

use cpui::{Color, IconName, Response, Theme, Ui};

use crate::images::{Art, Images};
use crate::state::library::Item;
use crate::text::Strings;
use crate::theme;

/// Shows the card and returns true when its basket button is pressed.
pub fn media_card(
    ui: &mut Ui<'_>,
    item: &Item,
    width: f32,
    selected: bool,
    images: &mut Images,
    text: &Strings,
) -> bool {
    let hovered = ui.local(("hovered", &item.id), || false);
    let lift = ui.animate(("lift", &item.id), if hovered { 1.0 } else { 0.0 });
    let border = if hovered {
        theme::ACCENT.alpha(0.35)
    } else {
        theme::BORDER
    };
    let card = ui.column().w(width).self_stretch().bg(theme::SURFACE);
    let card = card.rounded(8).border(1, border);
    let card = card.when(lift > 0.0, |card| {
        card.translate(0, -2.0 * lift)
            .shadow(24, 10, Color::hex(0).alpha(0.28 * lift))
    });
    let (pressed, response): (bool, Response) = card.children_with_response(|ui| {
        let pressed = cover(ui, item, width - 2.0, selected, hovered, images, text);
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
        });
        pressed
    });
    ui.local_mut(
        ("hovered", &item.id),
        || false,
        |kept| *kept = response.hovered(),
    );
    pressed
}

fn cover(
    ui: &mut Ui<'_>,
    item: &Item,
    side: f32,
    selected: bool,
    hovered: bool,
    images: &mut Images,
    text: &Strings,
) -> bool {
    let shown = ui.animate(
        ("overlay", &item.id),
        if hovered || selected { 1.0 } else { 0.0 },
    );
    // The clip is here, at a fixed size: a clipped card would not grow with its words.
    let cover = ui.stack().size(side, side).bg(theme::ARTWORK_BG);
    let cover = cover.rounded_t(7).overflow_hidden();
    cover.children(|ui| {
        artwork(ui, item.cover.as_deref(), side, item.kind, images);
        // Not quite invisible: the keyboard skips what is, and focus is what shows the button.
        let overlay = ui.column().size(side, side).center();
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
        overlay.children(|ui| {
            let round = Theme {
                radius: 20.0,
                ..ui.theme()
            };
            let (action, icon) = if selected {
                ("tracks.view.remove_from_basket", IconName::Minus)
            } else {
                ("tracks.view.add_to_basket", IconName::Plus)
            };
            let label = format!("{} — {}", text.get(action), item.name);
            ui.with_theme(round, |ui| {
                let button = ui.button(&label).icon(icon).icon_only().tooltip(&label);
                let button = if selected {
                    button.danger()
                } else {
                    button.primary()
                };
                button.clicked()
            })
        })
    })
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
