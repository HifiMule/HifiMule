//! What went wrong, where it did.

use std::fmt::Display;

use cpui::Ui;

use crate::shell::comfort;

/// Shows the message, and has a screen reader say it: CPUI announces toasts only.
pub fn failure(ui: &mut Ui<'_>, message: impl Display) {
    let message = message.to_string();
    let told = ui.local("told", String::new);
    if comfort::has_reader() && told != message {
        ui.toast(&message).key("failure").danger();
        ui.local_mut("told", String::new, |told| told.clone_from(&message));
    }
    ui.alert(message).danger();
}
