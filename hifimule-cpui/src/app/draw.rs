//! The main window.

use std::time::Instant;

use cpui::{Gradient, IconName, Key, Theme, ToastPosition, Ui};

use super::{Entry, HifiMule, Message};
use crate::app::snapshots::Keep;
use crate::screens::library::Sizes;
use crate::screens::player::Do;
use crate::screens::{
    Action, Cx, autofill, basket, curation, device, library, login, player, playing, playlists,
    podcasts, profiles, repair, servers, shutdown, snapshots, sync, tracks, tray,
};
use crate::shell::comfort;
use crate::state::library::Mode;
use crate::state::login::Purpose;
use crate::theme;
use crate::widgets::play_buttons::Playing;

impl HifiMule {
    pub fn hub(&mut self, ui: &mut Ui<'_>) {
        if !self.ready_reported {
            self.ready_reported = true;
            self.spawn(|daemon| Message::OpenedFor(daemon.report_ready()));
        }
        if self.shutdown.is_some() {
            return self.quitting(ui);
        }
        self.shutdown_reported = false;
        match self.wanted.take() {
            Some("profiles") => self.open_profiles(None, false),
            // Before the first login there is no player to show.
            Some("output") if self.entry != Entry::FirstLogin => self.show_outputs(true),
            Some("settings") if self.entry != Entry::FirstLogin => self.play(Do::ShowSettings),
            _ => {}
        }
        // At the bottom they would lie on the buttons of the basket and of the panels.
        ui.set_toast_position(ToastPosition::TopRight);
        self.settle_in(ui);
        for (matter, words) in self.news() {
            ui.toast(words).key(matter);
        }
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
        self.search_when_due(ui);
        for due in [self.outputs_due(), self.radio_due()].into_iter().flatten() {
            ui.request_repaint_after(due);
        }
        for action in actions {
            self.act(action, ui);
            ui.request_repaint();
        }
    }

