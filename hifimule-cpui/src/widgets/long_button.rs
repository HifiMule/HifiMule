//! Buttons for a narrow panel. CPUI never breaks the words of a button, and what is short in
//! English can be twice as long in German.

use cpui::accesskit::Role;
use cpui::{Align, ButtonVariant, IconName, Theme, Ui};

/// Space at the sides of the words.
const SIDES: f32 = 28.0;
const ICON: f32 = 24.0;

#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub kind: ButtonVariant,
    pub icon: Option<IconName>,
    pub small: bool,
    /// As wide as there is room for, not as its words are.
    pub wide: bool,
    /// Its words begin at the left, as in a list, rather than being centered.
    pub at_start: bool,
    pub enabled: bool,
    pub busy: bool,
}

impl Look {
    pub fn new(kind: ButtonVariant) -> Look {
        Look {
            kind,
            icon: None,
            small: false,
            wide: true,
            at_start: false,
            enabled: true,
            busy: false,
        }
    }
}

/// About how wide these words are, rather too much than too little.
pub fn width(words: &str, size: f32) -> f32 {
    let one = |letter: char| match letter {
        'i' | 'j' | 'l' | 'I' | ' ' | '.' | ',' | '\'' | '’' | ':' => 0.28,
        't' | 'f' | 'r' => 0.37,
        'm' | 'w' | 'M' | 'W' | '…' | '—' => 0.9,
        letter if letter.is_uppercase() => 0.68,
        _ => 0.58,
    };
    words.chars().map(one).sum::<f32>() * size
}

/// How many lines words take where `room` is left for them, and how wide the longest is.
fn lines(words: &str, size: f32, room: f32) -> (usize, f32) {
    let space = 0.28 * size;
    let (mut lines, mut used, mut widest) = (1, 0.0_f32, 0.0_f32);
    for word in words.split(' ') {
        let word = width(word, size);
        if used > 0.0 && used + space + word > room {
            (lines, used) = (lines + 1, word);
        } else {
            used += if used > 0.0 { space + word } else { word };
        }
        widest = widest.max(used);
    }
    (lines, widest)
}

/// A button within `room`, on more lines when its words need them. Returns true when pressed.
pub fn long_button(ui: &mut Ui<'_>, words: &str, look: Look, room: f32) -> bool {
    let theme = ui.theme();
    let size = if look.small { 13.0 } else { theme.font_size };
    let icon = if look.icon.is_some() { ICON } else { 0.0 };
    let (lines, widest) = lines(words, size, room - SIDES - icon);
    if lines == 1 && !look.at_start {
        let button = ui.button(words).variant(look.kind);
        let button = button.when(look.small, |button| button.small());
        let button = button.when(look.wide, |button| button.w_fill());
        let button = button.when_some(look.icon, |button, icon| button.icon(icon));
        let button = button.disabled(!look.enabled).loading(look.busy);
        return button.clicked();
    }
    let height = (lines as f32 * size * 1.35 + 14.0).max(theme.control_height);
    let ink = match look.kind {
        ButtonVariant::Primary => theme.accent_foreground,
        _ => theme.foreground,
    };
    let enabled = look.enabled && !look.busy;
    let ink = ink.alpha(if enabled { 1.0 } else { theme.disabled_opacity });
    let tall = Theme {
        control_height: height,
        ..theme
    };
    ui.stack().w_fill().h(height).children(|ui| {
        let button = ui.with_theme(tall, |ui| {
            let button = ui.button("").variant(look.kind).w_fill().aria_label(words);
            button.disabled(!enabled).clicked()
        });
        let over = ui.row().fill().px(12).gap(8).items_center();
        let over = over.when(!look.at_start, |over| over.justify_center());
        over.children(|ui| {
            if look.busy {
                ui.spinner().size(size + 2.0);
            } else if let Some(icon) = look.icon {
                ui.icon(icon).size(size + 2.0).text_color(ink);
            }
            // The button is named already.
            let told = ui.text(words).text_size(size).text_color(ink);
            let told = told.aria_role(Role::GenericContainer);
            if look.at_start {
                told.w_fill();
            } else {
                told.text_align(Align::Center).w(widest);
            }
        });
        button
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_go_to_the_next_line_when_they_do_not_fit() {
        assert_eq!(lines("Synchronisierung starten", 16.0, 200.0).0, 1);
        assert_eq!(lines("Synchronisierung wiederholen", 16.0, 190.0).0, 2);
        assert_eq!(
            lines("Automatisches Füllen konfigurieren", 13.0, 180.0).0,
            2
        );
        // A word too long for any line still takes one.
        assert_eq!(lines("Synchronisierung", 16.0, 20.0).0, 1);
    }
}
