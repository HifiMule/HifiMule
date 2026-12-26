//! The application: its windows, its state, and the messages that change it.

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use cpui::{App, AppControl, Bitmap, Gradient, Options, Response, Ui, Window};
use hifimule_lifecycle::LifecycleState;
use serde_json::{Value, json};

use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::images::{CACHE_BYTES, Images, decode_square};
use crate::mailbox::Mailbox;
use crate::screens::library::Action;
use crate::screens::splash::{self, Splash};
use crate::screens::{basket, library};
use crate::state::basket::Basket;
use crate::state::library::{Library, Page, Request};
use crate::text::Strings;
use crate::theme;

const TITLE: &str = "HifiMule Hub";
const IMAGE_WORKERS: usize = 6;

pub enum Message {
    /// The daemon was found, started or given up on.
    StartupChanged,
    /// Its state arrived; true when a server is selected.
    Loaded(Result<bool, RpcError>),
    Modes(u64, Result<Vec<String>, String>),
    Page(Request, Result<Page, String>),
    Basket(Result<Value, String>),
    Image(u64, String, Option<Bitmap>),
    /// A second launch asks for this one to come forward.
    Activate(String),
}

enum Phase {
    Connecting,
    Loading,
    Failed(String),
    Hub,
}

pub struct HifiMule {
    daemon: Arc<dyn Daemon>,
    mailbox: Mailbox<Message>,
    messages: Receiver<Message>,
    phase: Phase,
    started: bool,
    hub_opened: bool,
    ready_reported: bool,
    server_selected: bool,
    library: Library,
    basket: Basket,
    images: Images,
    text: Strings,
    logo: Bitmap,
    basket_width: Option<f32>,
    /// The library grid of the last frame, to scroll it from outside.
    grid: Option<Response>,
    /// Requests to come forward that no window could answer yet.
    activations: Vec<String>,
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

pub fn splash_options() -> Options {
    let icon = Bitmap::from_png(include_bytes!("../assets/icon.png")).ok();
    let mut options = Options::new("HifiMule Starting...")
        .size(400, 500)
        .centered()
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .app_id("hifimule")
        .theme(theme::theme())
        .fonts(theme::fonts());
    options.icon = icon;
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
        HifiMule {
            daemon,
            mailbox,
            messages,
            phase: Phase::Connecting,
            started: false,
            hub_opened: false,
            ready_reported: false,
            server_selected: false,
            library: Library::default(),
            basket: Basket::default(),
            images,
            text,
            logo: logo.expect("the built-in logo is a valid PNG"),
            basket_width: None,
            grid: None,
            activations: Vec::new(),
            hub_size: hub_size((1440.0, 900.0)),
        }
    }

    pub fn is_hub(&self) -> bool {
        matches!(self.phase, Phase::Hub)
    }

