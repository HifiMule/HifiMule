//! The application: its windows, its state, and the messages that change it.

mod act;
mod announce;
pub mod autofill;
pub mod curation;
pub mod desk;
mod draw;
pub mod player;
pub mod queue;
pub mod radio;
mod receive;
pub mod repair;
pub mod setup;
pub mod snapshots;
pub mod sync;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use cpui::{App, AppControl, Bitmap, Options, Response, Ui, Window};
use hifimule_lifecycle::LifecycleState;
use image::imageops::FilterType;
use serde_json::Value;

use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::images::{CACHE_BYTES, Images, decode_square};
use crate::mailbox::Mailbox;
use crate::screens::playlists::{SaveAs, ToPlaylist};
use crate::screens::servers::{Edit, Removal};
use crate::screens::splash::{self, Splash};
use crate::screens::tray::Guidance;
use crate::shell::comfort::Comfort;
use crate::shell::tray_support::TraySupport;
use crate::state::autofill::Filler;
use crate::state::basket::Basket;
use crate::state::capacity::Storage;
use crate::state::curation::Curation;
use crate::state::devices::{Devices, Folders};
use crate::state::estimate::Estimate;
use crate::state::library::{Item, Library, Page, Request};
use crate::state::login::{Login, Outcome};
use crate::state::manager::Manager;
use crate::state::player::Player;
use crate::state::podcasts::{self, Podcasts};
use crate::state::queue::Queue;
use crate::state::radio::Settings;
use crate::state::repair::Repair;
use crate::state::saves::{Kept, Saves};
use crate::state::scan::Scan;
use crate::state::servers::{Server, Servers};
use crate::state::setup::Setup;
use crate::state::shutdown::Shutdown;
use crate::state::snapshots::Browser;
use crate::state::sync::Sync;
use crate::state::tracks::{self, Tracks};
use crate::text::Strings;
use crate::theme;
use autofill::FillerNews;
use curation::CurationNews;
use desk::{Desk, Wrote};
use player::{Looks, PlayerNews};
use repair::RepairNews;
use setup::{ManagerNews, ScanNews, SetupNews};
use sync::SyncNews;

const TITLE: &str = "HifiMule Hub";
const IMAGE_WORKERS: usize = 6;

/// What the main window opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Main,
    /// Neither a server nor anything saved: sign in first.
    FirstLogin,
    /// Without a server, whether anything is saved could not be told.
    Unreadable,
}

