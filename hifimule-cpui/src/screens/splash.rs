//! Shown while the daemon is found or started, and when that fails.

use cpui::accesskit::Role;
use cpui::{Bitmap, Color, Theme, Ui};

use crate::text::Strings;
use crate::theme;

pub enum Splash<'a> {
    Connecting,
    Ready,
    /// A life cycle error code, explained by the catalogue when it knows it.
    Failed(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Retry,
    Close,
}

const KNOWN_ERRORS: [&str; 10] = [
    "LEGACY_DAEMON_RUNNING",
    "LEGACY_ENDPOINT_OCCUPIED",
    "LOCAL_ACCESS_DENIED",
    "PROTOCOL_MISMATCH",
    "OWNER_CHANGED",
    "DAEMON_STOPPED",
    "SPAWN_FAILED",
    "STARTUP_TIMEOUT",
    "STATE_LOAD_TIMEOUT",
    "UNSAFE_RUNTIME_PATH",
];

pub fn splash(
    ui: &mut Ui<'_>,
    state: &Splash<'_>,
    logo: &Bitmap,
    text: &Strings,
) -> Option<Action> {
    let message = match state {
        Splash::Connecting => text.get("ui.splash.connecting_daemon"),
        Splash::Ready => text.get("ui.splash.daemon_ready"),
        Splash::Failed(code) if KNOWN_ERRORS.contains(code) => {
            text.get(&format!("lifecycle.error.{code}"))
        }
        Splash::Failed(_) => text.get("ui.splash.failed"),
    };
    let failed = matches!(state, Splash::Failed(_));
    let mut action = None;
    ui.column().fill().center().children(|ui| {
        let card = ui.column().size(360, 460).p(40).items_center();
        let card = card.bg(theme::SPLASH_BG).rounded(24);
        let card = card.border(1, theme::BORDER);
        let card = card.shadow(18, 8, Color::hex(0).alpha(0.4)).drag_window();
        card.children(|ui| {
            ui.image(logo).size(160, 160).alt("HifiMule");
            ui.column().pt(30).children(|ui| {
                ui.text("HifiMule").text_size(24).font_semibold();
            });
            ui.spacer();
            ui.text(&message)
                .text_size(14)
                .text_color(theme::INK.alpha(0.7))
                .text_align(cpui::Align::Center)
                .w_fill()
                .aria_label(&message)
                .aria_role(if failed { Role::Alert } else { Role::Status });
            ui.column().h(20).children(|_| {});
            if failed {
                action = buttons(ui, text);
            } else {
                loader(ui);
            }
        });
    });
    action
}

fn buttons(ui: &mut Ui<'_>, text: &Strings) -> Option<Action> {
    let violet = Theme {
        radius: 8.0,
        accent_foreground: Color::hex(0xffffff),
        ..ui.theme().with_accent(theme::SPLASH_PRIMARY)
    };
    let mut action = None;
    ui.with_theme(violet, |ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            let retry = ui.button(text.get("lifecycle.retry")).primary().w_fill();
            if retry.clicked() {
                action = Some(Action::Retry);
            }
            let close = ui.button(text.get("lifecycle.close")).outline().w_fill();
            if close.clicked() {
                action = Some(Action::Close);
            }
        });
    });
    action
}

/// A bar that crosses the track every two seconds, still when motion is off.
fn loader(ui: &mut Ui<'_>) {
    let still = ui.theme().motion == 0.0;
    let phase = if still {
        0.5
    } else {
        ui.request_repaint();
        let t = ui.elapsed().as_secs_f32() % 2.0 / 2.0;
        t * t * (3.0 - 2.0 * t)
    };
    ui.canvas(cpui::Sizing::FILL, 4).rounded(2).paint(|p| {
        let (width, height) = p.size();
        p.rounded(cpui::Rect::new(0.0, 0.0, width, height), 2.0, theme::BORDER);
        let bar = width * 0.4;
        let left = (phase * (width + bar) - bar).max(0.0);
        let right = (phase * (width + bar)).min(width);
        let shown = cpui::Rect::new(left, 0.0, (right - left).max(0.0), height);
        p.rounded(shown, 2.0, theme::SPLASH_PRIMARY);
    });
}