    pub fn library(&self) -> &Library {
        &self.library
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
                self.spawn(|daemon| Message::Loaded(load(daemon)));
            }
            LifecycleState::Starting => {}
            _ => {
                let code = status.error_code.map(|code| code.as_str().to_owned());
                self.phase = Phase::Failed(code.unwrap_or_default());
            }
        }
    }

    /// Applies everything the workers sent since the last call.
    pub fn receive(&mut self) {
        while let Ok(message) = self.messages.try_recv() {
            match message {
                Message::StartupChanged => self.startup_changed(),
                Message::Loaded(Ok(selected)) => self.open_hub(selected),
                Message::Loaded(Err(error)) => {
                    let code = error.code.as_str().unwrap_or("STATE_LOAD_TIMEOUT");
                    self.phase = Phase::Failed(code.to_owned());
                }
                Message::Modes(generation, answer) => {
                    if self.library.is_current(generation) {
                        self.library.loading = false;
                        match answer {
                            Ok(modes) => {
                                let first = self.library.set_modes(modes);
                                self.fetch(first);
                            }
                            Err(error) => self.library.error = Some(error),
                        }
                    }
                }
                Message::Page(request, answer) => {
                    self.library.apply(&request, answer);
                }
                Message::Basket(answer) => {
                    if let Err(error) = answer.and_then(|items| self.basket.hydrate(items)) {
                        crate::shell::log::ui_log(&format!("Could not read the basket: {error}"));
                    }
                }
                Message::Image(generation, id, bitmap) => {
                    self.images.insert(generation, &id, bitmap);
                }
                Message::Activate(request) => self.activations.push(request),
            }
        }
    }

    fn open_hub(&mut self, server_selected: bool) {
        self.phase = Phase::Hub;
        self.server_selected = server_selected;
        self.images.clear();
        self.library.reset();
        if server_selected {
            self.load_modes();
        }
        self.spawn(|daemon| {
            let answer = daemon.call("manifest_get_basket", json!({}));
            Message::Basket(match answer {
                Ok(mut result) => Ok(result["basketItems"].take()),
                Err(error) => Err(error.message),
            })
        });
    }

    fn load_modes(&mut self) {
        let generation = self.library.reset();
        self.library.loading = true;
        self.spawn(move |daemon| {
            let answer = daemon.call("browse.listModes", json!({}));
            let modes = answer
                .map_err(|error| error.message)
                .and_then(|mut result| {
                    serde_json::from_value(result["modes"].take()).map_err(|e| e.to_string())
                });
            Message::Modes(generation, modes)
        });
    }

    fn fetch(&mut self, request: Option<Request>) {
        let Some(request) = request else { return };
        self.spawn(move |daemon| {
            let answer = daemon.call(request.method(), request.params());
            let page = answer
                .map_err(|error| error.message)
                .and_then(|result| request.parse(result));
            Message::Page(request, page)
        });
    }

    pub fn splash(&mut self, ui: &mut Ui<'_>) {
        if let Some(monitor) = ui.window_monitor() {
            self.hub_size = hub_size((monitor.work_area.w, monitor.work_area.h));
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

    pub fn hub(&mut self, ui: &mut Ui<'_>) {
        if !self.ready_reported {
            self.ready_reported = true;
            let daemon = self.daemon.clone();
            std::thread::spawn(move || daemon.report_ready());
        }
        let window = ui.window_size().0;
        let (min, max) = if window <= 980.0 {
            (300.0, 360.0)
        } else {
            (330.0, 440.0)
        };
        let mut width = self.basket_width.unwrap_or(window * 0.32).clamp(min, max);
        let declared = width;
        let mut action = None;
        let mut removed = None;
        let background = Gradient::linear(45.0, theme::APP_BG_START, theme::APP_BG_END);
        let background = background.via(theme::APP_BG).via_at(0.58);
        ui.row().fill().bg_gradient(background).children(|ui| {
            let split = ui.resizable(&mut width).size_second().min(min).max(max);
            split
                .min_rest(480)
                .first(|ui| {
                    (action, self.grid) = library::library(
                        ui,
                        &self.library,
                        self.server_selected,
                        &self.basket,
                        &mut self.images,
                        &self.text,
                    );
                })
                .second(|ui| {
                    removed = basket::basket(ui, &self.basket, &mut self.images, &self.text);
                });
        });
        // Until it is dragged, the basket keeps its share of the window.
        if width != declared {
            self.basket_width = Some(width);
        }
        if let Some(id) = removed {
            self.basket.remove(&id);
            ui.request_repaint();
        }
        if let Some(action) = action {
            self.act(action);
            ui.request_repaint();
        }
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Open(mode, letter) => {
                let request = self.library.open(mode, letter);
                self.fetch(Some(request));
            }
            Action::LoadMore => {
                let request = self.library.load_more();
                self.fetch(request);
            }
            Action::Retry if self.library.mode.is_none() => self.load_modes(),
            Action::Retry => {
                let request = self.library.retry();
                self.fetch(request);
            }
            Action::Toggle(item) => self.basket.toggle(&item),
        }
    }
}

/// Asks the daemon for its state. True if a server is selected.
fn load(daemon: &dyn Daemon) -> Result<bool, RpcError> {
    let state = daemon.call("get_daemon_state", json!({ "includeManifest": false }))?;
    Ok(state["selectedServerId"].is_string())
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
            let options = Options::new(TITLE)
                .size(self.hub_size.0, self.hub_size.1)
                .min_size(900, 640)
                .centered()
                .app_id("hifimule");
            app.open_window(hub_window(), options);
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
        self.images.queue().close();
        self.daemon.close();
    }
}

#[cfg(test)]
mod tests {
    use super::hub_size;

    #[test]
    fn the_window_fits_the_screen_but_never_the_other_way_round() {
        assert_eq!(hub_size((2560.0, 1400.0)), (1280.0, 860.0));
        assert_eq!(hub_size((1300.0, 800.0)), (1196.0, 720.0));
        assert_eq!(hub_size((800.0, 600.0)), (900.0, 640.0));
    }
}
