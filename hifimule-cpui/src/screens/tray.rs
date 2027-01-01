//! How to get a tray icon on GNOME, which shows none by itself.

use cpui::{IconName, Place, Ui};

use super::Action;
use crate::shell::tray_support::TraySupport;
use crate::text::Strings;
use crate::theme;

pub const EXTENSION: &str = "https://extensions.gnome.org/extension/615/appindicator-support/";
const FEDORA: &str = "sudo dnf install gnome-shell-extension-appindicator";
const WIDTH: f32 = 480.0;

/// The guidance shown, and what the last check said.
#[derive(Debug, Clone, Default)]
pub struct Guidance {
    pub fedora: bool,
    pub checking: bool,
    pub note: Option<&'static str>,
}

impl Guidance {
    /// What to show after a check, if anything.
    pub fn after(shown: Option<Guidance>, found: TraySupport) -> Option<Guidance> {
        match (shown, found) {
            (_, TraySupport::Available | TraySupport::NotApplicable) => None,
            (None, TraySupport::Unknown) => None,
            (Some(shown), TraySupport::Unknown) => Some(Guidance {
                checking: false,
                note: Some("traySetup.unknown"),
                ..shown
            }),
            (shown, TraySupport::Missing { fedora }) => Some(Guidance {
                fedora,
                checking: false,
                note: shown.map(|_| "traySetup.stillMissing"),
            }),
        }
    }
}

pub fn guidance(ui: &mut Ui<'_>, shown: &Guidance, text: &Strings, actions: &mut Vec<Action>) {
    let (width, height) = ui.window_size();
    let size = WIDTH.min(width - 32.0);
    // Its height is known once it is drawn.
    let tall = ui.local("tray-height", || 300.0);
    let place = Place::At(width - size - 16.0, (height - tall - 16.0).max(16.0));
    let panel = ui.overlay(place).w(size).p(20).gap(12);
    let panel = panel.bg(theme::SURFACE).rounded(8).border(1, theme::BORDER);
    let ((), panel) = panel.children_with_response(|ui| {
        ui.heading(text.get("traySetup.title"));
        ui.text(text.get("traySetup.body"));
        if shown.fedora {
            ui.text(text.get("traySetup.fedora"));
            ui.text(FEDORA).mono().text_sm().selectable();
        } else {
            ui.text(text.get("traySetup.generic"));
        }
        ui.text(text.get("traySetup.activation"));
        if let Some(note) = shown.note {
            ui.alert(text.get(note)).warning();
        }
        ui.flow().w_fill().gap(8).children(|ui| {
            let page = ui.button(text.get("traySetup.extensionPage")).outline();
            if page.small().icon(IconName::ExternalLink).clicked() {
                actions.push(Action::Link(EXTENSION.to_owned()));
            }
            let check = ui.button(text.get("traySetup.checkAgain")).primary();
            if check.small().loading(shown.checking).clicked() {
                actions.push(Action::CheckTray);
            }
            if ui
                .button(text.get("traySetup.dismiss"))
                .small()
                .ghost()
                .clicked()
            {
                actions.push(Action::HideTray);
            }
        });
    });
    let drawn = panel.rect().h;
    if drawn > 0.0 {
        ui.local_mut("tray-height", || 300.0, |kept| *kept = drawn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guidance_appears_only_when_a_host_is_known_to_be_missing() {
        let missing = TraySupport::Missing { fedora: true };
        assert!(Guidance::after(None, TraySupport::Unknown).is_none());
        let shown = Guidance::after(None, missing).unwrap();
        assert!(shown.fedora && shown.note.is_none());
        let again = Guidance::after(Some(shown.clone()), missing).unwrap();
        assert_eq!(again.note, Some("traySetup.stillMissing"));
        let unknown = Guidance::after(Some(shown.clone()), TraySupport::Unknown).unwrap();
        assert!(unknown.fedora && unknown.note == Some("traySetup.unknown"));
        assert!(Guidance::after(Some(shown), TraySupport::Available).is_none());
    }
}
