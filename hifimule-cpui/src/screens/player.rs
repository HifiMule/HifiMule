//! The playback bar: what plays, the buttons that change it, and the choice of an output.

use std::time::{Duration, Instant};

use cpui::{Align, Color, IconName, Key, Place, Response, Side, Theme, Ui};

use super::{Action, rule, server_icon};
use crate::app::radio::Set;
use crate::app::snapshots::Keep;
use crate::state::feedback::Opinion;
use crate::state::library::Item;
use crate::state::player::{Player, Remedy, clock, describe_output};
use crate::state::queue::{Edit, Section};
use crate::state::servers::Servers;
use crate::state::session::Session;
use crate::text::Strings;
use crate::theme;

/// The clock of the bar goes on without the daemon between two of its answers.
const TICK: Duration = Duration::from_millis(250);
/// Below this the buttons go under the title.
const ONE_LINE: f32 = 620.0;

/// What the user asked for of what plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Do {
    Control(&'static str),
    /// In milliseconds.
    Seek(u64),
    /// The same while the handle is still held.
    Scrub(u64),
    PlaySomething,
    ShowOutputs(bool),
    ListOutputs,
    ResetOutput,
    ChooseOutput(String),
    ShowPlaying,
    ShowLibrary,
    Guide(bool),
    Refresh,
    Feel(Opinion),
    Play(Item),
    Preview(Item),
    Queue(Item),
    QueueSelection,
    Radio(Item),
    ShowSettings,
    Set(Set),
    Keep(Keep),
    RetryRadio,
    RetryQueue,
    TurnQueue(Section, bool),
    /// By its occurrence.
    EditQueue(String, Edit),
}

struct Bar<'a> {
    player: &'a mut Player,
    servers: &'a Servers,
    text: &'a Strings,
    actions: &'a mut Vec<Action>,
}

impl Bar<'_> {
    fn act(&mut self, act: Do) {
        self.actions.push(Action::Player(act));
    }

    fn t(&self, key: &str) -> String {
        self.text.get(key)
    }
}

pub fn bar(
    ui: &mut Ui<'_>,
    player: &mut Player,
    servers: &Servers,
    text: &Strings,
    actions: &mut Vec<Action>,
) {
    let mut bar = Bar {
        player,
        servers,
        text,
        actions,
    };
    let session = bar.player.session().cloned();
    let session = session.as_deref();
    let messages = messages(&bar, session);
    let guided = bar
        .player
        .guides(&messages.each_ref().map(|(told, _)| told.clone()));
    ui.column().w_fill().px(12).pt(8).pb(12).children(|ui| {
        let card = ui.column().w_fill().px(12).py(8).gap(8);
        let card = card.bg(theme::BAR_BG).rounded(8).border(1, theme::BORDER);
        card.children(|ui| {
            // With nothing playing there are four buttons only.
            let idle = session.is_none_or(|session| session.current.is_none());
            let wide = idle || ui.available_width() >= ONE_LINE;
            if wide {
                ui.row().w_fill().gap(12).items_center().children(|ui| {
                    ui.column()
                        .w_fill()
                        .children(|ui| what(ui, session, &mut bar));
                    buttons(ui, session, guided, &mut bar);
                });
            } else {
                what(ui, session, &mut bar);
                buttons(ui, session, guided, &mut bar);
            }
            if let Some(session) = session.filter(|session| session.current.is_some()) {
                timeline(ui, session, &mut bar);
            }
            if guided {
                rule(ui, theme::BORDER_SOFT);
                let list = ui.scroll().w_fill().max_h(128).gap(4);
                list.children(|ui| tell(ui, &messages, &mut bar));
            }
        });
    });
}

/// The label of the server something is from, and its icon.
pub fn source_of(id: &str, servers: &Servers, text: &Strings) -> (String, IconName) {
    let server = servers.list.iter().find(|server| server.owns(id));
    server.map_or_else(
        || {
            (
                text.get("playback.queue.source_unavailable"),
                IconName::Warning,
            )
        },
        |server| (server.label(text), server_icon(server.icon())),
    )
}

