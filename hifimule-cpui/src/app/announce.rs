//! What a screen reader is told without being asked. CPUI announces its toasts and nothing else,
//! so what the window says elsewhere becomes one too, for those who cannot see it change.

use super::HifiMule;
use crate::state::autofill::Preview;
use crate::state::sync::{Stage, Sync};
use crate::text::Strings;

/// The last words about each matter. They are told again only once they have changed.
#[derive(Default)]
pub struct Told {
    library: String,
    chosen: String,
    device: String,
    sync: String,
    playing: String,
    saving: String,
    preview: String,
    begun: bool,
}

impl HifiMule {
    /// What has changed since the last call, with the matter it is about.
    pub(super) fn news(&mut self) -> Vec<(&'static str, String)> {
        if !self.comfort.reader {
            // Once there is one, it is told how things stand.
            self.told = Told::default();
            return Vec::new();
        }
        let library = self.library_news();
        let chosen = self.chosen_news();
        let device = self.device_news();
        let sync = sync_news(&self.sync, &self.text);
        let playing = self.playing_news();
        let saving = self.saves.status(&self.text).unwrap_or_default();
        let shown = self.filler.as_ref().map(|filler| &filler.shown);
        // That it failed is told to everybody.
        let shown = shown.filter(|shown| **shown != Preview::Failed);
        let preview = shown.and_then(|shown| shown.told(&self.text));
        let preview = preview.unwrap_or_default();
        let told = &mut self.told;
        // The device and the sync found on opening were not waited for.
        let begun = std::mem::replace(&mut told.begun, !self.desk.is_loading());
        let mut news = Vec::new();
        for (matter, last, now, wanted) in [
            ("library", &mut told.library, library, true),
            ("chosen", &mut told.chosen, chosen, true),
            ("device", &mut told.device, device, begun),
            ("sync", &mut told.sync, sync, true),
            ("playing", &mut told.playing, playing, true),
            ("saving", &mut told.saving, saving, true),
            ("preview", &mut told.preview, preview, true),
        ] {
            if *last != now {
                last.clone_from(&now);
                if wanted && !now.is_empty() {
                    news.push((matter, now));
                }
            }
        }
        news
    }

    fn library_news(&self) -> String {
        if self.library.loading {
            return self.text.get("library.loading.pending");
        }
        if self.library.error.is_some() {
            return self.text.get("library.loading.failed");
        }
        if !self.library.loaded {
            return String::new();
        }
        match self.library.shown.items.len() {
            0 => self.text.get("library.loading.empty"),
            count => {
                let count = count.to_string();
                let key = "library.loading.complete";
                self.text.with(key, &[("count", &count)])
            }
        }
    }

    fn chosen_news(&self) -> String {
        let count = self.library.selection.len() + self.tracks.selection.len();
        if count == 0 {
            return String::new();
        }
        let key = "library.selection.count";
        self.text.with(key, &[("count", &count.to_string())])
    }

    fn playing_news(&self) -> String {
        let session = self.player.session();
        if session.is_none_or(|session| session.current.is_none()) {
            return String::new();
        }
        self.player.status(&self.text)
    }

    fn device_news(&self) -> String {
        let Some(device) = self.desk.devices.selected() else {
            return String::new();
        };
        let key = "destination.arrival_selected";
        self.text.with(key, &[("name", &device.name)])
    }
}

/// Not how far it is: that would never end.
fn sync_news(sync: &Sync, text: &Strings) -> String {
    if sync.is_lost() {
        return text.get("basket.sync.status_unavailable_help");
    }
    match &sync.stage {
        Stage::Idle => String::new(),
        Stage::Starting(_) => text.get("basket.sync.starting"),
        Stage::Running if sync.cancelling => text.get("basket.sync.cancelling"),
        Stage::Running => text.get("basket.sync.syncing_title"),
        Stage::Complete(summary) => {
            let title = if summary.warnings.is_empty() {
                "basket.sync.complete"
            } else {
                "basket.sync.complete_with_warnings"
            };
            let told = summary.told(text);
            let parts = [text.get(title)].into_iter().chain(told);
            sentences(parts.chain(summary.warnings.iter().cloned()))
        }
        Stage::Failed(messages) => {
            let parts = [text.get("basket.sync.failed")].into_iter();
            sentences(parts.chain(messages.iter().cloned()))
        }
    }
}

fn sentences(parts: impl Iterator<Item = String>) -> String {
    let parts: Vec<_> = parts
        .map(|part| part.trim_end_matches('.').to_owned())
        .collect();
    parts.join(". ")
}
