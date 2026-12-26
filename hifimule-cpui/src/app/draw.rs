//! The main window.

use cpui::{Gradient, IconName, Key, Ui};

use super::{Entry, HifiMule};
use crate::screens::library::Sizes;
use crate::screens::{
    Action, Cx, basket, library, login, playlists, podcasts, servers, shutdown, tracks, tray,
};
use crate::state::library::Mode;
use crate::state::login::Purpose;
use crate::theme;

impl HifiMule {
    pub fn hub(&mut self, ui: &mut Ui<'_>) {
        if !self.ready_reported {
            self.ready_reported = true;
            let daemon = self.daemon.clone();
            std::thread::spawn(move || daemon.report_ready());
        }
        if self.shutdown.is_some() {
            return self.quitting(ui);
        }
        self.shutdown_reported = false;
        for notice in self.notices.drain(..) {
            let toast = ui.toast(notice.text);
            if notice.failed {
                toast.danger().persistent();
            } else {
                toast.success();
            }
        }
        let mut actions = if self.entry == Entry::FirstLogin {
            let mut actions = Vec::new();
            if let Some(login) = &mut self.login {
                login::first_login(ui, login, &self.text, &mut actions);
            }
            actions
        } else {
            self.panels(ui)
        };
        self.dialogs(ui, &mut actions);
        self.probe_when_due(ui);
        for action in actions {
            self.act(action, ui);
            ui.request_repaint();
        }
    }

    fn panels(&mut self, ui: &mut Ui<'_>) -> Vec<Action> {
        let window = ui.window_size().0;
        let (min, max) = if window <= 980.0 {
            (300.0, 360.0)
        } else {
            (330.0, 440.0)
        };
        let mut width = self.basket_width.unwrap_or(window * 0.32).clamp(min, max);
        let declared = width;
        let mut removed = None;
        let mut hub = Vec::new();
        let text = self.text.clone();
        let mut cx = Cx {
            basket: &self.basket,
            images: &mut self.images,
            text: &text,
            writes_playlists: self.servers.writes_playlists,
            adding: &self.adding,
            actions: Vec::new(),
        };
        let background = Gradient::linear(45.0, theme::APP_BG_START, theme::APP_BG_END);
        let background = background.via(theme::APP_BG).via_at(0.58);
        ui.row().fill().bg_gradient(background).children(|ui| {
            let split = ui.resizable(&mut width).size_second().min(min).max(max);
            split
                .min_rest(480)
                .first(|ui| {
                    ui.column().fill().bg(theme::LIBRARY_BG).children(|ui| {
                        let sizes = Sizes::of(ui);
                        library::header(ui, sizes.side, &text, |ui| {
                            let failed = self.refresh_failed;
                            servers::server_hub(
                                ui,
                                &self.servers,
                                failed,
                                self.switching,
                                &text,
                                &mut hub,
                            );
                        });
                        self.grid = None;
                        if self.entry == Entry::Unreadable {
                            let message = cx.t("playback.snapshots.loadError");
                            let retry = cx.t("playback.retry");
                            let icon = IconName::Warning;
                            if crate::screens::notice(ui, icon, &message, Some(&retry)) {
                                cx.act(Action::RefreshServers);
                            }
                            return;
                        }
                        if self.servers.current().is_none() {
                            return crate::screens::empty(ui, &cx.t("library.selectServerEmpty"));
                        }
                        if !self.library.modes.is_empty() {
                            library::tabs(ui, &self.library, &mut cx);
                        }
                        match self.library.mode {
                            Some(Mode::Tracks) => {
                                tracks::tracks(ui, &self.tracks, sizes.side, &mut cx)
                            }
                            Some(mode @ (Mode::Podcasts | Mode::RecentEpisodes)) => {
                                let view = self.library.view;
                                podcasts::podcasts(
                                    ui,
                                    &mut self.podcasts,
                                    mode,
                                    view,
                                    sizes,
                                    &mut cx,
                                );
                            }
                            _ => {
                                self.grid = library::library(ui, &mut self.library, sizes, &mut cx);
                            }
                        }
                    });
                })
                .second(|ui| {
                    removed = basket::basket(ui, cx.basket, cx.images, &text);
                });
        });
        let mut actions = cx.actions;
        actions.append(&mut hub);
        // Until it is dragged, the basket keeps its share of the window.
        if width != declared {
            self.basket_width = Some(width);
        }
        if let Some(id) = removed {
            self.basket.remove(&id);
            ui.request_repaint();
        }
        actions
    }

    fn dialogs(&mut self, ui: &mut Ui<'_>, actions: &mut Vec<Action>) {
        let text = self.text.clone();
        let none_open = self.login.is_none()
            && self.edit.is_none()
            && self.removal.is_none()
            && self.to_playlist.is_none();
        match &mut self.login {
            Some(login) if login.purpose != Purpose::First => {
                login::login_dialog(ui, login, &text, actions);
            }
            _ => ui.close_dialog(login::DIALOG),
        }
        match &mut self.edit {
            Some(edit) => {
                if servers::edit_dialog(ui, edit, &text, actions) {
                    self.edit = None;
                }
            }
            None => ui.close_dialog(servers::EDIT_DIALOG),
        }
        match &self.removal {
            Some(removal) => {
                let selected = self.servers.selected.as_ref() == Some(&removal.server.id);
                if servers::remove_dialog(ui, removal, selected, &text, actions) {
                    self.removal = None;
                }
            }
            None => ui.close_dialog(servers::REMOVE_DIALOG),
        }
        match &mut self.to_playlist {
            Some(state) => {
                if playlists::playlist_dialog(ui, state, &text, actions) {
                    self.to_playlist = None;
                }
            }
            None => ui.close_dialog(playlists::DIALOG),
        }
        if let Some(guidance) = &self.guidance {
            tray::guidance(ui, guidance, &text, actions);
        }
        let checked = !(self.library.selection.is_empty() && self.tracks.selection.is_empty());
        // An open menu takes the key before this can.
        if none_open && checked && ui.take_key(Key::Escape) {
            actions.push(Action::ClearSelection);
        }
    }

    /// In place of everything else, in whichever window is open.
    pub(super) fn quitting(&mut self, ui: &mut Ui<'_>) {
        let mut actions = Vec::new();
        if let Some(quit) = &self.shutdown {
            shutdown::shutdown(ui, quit, &self.text, &mut actions);
            if quit.stopping() && !self.shutdown_reported {
                self.shutdown_reported = true;
                let (daemon, id) = (self.daemon.clone(), quit.id().to_owned());
                std::thread::spawn(move || daemon.report_shutdown(&id));
            }
        }
        for action in actions {
            self.act(action, ui);
            ui.request_repaint();
        }
    }
}