/// The source, title and artist.
fn what(ui: &mut Ui<'_>, session: Option<&Session>, bar: &mut Bar<'_>) {
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        if let Some(current) = session.and_then(|session| session.current.as_ref()) {
            let (label, icon) = source_of(&current.source.server_id, bar.servers, bar.text);
            let named = bar.text.with("playback.source", &[("source", &label)]);
            let icon = ui.icon(icon).size(16).text_color(theme::ACCENT);
            icon.tooltip(label).aria_label(named);
        }
        ui.column().w_fill().children(|ui| {
            ui.text(bar.player.title(bar.text))
                .font_semibold()
                .truncate();
            if let Some(artist) = bar.player.artist().filter(|artist| !artist.is_empty()) {
                let artist = ui.text(artist).text_size(12.8).truncate();
                artist.text_color(theme::INK_DIM);
            }
        });
    });
}

/// One button of the bar.
struct Press<'a> {
    label: &'a str,
    icon: IconName,
    /// What it says under the pointer, if that is not its label.
    help: Option<&'a str>,
    enabled: bool,
    lit: bool,
    /// Those that move what plays have an edge.
    edged: bool,
}

impl<'a> Press<'a> {
    fn new(label: &'a str, icon: IconName, enabled: bool) -> Press<'a> {
        Press {
            label,
            icon,
            help: None,
            enabled,
            lit: false,
            edged: false,
        }
    }

    fn edged(label: &'a str, icon: IconName, enabled: bool) -> Press<'a> {
        Press {
            edged: true,
            ..Press::new(label, icon, enabled)
        }
    }

    fn show(&self, ui: &mut Ui<'_>) -> Response {
        let look = Theme {
            control_height: 34.0,
            foreground: if self.lit { theme::ACCENT } else { theme::INK },
            ..ui.theme()
        };
        ui.with_theme(look, |ui| {
            let button = ui.button(self.label).icon(self.icon).icon_only();
            let button = if self.edged {
                button.outline()
            } else {
                button.ghost()
            };
            let button = button.tooltip(self.help.unwrap_or(self.label));
            button.disabled(!self.enabled).response()
        })
    }
}

fn buttons(ui: &mut Ui<'_>, session: Option<&Session>, guided: bool, bar: &mut Bar<'_>) {
    let ready = bar.player.is_ready();
    let fresh = bar.player.is_fresh();
    let current = session.filter(|session| session.current.is_some());
    ui.flow().gap(4).items_center().children(|ui| {
        if let Some(session) = current {
            let playback = &session.playback;
            let help = bar.t(bar.player.back_help());
            let label = bar.t("playback.back");
            let back = Press {
                help: Some(&help),
                ..Press::edged(&label, IconName::SkipBack, ready && playback.can_go_back)
            };
            if back.show(ui).clicked() {
                bar.act(Do::Control("back"));
            }
            primary(ui, session, bar);
            if session.preview.as_ref().is_some_and(|p| p.has_main_session) {
                let label = bar.t("playback.return_to_session");
                if Press::edged(&label, IconName::Undo, ready)
                    .show(ui)
                    .clicked()
                {
                    bar.act(Do::Control("returnToSession"));
                }
            }
            let label = bar.t("playback.stop");
            if Press::edged(&label, IconName::Stop, ready)
                .show(ui)
                .clicked()
            {
                bar.act(Do::Control("stop"));
            }
            let label = bar.t("playback.next");
            let next = Press::edged(&label, IconName::SkipForward, ready && playback.can_go_next);
            if next.show(ui).clicked() {
                bar.act(Do::Control("next"));
            }
            let failed = playback.error.as_ref();
            if playback.status == "error" && failed.is_some_and(|error| error.retryable) {
                let label = bar.t("playback.retry");
                if Press::edged(&label, IconName::RotateCcw, ready)
                    .show(ui)
                    .clicked()
                {
                    bar.act(Do::Control("retry"));
                }
            }
            opinions(ui, bar);
        }
        if current.is_none_or(|session| matches!(&*session.state, "paused" | "stopped" | "idle")) {
            let label = bar.t("playback.play_something");
            let help = bar.t("playback.play_something_help");
            let start = Press {
                help: Some(&help),
                ..Press::new(&label, IconName::Rss, fresh && !bar.player.start.busy)
            };
            if start.show(ui).clicked() {
                bar.act(Do::PlaySomething);
            }
        }
        output(ui, session, bar);
        let (key, icon, act) = if bar.player.shown {
            ("playback.browse_library", IconName::Layers, Do::ShowLibrary)
        } else {
            (
                "playback.show_playing",
                IconName::ListOrdered,
                Do::ShowPlaying,
            )
        };
        if Press::new(&bar.t(key), icon, true).show(ui).clicked() {
            bar.act(act);
        }
        let label = bar.t(if guided {
            "playback.guidance.hide"
        } else {
            "playback.guidance.show"
        });
        let guide = Press {
            lit: guided,
            ..Press::new(&label, IconName::Info, true)
        };
        if guide.show(ui).clicked() {
            bar.act(Do::Guide(!guided));
        }
        if bar.player.wants_refresh() {
            let label = bar.t("playback.refresh");
            if Press::new(&label, IconName::Refresh, true)
                .show(ui)
                .clicked()
            {
                bar.act(Do::Refresh);
            }
        }
    });
}

/// Pause or resume.
fn primary(ui: &mut Ui<'_>, session: &Session, bar: &mut Bar<'_>) {
    let playing = matches!(&*session.state, "playing" | "buffering");
    let lost = session.output.error.as_ref();
    let lost = lost.is_some_and(|error| error.code == "OUTPUT_LOST");
    let (label, icon, action) = if playing {
        (bar.t("playback.pause"), IconName::Pause, "pause")
    } else if let Some(output) = session.output.selected.as_ref().filter(|_| lost) {
        let values = [("name", &*output.display_name)];
        let label = bar.text.with("playback.resume_selected_output", &values);
        (label, IconName::Play, "resume")
    } else {
        (bar.t("playback.resume"), IconName::Play, "resume")
    };
    let enabled = bar.player.is_ready() && (playing || bar.player.resumes());
    let look = Theme {
        control_height: 34.0,
        ..ui.theme()
    };
    let clicked = ui.with_theme(look, |ui| {
        let button = ui.button(&label).icon(icon).icon_only().tooltip(&label);
        button.primary().disabled(!enabled).clicked()
    });
    if clicked {
        bar.act(Do::Control(action));
    }
}

fn opinions(ui: &mut Ui<'_>, bar: &mut Bar<'_>) {
    for (opinion, icon) in [
        (Opinion::Like, IconName::ThumbsUp),
        (Opinion::Dislike, IconName::ThumbsDown),
        (Opinion::Neutral, IconName::Ban),
    ] {
        let fresh = bar.player.is_fresh();
        let Some(mark) = bar.player.feedback.mark(opinion, fresh) else {
            continue;
        };
        let label = bar.t(&format!("playback.feedback.action_{}", opinion.wire()));
        // Clearing leaves nothing to show as chosen.
        let mut on = mark.on && opinion != Opinion::Neutral;
        let lit = Theme {
            control_height: 32.0,
            secondary: theme::ACCENT,
            muted: theme::HOVER,
            foreground: if on { theme::APP_BG } else { theme::INK },
            ..ui.theme()
        };
        let clicked = ui.with_theme(lit, |ui| {
            let toggle = ui.toggle(&mut on, &label).icon(icon).icon_only();
            let toggle = toggle.outline().tooltip(&label);
            toggle.disabled(!mark.enabled).clicked()
        });
        if clicked {
            bar.act(Do::Feel(opinion));
        }
    }
}

fn output(ui: &mut Ui<'_>, session: Option<&Session>, bar: &mut Bar<'_>) {
    let label = bar.t("playback.output.label");
    let open = bar.player.outputs.open;
    let button = Press {
        lit: open,
        ..Press::new(&label, IconName::VolumeHigh, true)
    };
    let button = button.show(ui);
    if button.clicked() {
        bar.act(Do::ShowOutputs(!open));
    }
    if !open {
        return;
    }
    // Under the panel, over everything else: a press beside the panel closes it.
    let ((), around) = ui.overlay(Place::Fill).children_with_response(|_| {});
    let place = Place::Anchored {
        anchor: button.rect(),
        side: Side::Top,
        align: Align::End,
    };
    let panel = ui.overlay_for(&button, place).w(420).p(12).gap(10);
    let panel = panel.bg(theme::SURFACE).rounded(8).shadow_lg();
    panel
        .border(1, theme::BORDER)
        .children(|ui| outputs(ui, session, &label, bar));
    if around.clicked() || ui.take_key(Key::Escape) {
        bar.act(Do::ShowOutputs(false));
    }
}

fn outputs(ui: &mut Ui<'_>, session: Option<&Session>, label: &str, bar: &mut Bar<'_>) {
    let route = session.map(|session| &session.output);
    let wanted = route.and_then(|route| route.pending.as_ref().or(route.selected.as_ref()));
    let mut list = bar.player.outputs.list.clone();
    // One that was unplugged is still the one chosen.
    if let Some(wanted) = wanted
        && !list
            .iter()
            .any(|output| output.output_id == wanted.output_id)
    {
        let mut gone = wanted.clone();
        gone.available = false;
        list.push(gone);
    }
    let mut options: Vec<(String, String)> = list
        .iter()
        .map(|output| (output.output_id.clone(), describe_output(output, bar.text)))
        .collect();
    let mut unavailable: Vec<String> = list
        .iter()
        .filter(|output| !output.available)
        .map(|output| output.output_id.clone())
        .collect();
    if wanted.is_none() {
        options.insert(0, (String::new(), bar.t("playback.output.choose")));
        unavailable.push(String::new());
    }
    ui.text(label).font_semibold();
    let mut chosen = wanted.map_or_else(String::new, |wanted| wanted.output_id.clone());
    let select = ui.select(&mut chosen, &options).w_fill();
    let select = select.disabled_options(&unavailable).aria_label(label);
    if select.disabled(!bar.player.is_ready()).changed() {
        bar.act(Do::ChooseOutput(chosen));
    }
    let error = route.and_then(|route| route.error.as_ref());
    ui.flow().gap(8).children(|ui| {
        let refresh = ui.button(bar.t("playback.output.refresh"));
        if refresh.small().outline().clicked() {
            bar.act(Do::ListOutputs);
        }
        if error.is_some_and(|error| error.code == "OUTPUT_CONFIG_INVALID") {
            let reset = ui.button(bar.t("playback.output.reset"));
            if reset.small().outline().clicked() {
                bar.act(Do::ResetOutput);
            }
        }
    });
    let mut status = match (error, route) {
        (Some(error), _) => bar.t(&format!("playback.error.{}", error.code)),
        (None, Some(route)) if !route.status.is_empty() => {
            bar.t(&format!("playback.output.{}", route.status))
        }
        _ => bar.t("playback.output.unselected"),
    };
    if let Some(active) = route.and_then(|route| route.active.as_ref()) {
        let values = [("name", &*active.display_name)];
        status = format!(
            "{status} {}",
            bar.text.with("playback.output.active_name", &values)
        );
    }
    if bar.player.outputs.reset {
        status = bar.t("playback.output.reset_choose");
    }
    ui.text(status).text_sm().text_color(theme::INK_DIM);
    let outputs = &bar.player.outputs;
    for error in outputs.refused.iter().chain(&outputs.error) {
        ui.text(error).text_sm().text_color(theme::AMBER);
    }
}

fn timeline(ui: &mut Ui<'_>, session: &Session, bar: &mut Bar<'_>) {
    let position = bar.player.position(Instant::now());
    if bar.player.advances() {
        ui.request_repaint_after(TICK);
    }
    let duration = session.playback.duration_ms.filter(|all| *all > 0);
    let all = duration.unwrap_or(1);
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        let small = |ui: &mut Ui<'_>, words: String| {
            ui.text(words).text_size(12.8).text_color(theme::INK_DIM);
        };
        small(ui, clock(position));
        let mut at = bar.player.seek.preview.unwrap_or(position).min(all);
        let value = match duration {
            Some(all) => {
                let values = [("elapsed", &*clock(at)), ("duration", &*clock(all))];
                bar.text.with("playback.seek.value", &values)
            }
            None => bar.t("playback.seek.unknown_duration"),
        };
        let slider = ui.slider(&mut at, 0..=all).step(1000).w_fill();
        let slider = slider.aria_label(bar.t("playback.seek.label"));
        let slider = slider.aria_value(value).disabled(!bar.player.seeks());
        let slider = slider.response();
        if slider.released() || slider.changed() && !slider.pressed() {
            bar.act(Do::Seek(at));
        } else if slider.changed() {
            bar.act(Do::Scrub(at));
        }
        small(
            ui,
            duration.map_or_else(|| bar.t("playback.seek.unknown_duration"), clock),
        );
    });
}

