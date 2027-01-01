//! A daemon with a made-up library, and the harness around the real screens.
#![allow(dead_code)]

mod cover;
pub mod world;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpui::accesskit::Role;
use cpui::{App, Ui};
use cpui_test::{Element, Harness, Setup};
use hifimule_cpui::app::HifiMule;
use hifimule_cpui::client::RpcError;
use hifimule_cpui::daemon::Daemon;
use hifimule_cpui::mailbox::Mailbox;
use hifimule_cpui::shell::comfort::Comfort;
use hifimule_cpui::shell::tray_support::TraySupport;
use hifimule_cpui::text::Strings;
use hifimule_cpui::theme;
use hifimule_lifecycle::{LifecycleErrorCode, LifecycleState, LifecycleStatus};
use serde_json::{Value, json};
use world::World;

pub struct Fake {
    pub world: World,
    pub startup: Mutex<Result<(), LifecycleErrorCode>>,
    pub offline: AtomicBool,
    /// Answers given in place of the world's, by method.
    pub instead: Mutex<HashMap<&'static str, Result<Value, RpcError>>>,
    /// Methods that do not answer until they are taken out again.
    pub held: Mutex<HashSet<&'static str>>,
    pub calls: Mutex<Vec<(String, Value)>>,
    pub images: Mutex<Vec<String>>,
    /// Covers in place of the usual ones.
    pub pictures: Option<fn(&str) -> Vec<u8>>,
    pub links: Mutex<Vec<String>>,
    pub shutdowns: Mutex<Vec<String>>,
    pub tray: Mutex<TraySupport>,
    pub comfort: Mutex<Comfort>,
    pub started: AtomicBool,
    /// What the window was opened for.
    pub opened_for: Mutex<Option<&'static str>>,
    /// The file of the basket on this computer.
    pub kept: Mutex<Option<Value>>,
    /// The file of a request to save, and whether that file cannot be used.
    pub kept_save: Mutex<Option<Value>>,
    pub no_record: AtomicBool,
}

impl Default for Fake {
    fn default() -> Fake {
        Fake {
            world: World::default(),
            startup: Mutex::new(Ok(())),
            offline: AtomicBool::new(false),
            instead: Mutex::default(),
            held: Mutex::default(),
            calls: Mutex::default(),
            images: Mutex::default(),
            pictures: None,
            links: Mutex::default(),
            shutdowns: Mutex::default(),
            tray: Mutex::new(TraySupport::NotApplicable),
            comfort: Mutex::default(),
            started: AtomicBool::new(false),
            opened_for: Mutex::default(),
            kept: Mutex::default(),
            kept_save: Mutex::default(),
            no_record: AtomicBool::new(false),
        }
    }
}

pub fn rpc_error(code: i64) -> RpcError {
    RpcError {
        code: json!(code),
        message: format!("error {code}"),
        data: Value::Null,
    }
}

impl Fake {
    /// With these servers, by what they hold; the first is selected.
    pub fn with_servers(holds: &[&str]) -> Fake {
        let servers = holds.iter().enumerate();
        let servers = servers.map(|(i, holds)| world::server(&(i + 1).to_string(), holds));
        Fake {
            world: World {
                servers: Mutex::new(servers.collect()),
                selected: Mutex::new((!holds.is_empty()).then(|| "1".to_owned())),
                ..World::default()
            },
            ..Fake::default()
        }
    }

    pub fn answer_with(&self, method: &'static str, answer: Result<Value, RpcError>) {
        self.instead.lock().unwrap().insert(method, answer);
    }

    pub fn answer_normally(&self, method: &str) {
        self.instead.lock().unwrap().remove(method);
    }

    pub fn hold(&self, method: &'static str) {
        self.held.lock().unwrap().insert(method);
    }

    pub fn release(&self, method: &str) {
        self.held.lock().unwrap().remove(method);
    }

