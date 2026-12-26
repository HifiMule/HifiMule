//! A daemon with a made-up library, and the harness around the real screens.
#![allow(dead_code)]

mod cover;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpui::{App, Ui};
use cpui_test::{Harness, Setup};
use hifimule_cpui::app::HifiMule;
use hifimule_cpui::client::RpcError;
use hifimule_cpui::daemon::Daemon;
use hifimule_cpui::mailbox::Mailbox;
use hifimule_cpui::text::Strings;
use hifimule_cpui::theme;
use hifimule_lifecycle::{LifecycleErrorCode, LifecycleState, LifecycleStatus};
use serde_json::{Value, json};

pub struct Fake {
    pub albums: usize,
    pub artists: usize,
    pub server: bool,
    pub startup: Mutex<Result<(), LifecycleErrorCode>>,
    pub offline: AtomicBool,
    pub calls: Mutex<Vec<(String, Value)>>,
    pub images: Mutex<Vec<String>>,
    pub basket: Value,
    pub started: AtomicBool,
}

impl Default for Fake {
    fn default() -> Fake {
        Fake {
            albums: 120,
            artists: 3,
            server: true,
            startup: Mutex::new(Ok(())),
            offline: AtomicBool::new(false),
            calls: Mutex::default(),
            images: Mutex::default(),
            basket: json!([]),
            started: AtomicBool::new(false),
        }
    }
}

impl Fake {
    fn page(&self, params: &Value, total: usize, entry: impl Fn(usize) -> Value) -> Vec<Value> {
        let start = params["startIndex"].as_u64().unwrap() as usize;
        let limit = params["limit"].as_u64().unwrap() as usize;
        (start..total.min(start + limit)).map(entry).collect()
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
        let call = (method.to_owned(), params.clone());
        self.calls.lock().unwrap().push(call);
        if self.offline.load(Ordering::Relaxed) {
            return Err(RpcError {
                code: json!(-1),
                message: "offline".into(),
                data: Value::Null,
            });
        }
        let total = |all: usize| if params["letter"].is_null() { all } else { 2 };
        Ok(match method {
            "get_daemon_state" => json!({ "selectedServerId": self.server.then_some("1") }),
            "manifest_get_basket" => json!({ "basketItems": self.basket }),
            "browse.listModes" => json!({ "modes": ["albums", "artists", "genres"] }),
            "browse.listAlbums" => {
                let total = total(self.albums);
                let albums = self.page(&params, total, |i| {
                    json!({
                        "id": format!("album{i}"), "serverId": "s", "name": format!("Album {i}"),
                        "artistId": "x", "artistName": format!("Artist {}", i % 17),
                        "year": 1960 + i % 60, "trackCount": 10, "coverArtId": format!("cover{i}"),
                    })
                });
                json!({ "albums": albums, "total": total })
            }
            "browse.listArtists" => {
                let total = total(self.artists);
                let artists = self.page(&params, total, |i| {
                    json!({
                        "id": format!("artist{i}"), "name": format!("Artist {i}"),
                        "albumCount": 4, "coverArtId": null,
                    })
                });
                json!({ "artists": artists, "total": total })
            }
            other => panic!("unexpected {other}"),
        })
    }

    fn image(&self, id: &str) -> Result<Vec<u8>, String> {
        self.images.lock().unwrap().push(id.to_owned());
        if id.starts_with("artist") {
            return Err("this library has no pictures of artists".into());
        }
        Ok(cover::cover(id))
    }

    fn report_ready(&self) {}

    fn acknowledge_activation(&self, _request: &str) {}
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
    let app = HifiMule::new(daemon.clone(), Mailbox::new(), Strings::new("en"));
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
        app.is_hub() && !app.library().loading && !app.library().items.is_empty()
    });
    harness
}
