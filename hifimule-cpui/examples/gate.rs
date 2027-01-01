//! Scrolls the real window through the library of `fake_daemon` and prints what frames cost.
//!
//! `HIFIMULE_APP_DATA_DIR=<its folder> cargo run --release -p hifimule-cpui --example gate`

use std::sync::Arc;
use std::time::{Duration, Instant};

use cpui::{App, AppControl, Ui, Window};
use hifimule_cpui::app::{HifiMule, splash_options};
use hifimule_cpui::daemon::LocalDaemon;
use hifimule_cpui::mailbox::Mailbox;
use hifimule_cpui::shell::startup::StartupCoordinator;
use hifimule_cpui::text::Strings;

/// Logical pixels per second: about eight rows, a brisk continuous scroll.
const SPEED: f32 = 2500.0;
const RUN: Duration = Duration::from_secs(10);

struct Gate {
    app: HifiMule,
    began: Option<Instant>,
    last: Option<Instant>,
    frame: Option<Duration>,
    offset: f32,
    work: Vec<f32>,
    gaps: Vec<f32>,
}

impl App for Gate {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.app.ui(ui);
        let Some(grid) = self.app.grid().cloned() else {
            return;
        };
        if ui.window() == Window::MAIN {
            return;
        }
        ui.profile_frames(true);
        // A frame can build the interface more than once: count it when a new one was timed.
        let frame = ui.frame_times().last().map(|frame| frame.total);
        if frame.is_some() && frame == self.frame {
            ui.request_repaint();
            return;
        }
        self.frame = frame;
        let now = Instant::now();
        let began = *self.began.get_or_insert(now);
        if let Some(last) = self.last.replace(now) {
            let gap = (now - last).as_secs_f32();
            self.gaps.push(gap * 1000.0);
            self.offset += SPEED * gap;
            ui.set_scroll_offset(&grid, self.offset);
        }
        if let Some(frame) = frame {
            self.work.push(frame.as_secs_f32() * 1000.0);
        }
        if now - began < RUN {
            ui.request_repaint();
            return;
        }
        let (width, height) = ui.window_size();
        let scale = ui.window_monitor().map_or(1.0, |monitor| monitor.scale);
        println!("window {width} × {height}, scale {scale}");
        report("work per frame", &mut self.work);
        report("time between frames", &mut self.gaps);
        println!("scrolled {:.0} px", self.offset);
        println!("artwork kept: {} MB", self.app.artwork_bytes() >> 20);
        ui.quit();
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        self.app.update(app);
    }
}

fn report(what: &str, times: &mut [f32]) {
    times.sort_by(f32::total_cmp);
    let at = |share: f32| times[((times.len() - 1) as f32 * share) as usize];
    println!(
        "{what}: median {:.1} ms, 95% {:.1} ms, 99% {:.1} ms, worst {:.1} ms ({} frames)",
        at(0.5),
        at(0.95),
        at(0.99),
        at(1.0),
        times.len()
    );
}

fn main() {
    let folder = hifimule_lifecycle::resolve_app_data_dir().unwrap();
    assert!(
        std::env::var_os("HIFIMULE_APP_DATA_DIR").is_some(),
        "run it on the profile of `fake_daemon`"
    );
    let startup = StartupCoordinator::new(None, None);
    let daemon = Arc::new(LocalDaemon::new(startup, Some(folder)).unwrap());
    let gate = Gate {
        app: HifiMule::new(daemon, Mailbox::new(), Strings::system()),
        began: None,
        last: None,
        frame: None,
        offset: 0.0,
        work: Vec::new(),
        gaps: Vec::new(),
    };
    cpui::run(splash_options(&Strings::system()), gate).unwrap();
}
