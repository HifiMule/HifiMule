//! The screens. Each draws state and says what the user asked for.

pub mod basket;
pub mod library;
pub mod login;
pub mod playlists;
pub mod podcasts;
pub mod servers;
pub mod shutdown;
pub mod splash;
pub mod tracks;
pub mod tray;

use cpui::{Color, IconName, Theme, Ui};

use crate::images::Images;
use crate::state::basket::Basket;
use crate::state::library::{Item, Mode, View};
use crate::state::tracks::Part;
use crate::text::Strings;
use crate::theme;

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Open(Mode),
    Filter(char),
    Search,
    ClearSearch,
    Enter(Item),
    Home,
    Crumb(usize),
    LoadMore,
    Retry,
    View(View),
    ToggleBasket(Item),
    Check(usize),
    CheckTo(usize),
    ClearSelection,
    AddSelection,
    /// Items to add to a playlist, by id, and the name to propose for a new one.
    ToPlaylist(Vec<String>, String),
    SelectionToPlaylist,
    PickArtist(Option<String>),
    PickAlbum(Option<String>),
    PanelLetter(Part, char),
    PanelMore(Part),
    PanelRetry(Part),
    SearchPodcasts,
    ClearPodcastSearch,
    OpenShow(String),
    CloseShow,
    MoreShows,
    MoreEpisodes,
    MoreRecent,
    RetryPodcasts,
    Unfold(String),
    Link(String),
    SelectServer(String),
    AddServer,
    EditServer(String),
    SaveServer,
    RemoveServer(String),
    ConfirmRemoval,
    Logout,
    RefreshServers,
    LoginUrl,
    LoginProvider,
    LoginSubmit,
    LoginCommit,
    LoginBack,
    CloseLogin,
    PickPlaylist(String),
    CreatePlaylist,
    RetryQuit,
    ContinueRunning,
    RefreshQuit,
    CloseWindow,
    CheckTray,
    HideTray,
}

/// What every screen needs beside its own state.
pub struct Cx<'a> {
    pub basket: &'a Basket,
    pub images: &'a mut Images,
    pub text: &'a Strings,
    pub writes_playlists: bool,
    /// Items being looked up before they go into the basket.
    pub adding: &'a std::collections::HashSet<String>,
    pub actions: Vec<Action>,
}

impl Cx<'_> {
    pub fn t(&self, key: &str) -> String {
        self.text.get(key)
    }

    pub fn act(&mut self, action: Action) {
        self.actions.push(action);
    }
}

pub fn rule(ui: &mut Ui<'_>, color: Color) {
    ui.row().w_fill().h(1).bg(color).children(|_| {});
}

pub fn empty(ui: &mut Ui<'_>, message: &str) {
    notice(ui, IconName::Inbox, message, None);
}

/// A message in the middle of a panel, with a button if there is something to do about it.
pub fn notice(ui: &mut Ui<'_>, icon: IconName, message: &str, button: Option<&str>) -> bool {
    let area = ui.column().fill().center().p(32).gap(12);
    area.children(|ui| {
        ui.icon(icon)
            .size(40)
            .text_color(theme::INK_DIM.alpha(0.55));
        ui.text(message).text_color(theme::INK_DIM);
        button.is_some_and(|label| ui.button(label).outline().clicked())
    })
}

fn waiting(ui: &mut Ui<'_>, label: &str) {
    ui.column().fill().center().children(|ui| {
        ui.spinner().size(48).aria_label(label);
    });
}

/// Shows a dialog for as long as this is called. Returns true when the user closes it, which they
/// cannot while it is `busy`: then it is shown again.
fn dialog(
    ui: &mut Ui<'_>,
    key: &str,
    title: &str,
    busy: bool,
    content: impl FnOnce(&mut Ui<'_>),
) -> bool {
    if !ui.is_dialog_open(key) {
        ui.open_dialog(key);
    }
    ui.dialog(key).title(title).children(content);
    let dismissed = ui.dialog_dismissed(key);
    if dismissed && busy {
        ui.open_dialog(key);
    }
    dismissed && !busy
}

/// The icon of a server, by the name the current UI saves.
pub fn server_icon(name: &str) -> IconName {
    match name {
        "server" => IconName::Server,
        "music-note-list" => IconName::ListOrdered,
        "music-note-beamed" => IconName::MusicNote,
        "headphones" => IconName::Headphones,
        "collection-play" => IconName::PlaySquare,
        "disc" => IconName::Music,
        "broadcast-pin" => IconName::Rss,
        "book" => IconName::Bookmark,
        _ => IconName::HardDrive,
    }
}

/// Which server icon is picked.
fn icon_picker(ui: &mut Ui<'_>, picked: &mut String) -> bool {
    let mut changed = false;
    ui.flow().w_fill().gap(6).children(|ui| {
        for name in crate::state::servers::ICONS {
            let mut on = picked == name;
            let ring = theme::PRIMARY.alpha(if on { 1.0 } else { 0.0 });
            let lit = Theme {
                secondary: theme::ACCENT.alpha(0.18),
                ..ui.theme()
            };
            let clicked = ui.with_theme(lit, |ui| {
                ui.row().rounded(6).border(2, ring).children(|ui| {
                    let toggle = ui.toggle(&mut on, name).icon(server_icon(name));
                    toggle.icon_only().tooltip(name).outline().clicked()
                })
            });
            if clicked {
                name.clone_into(picked);
                changed = true;
            }
        }
    });
    changed
}