pub enum Message {
    /// The daemon was found, started or given up on.
    StartupChanged,
    /// Its state arrived.
    Loaded(Result<Box<Start>, RpcError>),
    /// Its state arrived again, after a change of servers.
    Reloaded(u64, Result<(Servers, Entry), RpcError>),
    /// A change of servers was made, or failed.
    Changed(Change, Result<Value, RpcError>),
    Modes(u64, Result<Vec<String>, RpcError>),
    Page(Request, Result<Page, RpcError>),
    Tracks(tracks::Request, Result<Page, RpcError>),
    Podcasts(podcasts::Request, Result<podcasts::Answer, RpcError>),
    /// All of a show, to add it to the basket.
    Show(u64, String, Result<Option<Item>, RpcError>),
    Probed(u64, u64, Option<String>),
    Login(u64, Outcome),
    Playlists(u64, Result<Vec<(String, String)>, RpcError>),
    /// A playlist was made (true) or added to.
    PlaylistDone(u64, bool, Result<(), RpcError>),
    Devices(u64, Box<Devices>),
    /// The room on the device chosen, and its folders.
    Facts(u64, Option<Storage>, Option<Folders>),
    /// What a device holds, and what was kept of it here.
    Basket(String, Result<(Value, Option<Value>), RpcError>),
    BasketAgain(String),
    SaveDue,
    Saved(u64, Result<Value, RpcError>),
    Estimated(String, Result<Estimate, RpcError>),
    Measure,
    Wrote(Wrote, Result<Value, RpcError>),
    SavedAs(u64, Result<Value, RpcError>),
    Image(u64, String, Option<Bitmap>),
    Health(Result<Value, RpcError>),
    QuitRetried(Result<(), RpcError>),
    Tray(TraySupport),
    Comfort(Comfort),
    LinkFailed,
    Setup(u64, SetupNews),
    Manager(u64, ManagerNews),
    Scan(u64, ScanNews),
    Sync(u64, SyncNews),
    Repair(u64, RepairNews),
    Filler(u64, FillerNews),
    Curation(u64, CurationNews),
    Player(Box<PlayerNews>),
    /// What the window was opened for.
    OpenedFor(Option<&'static str>),
    /// A second launch asks for this one to come forward, and maybe for more than that.
    Activate(String, Option<&'static str>),
}

/// What the main window opens with.
pub struct Start {
    servers: Servers,
    entry: Entry,
    devices: Devices,
    /// What was asked to be saved before this window.
    kept: Kept,
}

/// A change of servers.
#[derive(Debug, Clone)]
pub enum Change {
    Select,
    Update,
    Remove(Box<Server>),
    Logout,
}

enum Phase {
    Connecting,
    Loading,
    Failed(String),
    Hub,
}

/// Something to say in passing.
struct Notice {
    text: String,
    failed: bool,
}

pub struct HifiMule {
    daemon: Arc<dyn Daemon>,
    mailbox: Mailbox<Message>,
    messages: Receiver<Message>,
    phase: Phase,
    started: bool,
    hub_opened: bool,
    ready_reported: bool,
    entry: Entry,
    servers: Servers,
    /// Counts the servers entered: an answer from an earlier one does not count.
    server_turn: u64,
    /// The library starts over when the servers are next known.
    reopen: bool,
    /// The daemon's health is being watched.
    watching: bool,
    /// Tells the watch that the window is still there.
    alive: Arc<()>,
    /// The last time the servers were asked for; an earlier answer does not count.
    reload: u64,
    refresh_failed: bool,
    /// The server chosen is being changed.
    switching: bool,
    edit: Option<Edit>,
    removal: Option<Removal>,
    login: Option<Login>,
    /// Which login an answer is for.
    login_turn: u64,
    /// When to look at the address typed, and the number of that look.
    probe: Option<(Instant, u64)>,
    library: Library,
    tracks: Tracks,
    podcasts: Podcasts,
    adding: HashSet<String>,
    to_playlist: Option<ToPlaylist>,
    playlist_turn: u64,
    basket: Basket,
    desk: Desk,
    clearing: bool,
    save_as: Option<SaveAs>,
    setup: Option<Setup>,
    /// Which opening of the dialog an answer is for; the same for the two below.
    setup_turn: u64,
    manager: Option<Manager>,
    manager_turn: u64,
    scan: Option<Scan>,
    scan_turn: u64,
    /// The playlist being changed, in place of the list of them.
    curation: Option<Curation>,
    curation_turn: u64,
    filler: Option<Filler>,
    /// Which opening of the dialog an answer is for.
    filler_turn: u64,
    /// The device it was opened for.
    filler_device: Option<String>,
    sync: Sync,
    /// The device the sync was asked for.
    sync_device: Option<String>,
    /// The selection its size was asked for.
    sync_key: String,
    repair: Option<Repair>,
    repair_turn: u64,
    repair_device: Option<String>,
    player: Player,
    looks: Looks,
    queue: Queue,
    radio: Settings,
    /// The settings of the radio are what the page is opened for.
    settings_wanted: bool,
    saves: Saves,
    browser: Browser,
    images: Images,
    shutdown: Option<Shutdown>,
    shutdown_reported: bool,
    /// The failed quit that was put aside to go on.
    dismissed_quit: Option<String>,
    guidance: Option<Guidance>,
    notices: Vec<Notice>,
    comfort: Comfort,
    /// When to ask for it again; none while an answer is on its way.
    comfort_due: Option<Instant>,
    told: announce::Told,
    /// Whether the window had the keyboard in the last frame.
    in_front: bool,
    /// Whether movement was turned off here, and not by who made the window.
    stilled: bool,
    text: Arc<Strings>,
    logo: Bitmap,
    basket_width: Option<f32>,
    /// The library grid of the last frame, to scroll it from outside.
    grid: Option<Response>,
    /// Requests to come forward that no window could answer yet.
    activations: Vec<String>,
    /// Asked for from the tray; shown once there is something to show them over.
    wanted: Option<&'static str>,
    /// The size of the main window, from the screen the splash is on.
    hub_size: (f32, f32),
}

fn hub_window() -> Window {
    Window::named("hub")
}

/// 1280 × 860 where it fits, less on a small screen, as the current UI does.
fn hub_size(work: (f32, f32)) -> (f32, f32) {
    let fit = |ideal: f32, min: f32, room: f32| ideal.min(room).max(min);
    (
        fit(1280.0, 900.0, work.0 * 0.92),
        fit(860.0, 640.0, work.1 * 0.90),
    )
}

/// Windows and Linux draw it from 16 to 48 pixels wide, and shrink a large one badly.
const ICON_SIDE: u32 = 64;

/// What the title bar and the taskbar show. Each window has to be given it.
fn window_icon() -> Option<Bitmap> {
    let drawn = image::load_from_memory(include_bytes!("../assets/icon.png")).ok()?;
    let icon = drawn.resize_exact(ICON_SIDE, ICON_SIDE, FilterType::Lanczos3);
    Bitmap::from_rgba(ICON_SIDE, ICON_SIDE, icon.into_rgba8().into_raw())
}

fn hub_options(text: &Strings, size: (f32, f32)) -> Options {
    let mut options = Options::new(TITLE)
        .size(size.0, size.1)
        .min_size(900, 640)
        .centered()
        .app_id("hifimule")
        .locale(text.locale());
    options.icon = window_icon();
    options
}

pub fn splash_options(text: &Strings) -> Options {
    let mut options = Options::new("HifiMule Starting...")
        .size(400, 500)
        .centered()
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .app_id("hifimule")
        .locale(text.locale())
        .theme(theme::theme())
        .fonts(theme::fonts());
    options.icon = window_icon();
    options
}

impl HifiMule {
    pub fn new(
        daemon: Arc<dyn Daemon>,
        (mailbox, messages): (Mailbox<Message>, Receiver<Message>),
        text: Strings,
    ) -> HifiMule {
        let images = Images::new(CACHE_BYTES);
        for _ in 0..IMAGE_WORKERS {
            let (queue, daemon, mailbox) = (images.queue(), daemon.clone(), mailbox.clone());
            std::thread::spawn(move || {
                while let Some((generation, id)) = queue.next() {
                    let bytes = daemon.image(&id).ok();
                    let bitmap = bytes.and_then(|bytes| decode_square(&bytes));
                    if !mailbox.send(Message::Image(generation, id, bitmap)) {
                        return;
                    }
                }
            });
        }
        let logo = Bitmap::from_png(include_bytes!("../assets/logo-splash.png"));
        let mut app = HifiMule {
            daemon,
            mailbox,
            messages,
            phase: Phase::Connecting,
            started: false,
            hub_opened: false,
            ready_reported: false,
            entry: Entry::Main,
            servers: Servers::default(),
            server_turn: 0,
            reopen: false,
            watching: false,
            alive: Arc::new(()),
            reload: 0,
            refresh_failed: false,
            switching: false,
            edit: None,
            removal: None,
            login: None,
            login_turn: 0,
            probe: None,
            library: Library::default(),
            tracks: Tracks::default(),
            podcasts: Podcasts::default(),
            adding: HashSet::new(),
            to_playlist: None,
            playlist_turn: 0,
            basket: Basket::default(),
            desk: Desk::default(),
            clearing: false,
            save_as: None,
            setup: None,
            setup_turn: 0,
            manager: None,
            manager_turn: 0,
            scan: None,
            scan_turn: 0,
            curation: None,
            curation_turn: 0,
            filler: None,
            filler_turn: 0,
            filler_device: None,
            sync: Sync::default(),
            sync_device: None,
            sync_key: String::new(),
            repair: None,
            repair_turn: 0,
            repair_device: None,
            player: Player::default(),
            looks: Looks::default(),
            queue: Queue::default(),
            radio: Settings::default(),
            settings_wanted: false,
            saves: Saves::default(),
            browser: Browser::default(),
            images,
            shutdown: None,
            shutdown_reported: false,
            dismissed_quit: None,
            guidance: None,
            notices: Vec::new(),
            comfort: Comfort::default(),
            comfort_due: Some(Instant::now()),
            told: announce::Told::default(),
            in_front: false,
            stilled: false,
            text: Arc::new(text),
            logo: logo.expect("the built-in logo is a valid PNG"),
            basket_width: None,
            grid: None,
            activations: Vec::new(),
            wanted: None,
            hub_size: hub_size((1440.0, 900.0)),
        };
        app.start_copies();
        app
    }

    pub fn is_hub(&self) -> bool {
        matches!(self.phase, Phase::Hub)
    }

    pub fn comfort(&self) -> Comfort {
        self.comfort
    }

    pub fn library(&self) -> &Library {
        &self.library
    }

    pub fn servers(&self) -> &Servers {
        &self.servers
    }

    pub fn tracks(&self) -> &Tracks {
        &self.tracks
    }

    pub fn podcasts(&self) -> &Podcasts {
        &self.podcasts
    }

    pub fn login(&self) -> Option<&Login> {
        self.login.as_ref()
    }

    pub fn shutdown(&self) -> Option<&Shutdown> {
        self.shutdown.as_ref()
    }

    pub fn basket(&self) -> &Basket {
        &self.basket
    }

    pub fn grid(&self) -> Option<&Response> {
        self.grid.as_ref()
    }

    pub fn artwork_bytes(&self) -> usize {
        self.images.bytes()
    }

    /// Runs `work` on its own thread and brings its message back.
    fn spawn(&self, work: impl FnOnce(&dyn Daemon) -> Message + Send + 'static) {
        let (daemon, mailbox) = (self.daemon.clone(), self.mailbox.clone());
        std::thread::spawn(move || mailbox.send(work(&*daemon)));
    }

    /// Looks for the daemon, unless startup already failed for another reason.
    pub fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        if self.daemon.status().state == LifecycleState::Failed {
            self.startup_changed();
        } else {
            self.connect();
        }
    }

    fn connect(&mut self) {
        self.phase = Phase::Connecting;
        let mailbox = self.mailbox.clone();
        self.daemon.start(Box::new(move || {
            mailbox.send(Message::StartupChanged);
        }));
    }

    fn startup_changed(&mut self) {
        let status = self.daemon.status();
        match status.state {
            LifecycleState::Ready => {
                self.phase = Phase::Loading;
                self.spawn(|daemon| Message::Loaded(receive::begin(daemon)));
            }
            LifecycleState::Starting => {}
            _ => {
                let code = status.error_code.map(|code| code.as_str().to_owned());
                self.fail(code.unwrap_or_default());
            }
        }
    }

    pub fn splash(&mut self, ui: &mut Ui<'_>) {
        if let Some(monitor) = ui.window_monitor() {
            self.hub_size = hub_size((monitor.work_area.w, monitor.work_area.h));
        }
        if self.shutdown.is_some() {
            return self.quitting(ui);
        }
        let state = match &self.phase {
            Phase::Connecting => Splash::Connecting,
            Phase::Loading | Phase::Hub => Splash::Ready,
            Phase::Failed(code) => Splash::Failed(code),
        };
        match splash::splash(ui, &state, &self.logo, &self.text) {
            Some(splash::Action::Retry) if self.daemon.retry_needs_restart() => {
                // Ownership of the UI is decided once, before any window: decide it again.
                if let Ok(program) = std::env::current_exe() {
                    let arguments = std::env::args_os().skip(1);
                    let _ = std::process::Command::new(program).args(arguments).spawn();
                }
                ui.quit();
            }
            Some(splash::Action::Retry) => self.connect(),
            Some(splash::Action::Close) => ui.quit(),
            None => {}
        }
    }
}

impl App for HifiMule {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if ui.window() == hub_window() {
            self.hub(ui);
        } else {
            self.splash(ui);
        }
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        self.mailbox.attach(app.waker());
        self.start();
        self.receive();
        if self.is_hub() && !self.hub_opened {
            self.hub_opened = true;
            app.open_window(hub_window(), hub_options(&self.text, self.hub_size));
            app.close_window(Window::MAIN);
            return;
        }
        let window = app.windows().first().copied();
        if let Some(window) = window {
            for request in self.activations.drain(..) {
                app.show_window(window);
                app.focus_window(window);
                let daemon = self.daemon.clone();
                std::thread::spawn(move || daemon.acknowledge_activation(&request));
            }
        } else {
            app.quit();
        }
    }
}

impl Drop for HifiMule {
    fn drop(&mut self) {
        self.close_desk();
        self.images.queue().close();
        self.daemon.close();
    }
}

#[cfg(test)]
mod tests {
    use super::{ICON_SIDE, hub_options, hub_size, splash_options};
    use crate::text::Strings;

    #[test]
    fn every_window_has_the_icon_at_a_size_a_title_bar_can_show() {
        let text = Strings::new("en");
        for options in [splash_options(&text), hub_options(&text, (1280.0, 860.0))] {
            let icon = options.icon.expect("no icon");
            assert_eq!(icon.size(), (ICON_SIDE, ICON_SIDE), "{}", options.title);
            let drawn = icon.rgba().chunks(4).filter(|pixel| pixel[3] > 0).count();
            assert!(drawn > 1000, "{drawn} pixels are drawn");
        }
    }

    #[test]
    fn the_window_fits_the_screen_but_never_the_other_way_round() {
        assert_eq!(hub_size((2560.0, 1400.0)), (1280.0, 860.0));
        assert_eq!(hub_size((1300.0, 800.0)), (1196.0, 720.0));
        assert_eq!(hub_size((800.0, 600.0)), (900.0, 640.0));
    }
}