    /// The parameters of the last call.
    pub fn last(&self, method: &str) -> Value {
        let calls = self.calls.lock().unwrap();
        let call = calls.iter().rev().find(|(name, _)| name == method);
        call.unwrap_or_else(|| panic!("{method} was not called"))
            .1
            .clone()
    }

    pub fn asked(&self, image: &str) -> bool {
        self.images.lock().unwrap().iter().any(|id| id == image)
    }

    pub fn called(&self, method: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|(name, _)| name == method).count()
    }
}

impl Daemon for Fake {
    fn status(&self) -> LifecycleStatus {
        let error_code = self.startup.lock().unwrap().err();
        let state = match (self.started.load(Ordering::Relaxed), error_code) {
            (false, _) => LifecycleState::Starting,
            (true, None) => LifecycleState::Ready,
            (true, Some(_)) => LifecycleState::Failed,
        };
        LifecycleStatus {
            state,
            instance_id: None,
            pid: None,
            error_code,
        }
    }

    fn start(&self, changed: Box<dyn FnOnce() + Send>) {
        self.started.store(true, Ordering::Relaxed);
        changed();
    }

    fn retry_needs_restart(&self) -> bool {
        false
    }

    fn close(&self) {}

    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        // Asked once a second: it would hide what a test did.
        if method == "daemon.health" {
            let instead = self.instead.lock().unwrap().get(method).cloned();
            return instead.unwrap_or(Ok(json!({ "data": { "status": "ok", "shutdown": null } })));
        }
        // So is this, twice.
        if method != "playback.getSession" {
            let call = (method.to_owned(), params.clone());
            self.calls.lock().unwrap().push(call);
        }
        while self.held.lock().unwrap().contains(method) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.offline.load(Ordering::Relaxed) {
            return Err(rpc_error(-1));
        }
        if let Some(answer) = self.instead.lock().unwrap().get(method) {
            return answer.clone();
        }
        let answer = self.world.answer(method, &params);
        Ok(answer.unwrap_or_else(|| panic!("unexpected {method}")))
    }

    fn image(&self, id: &str) -> Result<Vec<u8>, String> {
        self.images.lock().unwrap().push(id.to_owned());
        if let Some(pictures) = self.pictures {
            return Ok(pictures(id));
        }
        if id.starts_with("artist") {
            return Err("this library has no pictures of artists".into());
        }
        Ok(cover::cover(id))
    }

    fn report_ready(&self) -> Option<&'static str> {
        *self.opened_for.lock().unwrap()
    }

    fn kept_basket(&self) -> Option<Value> {
        self.kept.lock().unwrap().clone()
    }

    fn keep_basket(&self, basket: &Value) {
        *self.kept.lock().unwrap() = Some(basket.clone());
    }

    fn kept_save(&self) -> Result<Option<Value>, String> {
        if self.no_record.load(Ordering::Relaxed) {
            return Err("the disk is gone".into());
        }
        Ok(self.kept_save.lock().unwrap().clone())
    }

    fn keep_save(&self, request: Option<&Value>) -> Result<(), String> {
        if self.no_record.load(Ordering::Relaxed) {
            return Err("the disk is gone".into());
        }
        *self.kept_save.lock().unwrap() = request.cloned();
        Ok(())
    }

    fn acknowledge_activation(&self, _request: &str) {}

    fn report_shutdown(&self, shutdown: &str) {
        self.shutdowns.lock().unwrap().push(shutdown.to_owned());
    }

    fn tray_support(&self) -> TraySupport {
        *self.tray.lock().unwrap()
    }

    fn comfort(&self) -> Comfort {
        *self.comfort.lock().unwrap()
    }

    fn open_link(&self, address: &str) -> bool {
        self.links.lock().unwrap().push(address.to_owned());
        !address.contains("extensions.gnome.org")
    }
}

/// The splash and the hub in one window, as they follow each other in two.
pub struct Screens(pub HifiMule);