    /// Follows what the system asks of the interface. It is read again whenever the window comes
    /// forward: that is where one returns from the settings.
    fn settle_in(&mut self, ui: &mut Ui<'_>) {
        let in_front = ui.window_focused();
        let now = Instant::now();
        if in_front && !self.in_front && self.comfort_due.is_some() {
            self.comfort_due = Some(now);
        }
        self.in_front = in_front;
        // Nothing says when it changes. Until the answer is there it is not asked again.
        if let Some(due) = self.comfort_due.filter(|_| in_front) {
            if due <= now {
                self.comfort_due = None;
                self.spawn(|daemon| Message::Comfort(daemon.comfort()));
            } else {
                ui.request_repaint_after(due - now);
            }
        }
        comfort::set_reader(self.comfort.reader);
        let theme = ui.theme();
        if self.comfort.still && theme.motion > 0.0 {
            ui.set_theme(Theme {
                motion: 0.0,
                ..theme
            });
            self.stilled = true;
        } else if self.stilled && !self.comfort.still {
            ui.set_theme(theme::theme());
            self.stilled = false;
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
        let mut hub = Vec::new();
        let mut on_basket = Vec::new();
        let text = self.text.clone();
        let target = self.target();
        let syncing = self.sync.is_busy();
        let playing = Playing {
            pressed: &self.player.pressed.clone(),
            radio_starting: self.player.radio_starting,
            playlists: self.plays_playlists(),
            server: self.server().is_some(),
        };
        let mut cx = Cx {
            basket: &self.basket,
            images: &mut self.images,
            text: &text,
            writes_playlists: self.servers.writes_playlists,
            curates: self.servers.writes_playlists && self.library.mode == Some(Mode::Playlists),
            adding: &self.adding,
            playing,
            actions: Vec::new(),
        };
        let background = Gradient::linear(45.0, theme::APP_BG_START, theme::APP_BG_END);
        let background = background.via(theme::APP_BG).via_at(0.58);
        ui.row().fill().bg_gradient(background).children(|ui| {
            let split = ui.resizable(&mut width).size_second().min(min).max(max);
            split
                .min_rest(480)
                .first(|ui| {
                    // A row that clips takes the width there is, whatever is in it: a column
                    // would grow with its content, push the basket out of the window, and
                    // tell what adapts to its width that there is room.
                    ui.row().fill().overflow_hidden().children(|ui| {
                        let width = ui.available_width();
                        let area = ui.column().w(width).h_fill().bg(theme::LIBRARY_BG);
                        area.children(|ui| {
                            let sizes = Sizes::of(ui);
                            let shown = self.player.shown;
                            library::header(ui, sizes.side, &text, shown, |ui, narrow| {
                                let failed = self.refresh_failed;
                                servers::server_hub(
                                    ui,
                                    &self.servers,
                                    failed,
                                    self.switching,
                                    narrow,
                                    &text,
                                    &mut hub,
                                );
                            });
                            self.grid = None;
                            ui.column().fill().min_h(0).children(|ui| {
                                if self.player.shown {
                                    let page = playing::Playing {
                                        player: &self.player,
                                        queue: &mut self.queue,
                                        radio: &mut self.radio,
                                        saves: &self.saves,
                                        browser: &mut self.browser,
                                        syncing,
                                        target,
                                        servers: &self.servers,
                                        text: &text,
                                        actions: &mut cx.actions,
                                    };
                                    return playing::playing(ui, page);
                                }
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
                                    return crate::screens::empty(
                                        ui,
                                        &cx.t("library.selectServerEmpty"),
                                    );
                                }
                                if !self.library.modes.is_empty() {
                                    library::tabs(ui, &self.library, &mut cx);
                                }
                                if let Some(playlist) = &mut self.curation {
                                    let actions = &mut cx.actions;
                                    let area = ui.column().fill().px(sizes.side).pt(8);
                                    return area.children(|ui| {
                                        curation::curation(ui, playlist, sizes, &text, actions);
                                    });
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
                                        self.grid =
                                            library::library(ui, &mut self.library, sizes, &mut cx);
                                    }
                                }
                            });
                            player::bar(ui, &mut self.player, &self.servers, &text, &mut hub);
                        });
                    });
                })
                .second(|ui| {
                    let panel = basket::Panel {
                        basket: cx.basket,
                        desk: &mut self.desk,
                        sync: &self.sync,
                        servers: &self.servers,
                        text: &text,
                        actions: &mut on_basket,
                    };
                    basket::basket(ui, panel, cx.images);
                });
        });
        let mut actions = cx.actions;
        actions.append(&mut hub);
        actions.append(&mut on_basket);
        // Until it is dragged, the basket keeps its share of the window.
        if width != declared {
            self.basket_width = Some(width);
        }
        actions
    }

    fn dialogs(&mut self, ui: &mut Ui<'_>, actions: &mut Vec<Action>) {
        let text = self.text.clone();
        let none_open = self.login.is_none()
            && self.edit.is_none()
            && self.removal.is_none()
            && self.to_playlist.is_none()
            && self.save_as.is_none()
            && self.setup.is_none()
            && self.manager.is_none()
            && self.scan.is_none()
            && self.filler.is_none()
            && self.curation.is_none()
            && self.sync.question().is_none()
            && self.repair.is_none()
            && self.browser.exports.question.is_none()
            && !self.clearing;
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
        match &mut self.save_as {
            Some(state) => {
                if playlists::save_dialog(ui, state, &text, actions) {
                    self.save_as = None;
                }
            }
            None => ui.close_dialog(playlists::SAVE_DIALOG),
        }
        if self.clearing {
            let items = self.basket.items().len();
            if basket::clear_dialog(ui, items, &text, actions) {
                self.clearing = false;
            }
        } else {
            ui.close_dialog(basket::CLEAR_DIALOG);
        }
        match &mut self.setup {
            Some(setup) => device::setup_dialog(ui, setup, &text, actions),
            None => ui.close_dialog(device::DIALOG),
        }
        match &self.scan {
            Some(scan) => device::scan_dialog(ui, scan, &text, actions),
            None => ui.close_dialog(device::SCAN_DIALOG),
        }
        match &mut self.filler {
            Some(filler) => autofill::filler(ui, filler, &text, actions),
            None => ui.close_dialog(autofill::DIALOG),
        }
        curation::dialogs(ui, self.curation.as_mut(), &text, actions);
        match self.sync.question() {
            Some(question) => sync::risk(ui, question, &text, actions),
            None => ui.close_dialog(sync::DIALOG),
        }
        match &mut self.repair {
            Some(repair) => repair::repair(ui, repair, &text, actions),
            None => ui.close_dialog(repair::DIALOG),
        }
        match &mut self.manager {
            Some(manager) => profiles::manager(ui, manager, &text, actions),
            None => ui.close_dialog(profiles::DIALOG),
        }
        snapshots::question(ui, &self.browser.exports, &text, actions);
        if let Some(guidance) = &self.guidance {
            tray::guidance(ui, guidance, &text, actions);
        }
        let checked = !(self.library.selection.is_empty() && self.tracks.selection.is_empty());
        // An open menu takes the key before this can.
        let saved = self.player.shown && self.browser.is_open();
        if none_open && saved && !self.player.outputs.open && ui.take_key(Key::Escape) {
            actions.push(Action::Player(Do::Keep(Keep::Live)));
        } else if none_open && checked && ui.take_key(Key::Escape) {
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