/// Everything there is to say, each with its color.
fn messages(bar: &Bar<'_>, session: Option<&Session>) -> [(Option<String>, Color); 6] {
    let (player, text) = (&bar.player, bar.text);
    let reports: Vec<String> = player
        .reports
        .iter()
        .map(|report| {
            let server = bar.servers.list.iter();
            let server = server.clone().find(|server| server.owns(&report.server_id));
            let source = server.map_or_else(
                || text.get("playback.reporting.source"),
                |server| server.label(text),
            );
            let occurrence = report.occurrence_id.chars().take(8).collect::<String>();
            let status = text.get(&format!("playback.reporting.{}", report.status));
            format!("{source} ({occurrence}): {status}")
        })
        .collect();
    let feedback = session.filter(|session| session.current.is_some());
    let feedback = feedback.map(|_| {
        let keys = player.feedback.status(player.is_fresh());
        let parts: Vec<String> = keys.iter().map(|key| text.get(key)).collect();
        parts.join(" ")
    });
    [
        (Some(player.status(text)), theme::INK_DIM),
        (player.start.told.map(|key| text.get(key)), theme::INK_DIM),
        (player.seek_status(text), theme::INK_DIM),
        (player.failure(text), theme::AMBER),
        (
            (!reports.is_empty()).then(|| reports.join("\n")),
            theme::INK_DIM,
        ),
        (feedback, theme::INK_DIM),
    ]
}

fn tell(ui: &mut Ui<'_>, messages: &[(Option<String>, Color)], bar: &mut Bar<'_>) {
    for (index, (told, color)) in messages.iter().enumerate() {
        let Some(told) = told.as_ref().filter(|told| !told.is_empty()) else {
            continue;
        };
        let remedy = bar.player.start.remedy.filter(|_| index == 1);
        let Some(remedy) = remedy else {
            ui.text(told).text_size(12.8).text_color(*color).w_fill();
            continue;
        };
        ui.flow().w_fill().gap(8).items_center().children(|ui| {
            // The button says it all where an output is to be chosen.
            let label = match remedy {
                Remedy::Output => bar.t("playback.output.choose"),
                Remedy::Settings => {
                    ui.text(told).text_size(12.8).text_color(*color);
                    bar.t("playback.selection.open_settings")
                }
            };
            if ui.button(label).small().link().clicked() {
                bar.act(match remedy {
                    Remedy::Output => Do::ShowOutputs(true),
                    Remedy::Settings => Do::ShowSettings,
                });
            }
        });
    }
}
