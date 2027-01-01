//! Signing in to a media server.

use std::fmt;
use std::net::Ipv4Addr;
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use super::servers::{default_icon, type_label};
use crate::daemon::Daemon;
use crate::text::{Strings, describe_error};

/// How long the address must be left alone before its server is looked at.
pub const PROBE_AFTER: Duration = Duration::from_millis(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Auto,
    Jellyfin,
    Subsonic,
    Audiobookshelf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// No server is known yet: the whole window is for this.
    First,
    Add,
    /// The saved login of a server has expired.
    Renew {
        id: String,
        server_type: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub choice_id: String,
    pub name: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Form,
    /// Which of the account's libraries to add.
    Choose {
        setup: String,
        libraries: Vec<Choice>,
        choice: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// With the id of the new server; none if it was known already.
    Connected(Option<String>),
    Choose(String, Vec<Choice>),
    Failed(String),
}

pub struct Login {
    pub purpose: Purpose,
    pub provider: Provider,
    pub url: String,
    pub username: String,
    pub password: String,
    pub name: String,
    pub icon: String,
    /// The icon was picked, not proposed.
    pub icon_edited: bool,
    pub detected: Option<String>,
    pub step: Step,
    pub busy: bool,
    pub error: Option<String>,
    proposed: String,
    probe: u64,
}

/// What a worker needs to sign in.
pub enum Submission {
    Renew {
        id: String,
        password: String,
    },
    Connect {
        provider: Provider,
        url: String,
        username: String,
        password: String,
        identity: Option<(String, String)>,
    },
    Commit {
        setup: String,
        choice: String,
        name: Option<String>,
        icon: Option<String>,
    },
}

// Both hold a password, which must reach no log.
impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut login = f.debug_struct("Login");
        login.field("purpose", &self.purpose);
        login.field("step", &self.step).finish_non_exhaustive()
    }
}

impl fmt::Debug for Submission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Submission")
    }
}

impl Provider {
    fn wire(self) -> &'static str {
        match self {
            Provider::Auto => "auto",
            Provider::Jellyfin => "jellyfin",
            Provider::Subsonic => "subsonic",
            Provider::Audiobookshelf => "audiobookshelf",
        }
    }
}

/// Whether a password sent there could be read on the way.
pub fn sends_cleartext(url: &str) -> bool {
    let Ok(url) = Url::parse(url.trim()) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let loopback = host.parse().is_ok_and(|host: Ipv4Addr| host.is_loopback());
    let loopback = loopback || host == "localhost" || host == "[::1]";
    url.scheme() == "http" && !loopback
}

impl Login {
    pub fn new(purpose: Purpose) -> Login {
        Login {
            purpose,
            provider: Provider::Auto,
            url: String::new(),
            username: String::new(),
            password: String::new(),
            name: String::new(),
            icon: default_icon("", None).to_owned(),
            icon_edited: false,
            detected: None,
            step: Step::Form,
            busy: false,
            error: None,
            proposed: String::new(),
            probe: 0,
        }
    }

    /// Only the password is asked: the account and its library are known.
    pub fn password_only(&self) -> bool {
        matches!(&self.purpose, Purpose::Renew { server_type, .. } if server_type == "audiobookshelf")
    }

    pub fn names_server(&self) -> bool {
        !matches!(self.purpose, Purpose::Renew { .. })
    }

    fn propose(&mut self, server_type: &str, text: &Strings) {
        if !self.names_server() {
            return;
        }
        let name = type_label(server_type, None, text);
        if self.name.trim().is_empty() || self.name == self.proposed {
            self.name.clone_from(&name);
        }
        self.proposed = name;
        if !self.icon_edited {
            self.icon = default_icon(server_type, None).to_owned();
        }
    }

    /// The address was edited. Returns the number of the look to take at it, if there is a need.
    pub fn url_changed(&mut self) -> Option<u64> {
        self.probe += 1;
        if self.provider != Provider::Auto {
            return None;
        }
        self.detected = None;
        self.url.trim().starts_with("http").then_some(self.probe)
    }

    pub fn provider_changed(&mut self, text: &Strings) {
        self.probe += 1;
        let chosen = self.provider != Provider::Auto;
        let server_type = self.provider.wire();
        self.detected = chosen.then(|| server_type.to_owned());
        self.propose(if chosen { server_type } else { "" }, text);
    }

    /// Whether the look numbered `probe` is still wanted.
    pub fn awaits(&self, probe: u64) -> bool {
        self.probe == probe && !self.busy && self.step == Step::Form
    }

    /// Takes the kind of server found; false if the address or the choice changed meanwhile.
    pub fn detected(&mut self, probe: u64, found: Option<String>, text: &Strings) -> bool {
        if !self.awaits(probe) {
            return false;
        }
        if let Some(server_type) = &found {
            self.propose(server_type, text);
        }
        self.detected = found;
        true
    }

    fn complete(&self) -> bool {
        let account = !self.url.trim().is_empty() && !self.username.trim().is_empty();
        !self.password.is_empty() && (account || self.password_only())
    }

