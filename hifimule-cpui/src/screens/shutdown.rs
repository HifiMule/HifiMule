//! What the window shows while the daemon quits.

use cpui::Ui;

use super::Action;
use crate::state::shutdown::Shutdown;
use crate::text::Strings;
use crate::theme;

pub fn shutdown(ui: &mut Ui<'_>, quit: &Shutdown, text: &Strings, actions: &mut Vec<Action>) {
    ui.column()
        .fill()
        .center()
        .p(24)
        .bg(theme::APP_BG)
        .children(|ui| {
            let card = ui.column().max_w(560).w_fill().p(24).gap(16);
            let card = card.bg(theme::SURFACE).rounded(8).border(1, theme::BORDER);
            card.children(|ui| {
                ui.heading(text.get("lifecycle.quitting_waiting"));
                ui.text(quit.message(text));
                ui.flow().w_fill().gap(8).children(|ui| {
                    if quit.retry().is_some() {
                        let retry = ui.button(text.get(quit.retry_label())).primary();
                        if retry.loading(quit.busy).clicked() {
                            actions.push(Action::RetryQuit);
                        }
                    }
                    if quit.can_continue() {
                        let resume = ui.button(text.get("lifecycle.continue_running"));
                        if resume.outline().disabled(quit.busy).clicked() {
                            actions.push(Action::ContinueRunning);
                        }
                    }
                    if ui.button(text.get("lifecycle.refresh")).outline().clicked() {
                        actions.push(Action::RefreshQuit);
                    }
                    if ui.button(text.get("lifecycle.close")).outline().clicked() {
                        actions.push(Action::CloseWindow);
                    }
                });
            });
        });
}