impl App for Screens {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.0.is_hub() {
            self.0.hub(ui);
        } else {
            self.0.splash(ui);
        }
    }
}

pub fn setup(width: u32, height: u32) -> Setup {
    let mut theme = theme::theme();
    theme.motion = 0.0;
    Setup::new()
        .size(width, height)
        .theme(theme)
        .fonts(theme::fonts())
}

pub fn launch(daemon: &Arc<Fake>, setup: Setup) -> Harness<Screens> {
    launch_in(daemon, setup, "en")
}

pub fn launch_in(daemon: &Arc<Fake>, setup: Setup, language: &str) -> Harness<Screens> {
    let app = HifiMule::new(daemon.clone(), Mailbox::new(), Strings::new(language));
    let mut harness = Harness::with(setup, Screens(app));
    harness.app.0.start();
    harness
}

/// Applies messages until `done`; the workers run on their own threads.
pub fn wait(harness: &mut Harness<Screens>, what: &str, done: impl Fn(&HifiMule) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.app.0.receive();
        harness.frame();
        if done(&harness.app.0) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
    harness.frame();
}

pub fn open_library(daemon: &Arc<Fake>, setup: Setup) -> Harness<Screens> {
    let mut harness = launch(daemon, setup);
    wait(&mut harness, "the first page", |app| {
        app.is_hub()
            && !app.library().loading
            && !app.library().shown.items.is_empty()
            && !app.desk().is_loading()
    });
    harness
}

/// Waits until what the last click asked for is there.
pub fn idle(harness: &mut Harness<Screens>) {
    wait(harness, "the page", |app| {
        let panels = app.tracks();
        !app.library().loading
            && !app.podcasts().loading
            && ![&panels.artists, &panels.albums, &panels.tracks]
                .iter()
                .any(|panel| panel.loading)
    });
}

/// Opens the main window with nothing assumed about what is in it.
pub fn open(daemon: &Arc<Fake>, setup: Setup) -> Harness<Screens> {
    open_in(daemon, setup, "en")
}

pub fn open_in(daemon: &Arc<Fake>, setup: Setup, language: &str) -> Harness<Screens> {
    let mut harness = launch_in(daemon, setup, language);
    wait(&mut harness, "the main window", |app| {
        app.is_hub() && !app.library().loading && !app.desk().is_loading()
    });
    idle(&mut harness);
    harness
}

/// All elements of a role that have this name.
pub fn named(harness: &Harness<Screens>, role: Role, name: &str) -> Vec<Element> {
    let mut all = harness.all(role);
    all.retain(|element| element.name() == Some(name));
    all
}

/// Brings what is further down a form to the middle of the window.
pub fn scroll_to(harness: &mut Harness<Screens>, role: Role, name: &str) {
    let (x, y) = harness.get(role, name).center();
    let middle = harness.snapshot().height as f32 / 2.0;
    harness.scroll_at((x, middle), 0.0, y - middle);
    for _ in 0..60 {
        harness.frame();
    }
}

/// Whether these words are told anywhere, or are part of what is.
pub fn sees(harness: &Harness<Screens>, words: &str) -> bool {
    let roles = [
        Role::Label,
        Role::Heading,
        Role::Dialog,
        Role::Alert,
        Role::AlertDialog,
        Role::Status,
        Role::Button,
        Role::Switch,
        Role::Image,
    ];
    roles.iter().any(|role| {
        harness.all(*role).iter().any(|element| {
            let told = [element.name(), element.node.value()];
            told.iter().flatten().any(|told| told.contains(words))
        })
    })
}

/// Waits for these words.
pub fn sees_soon(harness: &mut Harness<Screens>, words: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !sees(harness, words) {
        assert!(Instant::now() < deadline, "never told: {words}");
        harness.app.0.receive();
        harness.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    // What is laid out by what was measured is at its place one frame later.
    harness.frame();
    harness.frame();
}