    pub fn submit(&mut self) -> Option<Submission> {
        if self.busy || self.step != Step::Form || !self.complete() {
            return None;
        }
        self.busy = true;
        self.error = None;
        self.probe += 1;
        let password = self.password.clone();
        if let (true, Purpose::Renew { id, .. }) = (self.password_only(), &self.purpose) {
            let id = id.clone();
            return Some(Submission::Renew { id, password });
        }
        let name = self.name.trim();
        let named = self.names_server() && !name.is_empty();
        Some(Submission::Connect {
            provider: self.provider,
            url: self.url.trim().to_owned(),
            username: self.username.clone(),
            password,
            identity: named.then(|| (name.to_owned(), self.icon.clone())),
        })
    }

    /// Adds the library chosen, or says that one must be.
    pub fn commit(&mut self, text: &Strings) -> Option<Submission> {
        let Step::Choose {
            setup,
            libraries,
            choice,
        } = &self.step
        else {
            return None;
        };
        if self.busy {
            return None;
        }
        if !libraries.iter().any(|library| library.choice_id == *choice) {
            // Shown as the catalogue's text by the screen.
            self.error = Some(text.get("login.audiobookshelf.choice_required"));
            return None;
        }
        let name = Some(self.name.trim()).filter(|name| !name.is_empty() && *name != self.proposed);
        let submission = Submission::Commit {
            setup: setup.clone(),
            choice: choice.clone(),
            name: name.map(str::to_owned),
            icon: self.icon_edited.then(|| self.icon.clone()),
        };
        self.busy = true;
        self.error = None;
        Some(submission)
    }

    /// What the daemon keeps ready for this account until a library is chosen.
    pub fn pending_setup(&self) -> Option<&str> {
        match &self.step {
            Step::Choose { setup, .. } => Some(setup),
            Step::Form => None,
        }
    }

    /// Back to the form. Returns the setup to cancel.
    pub fn back(&mut self) -> Option<String> {
        let setup = self.pending_setup().map(str::to_owned);
        self.step = Step::Form;
        self.error = None;
        setup
    }

    /// Takes the answer, unless it is that the server is connected: then this is over.
    pub fn answer(&mut self, outcome: Outcome) {
        self.busy = false;
        match outcome {
            Outcome::Connected(_) => {}
            Outcome::Choose(setup, libraries) => {
                self.step = Step::Choose {
                    setup,
                    libraries,
                    choice: String::new(),
                };
            }
            Outcome::Failed(error) => {
                self.step = Step::Form;
                self.error = Some(error);
            }
        }
    }
}

fn choices(mut setup: Value) -> Vec<Choice> {
    let Value::Array(libraries) = setup["libraries"].take() else {
        return Vec::new();
    };
    let libraries = libraries.into_iter();
    let libraries = libraries.filter_map(|library| serde_json::from_value::<Choice>(library).ok());
    let usable = libraries.filter(|library| {
        let role = matches!(&*library.role, "audiobook" | "podcast");
        role && !library.choice_id.is_empty() && !library.name.trim().is_empty()
    });
    usable.collect()
}

/// Signs in. Takes as long as the server does: call it from a worker thread.
pub fn connect(daemon: &dyn Daemon, submission: Submission, text: &Strings) -> Outcome {
    let connected = |result: Value| Outcome::Connected(result["localId"].as_str().map(Into::into));
    let answer = match submission {
        Submission::Renew { id, password } => {
            let params = json!({ "id": id, "password": password });
            let answer = daemon.call("server.reauthenticate", params);
            answer.map(|_| Outcome::Connected(None))
        }
        Submission::Commit {
            setup,
            choice,
            name,
            icon,
        } => {
            let mut params = json!({ "setupId": setup, "choiceId": choice });
            for (field, value) in [("name", name), ("icon", icon)] {
                if let Some(value) = value {
                    params[field] = value.into();
                }
            }
            let answer = daemon.call("server.audiobookshelf.commit", params);
            answer.map(connected)
        }
        Submission::Connect {
            provider,
            url,
            username,
            password,
            identity,
        } => {
            let mut audiobookshelf = provider == Provider::Audiobookshelf;
            if provider == Provider::Auto {
                match daemon.call("server.probe", json!({ "url": url })) {
                    Ok(found) => audiobookshelf = found["serverType"] == "audiobookshelf",
                    Err(error) => return Outcome::Failed(describe_error(&error, text)),
                }
            }
            if audiobookshelf {
                let username = username.trim();
                let params = json!({ "url": url, "username": username, "password": password });
                let answer = daemon.call("server.audiobookshelf.discover", params);
                answer.map(|setup| {
                    let id = setup["setupId"].as_str().unwrap_or_default().to_owned();
                    Outcome::Choose(id, choices(setup))
                })
            } else {
                let mut params = json!({
                    "url": url, "serverType": provider.wire(),
                    "username": username, "password": password,
                });
                if let Some((name, icon)) = identity {
                    params["name"] = name.into();
                    params["icon"] = icon.into();
                }
                daemon.call("server.connect", params).map(connected)
            }
        }
    };
    answer.unwrap_or_else(|error| Outcome::Failed(describe_error(&error, text)))
}
