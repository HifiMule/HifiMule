//! Setting up a device, and changing the settings of one: both fill in the same form.

use serde_json::{Value, json};

use super::devices::{Current, Device, Mode, Rockbox};
use super::profiles::{self, PASSTHROUGH, Profile, THUMBNAIL};
use crate::text::Strings;

/// The icons a device can have, by the name it is saved under, and what each is called.
pub const ICONS: [(&str, &str); 6] = [
    ("usb-drive", "basket.icon.usb_drive"),
    ("phone-fill", "basket.icon.phone"),
    ("watch", "basket.icon.watch"),
    ("sd-card", "basket.icon.sd_card"),
    ("headphones", "basket.icon.headphones"),
    ("music-note-list", "basket.icon.music_player"),
];

/// The daemon's profile for iPods with Apple's own firmware.
const IPOD: &str = "apple-ipod";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// A device that has no settings yet.
    New { pending: String, revision: String },
    Change {
        device: String,
        path: String,
        /// Storage no database of Rockbox can be kept on.
        over_mtp: bool,
        /// Its files can be declared to be the originals.
        can_keep: bool,
        /// It did not play its part on this computer yet: that has to be allowed.
        stranger: bool,
    },
}

/// What a profile can propose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proposal {
    pub music: String,
    pub audiobooks: String,
    pub podcasts: String,
    pub playlists: String,
    pub artwork: bool,
    /// The maximum size of thumbnails.
    pub artwork_size: u32,
    pub rockbox: Rockbox,
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Form {
    pub purpose: Purpose,
    pub name: String,
    pub icon: String,
    /// Id of the profile picked.
    pub profile: String,
    pub values: Proposal,
    /// The values as they were filled in: what differs was changed by hand, and stays.
    filled: Proposal,
    pub reconcile: bool,
    /// Plays on the device may be reported from this computer.
    pub scrobble: bool,
    /// The files on the device were confirmed to be the originals.
    pub originals: bool,
    pub rockbox_open: bool,
    /// An iPod: it can be used with Apple's own firmware.
    pub apple: bool,
    /// The profile for iPods was picked because of the mode.
    ipod_profile: bool,
    pub profiles: Vec<Profile>,
}

impl Form {
    /// For a new device, with what the plain profile proposes.
    pub fn new(
        (pending, revision): (String, String),
        name: String,
        apple: bool,
        profiles: Vec<Profile>,
    ) -> Form {
        let mut form = Form {
            purpose: Purpose::New { pending, revision },
            name,
            icon: ICONS[0].0.into(),
            profile: PASSTHROUGH.into(),
            values: Proposal::default(),
            filled: Proposal::default(),
            reconcile: false,
            scrobble: false,
            originals: false,
            rockbox_open: false,
            apple,
            ipod_profile: false,
            profiles,
        };
        form.choose(PASSTHROUGH.into());
        form
    }

    /// With the settings of a device that has some.
    pub fn of(device: &Device, current: Option<&Current>, profiles: Vec<Profile>) -> Form {
        let current = current.filter(|current| current.device_id == device.device_id);
        let id = device.transcoding_profile_id.as_deref();
        let id = id.or(current.and_then(|current| current.transcoding_profile_id.as_deref()));
        let id = id.unwrap_or(PASSTHROUGH);
        let profile = profiles::find(&profiles, id).map_or(id, |profile| &profile.id);
        let profile = profile.to_owned();
        let folder = |path: &Option<String>| path.clone().unwrap_or_default();
        let values = Proposal {
            music: device.managed_paths.first().cloned().unwrap_or_default(),
            audiobooks: folder(&device.audiobook_path),
            podcasts: folder(&device.podcast_path),
            playlists: folder(&device.playlist_path),
            artwork: device
                .folder_artwork
                .as_ref()
                .is_some_and(|artwork| artwork.enabled),
            artwork_size: device
                .folder_artwork
                .as_ref()
                .and_then(|artwork| artwork.max_size)
                .unwrap_or(THUMBNAIL),
            rockbox: device.rockbox.clone().unwrap_or_default(),
            mode: device.mode,
        };
        let over_mtp = device.device_class == "mtp";
        let dirty = current.is_some_and(|current| current.transcoding_profile_dirty);
        Form {
            purpose: Purpose::Change {
                device: device.device_id.clone(),
                path: device.path.clone(),
                over_mtp,
                can_keep: device.device_class == "msc" && profile == PASSTHROUGH && dirty,
                stranger: current.is_some_and(|current| current.registered_on_host == Some(false)),
            },
            name: if device.name.is_empty() {
                device.device_id.clone()
            } else {
                device.name.clone()
            },
            icon: device.icon.clone().unwrap_or_else(|| ICONS[0].0.into()),
            profile,
            filled: values.clone(),
            values,
            reconcile: device.reconcile_before_sync,
            scrobble: false,
            originals: false,
            rockbox_open: false,
            apple: device.is_apple_device,
            ipod_profile: false,
            profiles,
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self.purpose, Purpose::New { .. })
    }

    pub fn description(&self) -> &str {
        let profile = profiles::find(&self.profiles, &self.profile);
        profile.map_or("", |profile| &profile.description)
    }

    /// Whether the files can be declared to be the originals, with the profile picked.
    pub fn can_keep(&self) -> bool {
        let can = matches!(self.purpose, Purpose::Change { can_keep: true, .. });
        can && self.profile == PASSTHROUGH
    }

    /// Picks a profile, and takes what it proposes where nothing was changed by hand.
    pub fn choose(&mut self, id: String) {
        self.profile = id;
        self.originals = false;
        self.ipod_profile = false;
        let Some(profile) = profiles::find(&self.profiles, &self.profile) else {
            return;
        };
        let new = matches!(self.purpose, Purpose::New { .. });
        let folders = &profile.folders;
        for (value, filled, proposed) in [
            (
                &mut self.values.music,
                &mut self.filled.music,
                &folders.music,
            ),
            (
                &mut self.values.audiobooks,
                &mut self.filled.audiobooks,
                &folders.audiobooks,
            ),
            (
                &mut self.values.podcasts,
                &mut self.filled.podcasts,
                &folders.podcasts,
            ),
            (
                &mut self.values.playlists,
                &mut self.filled.playlists,
                &folders.playlists,
            ),
        ] {
            // A device that is in use keeps the folders its profile has nothing to say about.
            if value == filled && (new || proposed.is_some()) {
                value.clone_from(proposed.as_ref().unwrap_or(&String::new()));
                filled.clone_from(value);
            }
        }
        if !new {
            return;
        }
        if self.values.artwork == self.filled.artwork {
            self.values.artwork = profile.artwork;
            self.filled.artwork = profile.artwork;
        }
        if self.values.artwork_size == self.filled.artwork_size {
            self.values.artwork_size = profile.artwork_size.unwrap_or(THUMBNAIL);
            self.filled.artwork_size = self.values.artwork_size;
        }
        if self.values.rockbox == self.filled.rockbox {
            self.values.rockbox = profile.rockbox.clone().unwrap_or_default();
            self.filled.rockbox.clone_from(&self.values.rockbox);
        }
        if self.values.mode == self.filled.mode {
            let maintained = profile
                .rockbox
                .as_ref()
                .is_some_and(|rockbox| rockbox.enabled);
            self.values.mode = if maintained {
                Mode::Rockbox
            } else {
                Mode::Default
            };
            self.filled.mode = self.values.mode;
        }
    }

    /// A profile was made or changed for this form: it is the one picked now.
    pub fn saved(&mut self, profile: Profile) {
        let id = profile.id.clone();
        match self.profiles.iter_mut().find(|known| known.id == id) {
            Some(known) => *known = profile,
            None => self.profiles.insert(0, profile),
        }
        self.choose(id);
    }

    /// Goes with the mode just picked: an iPod does not play every format, so files are no longer copied as
    /// they are. A profile picked by hand stays.
    pub fn follow_mode(&mut self) {
        let apple = self.values.mode == Mode::Apple;
        let profile = if apple && self.profile == PASSTHROUGH {
            profiles::built_in(&self.profiles, IPOD).map(|profile| profile.id.clone())
        } else if !apple && self.ipod_profile {
            Some(PASSTHROUGH.into())
        } else {
            None
        };
        if let Some(profile) = profile {
            self.profile = profile;
            self.originals = false;
            self.ipod_profile = apple;
        }
    }

    pub fn is_ready(&self) -> bool {
        !self.is_new() || !self.name.trim().is_empty()
    }

    /// The daemon's method for this form and its parameters. `user` is that of the server.
    pub fn request(&self, user: &str) -> (&'static str, Value) {
        let values = &self.values;
        let mut rockbox = values.rockbox.clone();
        rockbox.path_prefix = rockbox.path_prefix.trim().to_owned();
        let mut params = json!({
            "name": self.name.trim(),
            "icon": self.icon,
            "transcodingProfileId": self.profile,
            "reconcileBeforeSync": self.reconcile,
            "folderArtwork": { "enabled": values.artwork, "maxSize": values.artwork_size },
            "rockbox": rockbox,
            "playlistFolderPath": values.playlists.trim(),
            "audiobookFolderPath": values.audiobooks.trim(),
            "podcastFolderPath": values.podcasts.trim(),
        });
        // A device in use is not told a mode it has: it may have stored another that it cannot use now.
        if self.is_new() || values.mode != self.filled.mode {
            params["mode"] = json!(values.mode);
        }
        let music = values.music.trim();
        match &self.purpose {
            Purpose::New { pending, revision } => {
                params["pendingId"] = pending.as_str().into();
                params["observedDestinationRevision"] = revision.as_str().into();
                params["profileId"] = user.into();
                params["folderPath"] = music.into();
                ("device_initialize", params)
            }
            Purpose::Change { device, .. } => {
                params["deviceId"] = device.as_str().into();
                if !music.is_empty() {
                    params["musicFolderPath"] = music.into();
                }
                if self.scrobble {
                    params["allowAutomaticScrobbling"] = true.into();
                }
                ("device.update_manifest", params)
            }
        }
    }
}

/// What the dialog shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// Waits for the user of the server and for the profiles, each told once it is there.
    Loading {
        user: Option<Option<String>>,
        profiles: Option<Vec<Profile>>,
    },
    Unreadable(String),
    /// No server: nobody to link the device to.
    SignedOut,
    Editing,
    Sending,
    Failed(String),
    /// Done, but its music could not be looked at.
    Warned(String),
}

/// The dialog of a device.
#[derive(Debug, Clone, PartialEq)]
pub struct Setup {
    /// What the form is about, until there is one.
    pub about: About,
    pub stage: Stage,
    pub form: Option<Form>,
    pub user: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum About {
    New {
        pending: String,
        revision: String,
        name: Option<String>,
        /// An iPod.
        apple: bool,
    },
    Change(Box<(Device, Option<Current>)>),
}

impl Setup {
    pub fn new(about: About) -> Setup {
        Setup {
            stage: Stage::Loading {
                // The settings of a device are not tied to a user.
                user: matches!(about, About::Change(_)).then_some(None),
                profiles: None,
            },
            about,
            form: None,
            user: String::new(),
            error: None,
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self.about, About::New { .. })
    }

    pub fn is_busy(&self) -> bool {
        self.stage == Stage::Sending
    }

    pub fn take_user(&mut self, user: Result<Option<String>, String>, text: &Strings) {
        match (&mut self.stage, user) {
            (Stage::Loading { user: slot, .. }, Ok(user)) => *slot = Some(user),
            (Stage::Loading { .. }, Err(error)) => {
                self.stage = Stage::Unreadable(error);
                return;
            }
            _ => return,
        }
        self.fill(text);
    }

    /// `None` when they could not be had: files as they are can always be chosen.
    pub fn take_profiles(&mut self, list: Option<Vec<Profile>>, text: &Strings) {
        if let Stage::Loading { profiles, .. } = &mut self.stage
            && profiles.is_none()
        {
            *profiles = Some(list.unwrap_or_else(|| vec![Profile::passthrough(text)]));
            self.fill(text);
        }
    }

    /// It took too long.
    pub fn late(&mut self, text: &Strings) {
        self.take_profiles(None, text);
        if matches!(self.stage, Stage::Loading { .. }) {
            self.stage = Stage::Unreadable(text.get("device.init.load_timeout"));
        }
    }

    fn fill(&mut self, text: &Strings) {
        let Stage::Loading {
            user: Some(user),
            profiles: Some(profiles),
        } = &mut self.stage
        else {
            return;
        };
        let profiles = std::mem::take(profiles);
        match (&self.about, user.take()) {
            (About::New { .. }, None) => {
                self.stage = Stage::SignedOut;
                return;
            }
            (
                About::New {
                    pending,
                    revision,
                    name,
                    apple,
                },
                Some(user),
            ) => {
                let name = name.clone();
                let name = name.unwrap_or_else(|| text.get("device.init.default_name"));
                let about = (pending.clone(), revision.clone());
                self.form = Some(Form::new(about, name, *apple, profiles));
                self.user = user;
            }
            (About::Change(about), _) => {
                self.form = Some(Form::of(&about.0, about.1.as_ref(), profiles));
            }
        }
        self.stage = Stage::Editing;
    }

    /// Back to the form after a failure. `revision` is that of the devices now.
    pub fn again(&mut self, revision: &str) {
        self.stage = Stage::Editing;
        if let Some(Form {
            purpose: Purpose::New { revision: seen, .. },
            ..
        }) = &mut self.form
        {
            revision.clone_into(seen);
        }
    }

    pub fn failed(&mut self, error: String) {
        if self.is_new() {
            self.stage = Stage::Failed(error);
        } else {
            self.stage = Stage::Editing;
            self.error = Some(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::profiles::Folders;

    const TEXT: Strings = Strings::ENGLISH;

    fn profiles() -> Vec<Profile> {
        let folder = |name: &str| Some(name.to_owned());
        vec![
            Profile::passthrough(&TEXT),
            Profile {
                id: "system:ipod:2".into(),
                aliases: vec!["ipod".into()],
                description: "For an iPod".into(),
                folders: Folders {
                    music: folder("Tunes"),
                    podcasts: folder("Talk"),
                    ..Folders::default()
                },
                artwork: true,
                artwork_size: Some(256),
                rockbox: Some(Rockbox {
                    enabled: true,
                    ..Rockbox::default()
                }),
                ..Profile::default()
            },
        ]
    }

    fn new() -> Form {
        Form::new(("p1".into(), "7".into()), "Stick".into(), false, profiles())
    }

    fn device() -> Device {
        Device {
            path: "/player".into(),
            device_id: "player".into(),
            managed_paths: vec!["Music".into()],
            podcast_path: Some("Casts".into()),
            transcoding_profile_id: Some("ipod".into()),
            device_class: "msc".into(),
            ..Device::default()
        }
    }

    #[test]
    fn a_profile_fills_what_was_not_changed_by_hand() {
        let mut form = new();
        form.values.playlists = "Lists".into();
        form.values.artwork = false;
        form.choose("system:ipod:2".into());
        assert_eq!(
            (&*form.values.music, &*form.values.podcasts),
            ("Tunes", "Talk")
        );
        assert_eq!(form.values.playlists, "Lists");
        assert!(form.values.artwork && form.values.mode == Mode::Rockbox);
        assert_eq!(form.description(), "For an iPod");
        form.values.music = "Mine".into();
        form.values.rockbox.path_prefix = "/<microSD0>".into();
        form.choose(PASSTHROUGH.into());
        assert_eq!((&*form.values.music, &*form.values.podcasts), ("Mine", ""));
        assert!(!form.values.artwork && form.values.mode == Mode::Default);
        assert_eq!(form.values.rockbox.path_prefix, "/<microSD0>");
        form.values.mode = Mode::Apple;
        form.choose("system:ipod:2".into());
        assert_eq!(form.values.mode, Mode::Apple, "chosen by hand");
    }

    #[test]
    fn the_profile_for_ipods_comes_and_goes_with_the_mode() {
        let mut form = new();
        form.values.mode = Mode::Apple;
        form.follow_mode();
        assert_eq!(form.profile, PASSTHROUGH, "a daemon without that profile");
        form.profiles.push(Profile {
            id: "system:apple-ipod:2".into(),
            system: true,
            ..Profile::default()
        });
        form.follow_mode();
        assert_eq!(form.profile, "system:apple-ipod:2");
        form.values.mode = Mode::Default;
        form.follow_mode();
        assert_eq!(form.profile, PASSTHROUGH);
        // Picked by hand, in either mode.
        form.choose("system:apple-ipod:2".into());
        form.follow_mode();
        assert_eq!(form.profile, "system:apple-ipod:2");
        form.choose("system:ipod:2".into());
        form.values.mode = Mode::Apple;
        form.follow_mode();
        assert_eq!(form.profile, "system:ipod:2");
    }

    #[test]
    fn a_device_takes_the_profile_thumbnail_size() {
        let mut form = new();
        assert_eq!(form.values.artwork_size, 512);
        form.choose("system:ipod:2".into());
        let sent = form.request("ann").1;
        assert_eq!(
            sent["folderArtwork"],
            json!({ "enabled": true, "maxSize": 256 })
        );
        form.choose(PASSTHROUGH.into());
        assert_eq!(form.values.artwork_size, 512);
        form.values.artwork_size = 1024;
        form.choose("system:ipod:2".into());
        assert_eq!(form.values.artwork_size, 1024, "chosen by hand");

        let mut used = device();
        for (told, size) in [
            (json!({"enabled": true}), 512),
            (json!({"enabled": true, "maxSize": 128}), 128),
        ] {
            used.folder_artwork = serde_json::from_value(told).unwrap();
            let mut form = Form::of(&used, None, profiles());
            form.choose(PASSTHROUGH.into());
            form.choose("system:ipod:2".into());
            assert_eq!(form.values.artwork_size, size, "for new devices only");
        }
    }

    #[test]
    fn a_new_device_is_described_to_the_daemon() {
        let mut form = new();
        form.name = "  My stick ".into();
        form.values.music = " Music ".into();
        let (method, params) = form.request("ann");
        assert_eq!(method, "device_initialize");
        let expected = json!({
            "pendingId": "p1", "observedDestinationRevision": "7", "profileId": "ann",
            "folderPath": "Music", "name": "My stick", "icon": "usb-drive",
            "transcodingProfileId": "passthrough", "reconcileBeforeSync": false,
            "folderArtwork": { "enabled": false, "maxSize": 512 }, "playlistFolderPath": "",
            "audiobookFolderPath": "", "podcastFolderPath": "",
            "rockbox": { "enabled": false, "importRatings": false, "format": "4.0", "pathPrefix": "/" },
            "mode": "default",
        });
        assert_eq!(params, expected);
        form.name = " ".into();
        assert!(!form.is_ready());
    }

    #[test]
    fn settings_start_from_those_of_the_device() {
        let form = Form::of(&device(), None, profiles());
        assert_eq!(form.profile, "system:ipod:2", "by its name of today");
        assert_eq!(
            (&*form.name, &*form.values.music, &*form.values.podcasts),
            ("player", "Music", "Casts")
        );
        let (method, params) = form.request("");
        assert_eq!(
            (method, &params["musicFolderPath"]),
            ("device.update_manifest", &json!("Music"))
        );
        assert!(
            params.get("allowAutomaticScrobbling").is_none() && params.get("profileId").is_none()
        );
        let mut form = form;
        form.values.music.clear();
        form.scrobble = true;
        let params = form.request("").1;
        assert!(params.get("musicFolderPath").is_none());
        assert_eq!(params["allowAutomaticScrobbling"], true);
    }

    #[test]
    fn a_device_in_use_keeps_what_a_profile_says_nothing_about() {
        let mut form = Form::of(&device(), None, profiles());
        form.choose(PASSTHROUGH.into());
        assert_eq!(
            (&*form.values.music, &*form.values.podcasts),
            ("Music", "Casts")
        );
        form.choose("system:ipod:2".into());
        assert_eq!(
            (&*form.values.music, &*form.values.podcasts),
            ("Tunes", "Talk")
        );
        assert!(
            !form.values.artwork && !form.values.rockbox.enabled,
            "for new devices only"
        );
    }

    #[test]
    fn files_can_be_kept_only_when_they_may_be_the_originals() {
        let mut plain = device();
        plain.transcoding_profile_id = None;
        let current = Current {
            device_id: "player".into(),
            transcoding_profile_dirty: true,
            ..Current::default()
        };
        let form = |device: &Device| Form::of(device, Some(&current), profiles());
        let mut kept = form(&plain);
        assert!(kept.can_keep());
        kept.originals = true;
        kept.choose("system:ipod:2".into());
        assert!(!kept.can_keep() && !kept.originals);
        assert!(!form(&device()).can_keep());
        plain.device_class = "mtp".into();
        assert!(!form(&plain).can_keep());
    }

    fn setup() -> Setup {
        Setup::new(About::New {
            pending: "p1".into(),
            revision: "7".into(),
            name: None,
            apple: false,
        })
    }

    #[test]
    fn the_form_comes_once_the_user_and_the_profiles_are_known() {
        let mut one = setup();
        one.take_profiles(Some(profiles()), &TEXT);
        assert!(one.form.is_none());
        one.take_user(Ok(Some("ann".into())), &TEXT);
        assert_eq!((one.stage, &*one.user), (Stage::Editing, "ann"));
        assert_eq!(one.form.unwrap().name, "My Device");

        let mut two = setup();
        two.take_user(Ok(None), &TEXT);
        two.take_profiles(None, &TEXT);
        assert_eq!(two.stage, Stage::SignedOut);

        let mut three = setup();
        three.take_user(Err("no".into()), &TEXT);
        three.take_profiles(Some(profiles()), &TEXT);
        assert_eq!(three.stage, Stage::Unreadable("no".into()));
    }

    #[test]
    fn profiles_that_take_too_long_are_done_without() {
        let mut one = setup();
        one.take_user(Ok(Some("ann".into())), &TEXT);
        one.late(&TEXT);
        assert_eq!(one.form.as_ref().unwrap().profiles.len(), 1);
        one.take_profiles(Some(profiles()), &TEXT);
        assert_eq!(one.form.unwrap().profiles.len(), 1, "the form is in use");
        let mut two = setup();
        two.late(&TEXT);
        assert!(matches!(two.stage, Stage::Unreadable(_)));
    }

    #[test]
    fn a_failure_leaves_what_was_typed() {
        let mut one = setup();
        one.take_user(Ok(Some("ann".into())), &TEXT);
        one.take_profiles(Some(profiles()), &TEXT);
        one.form.as_mut().unwrap().name = "Typed".into();
        one.stage = Stage::Sending;
        one.failed("full".into());
        assert_eq!(one.stage, Stage::Failed("full".into()));
        one.again("9");
        let form = one.form.unwrap();
        assert_eq!(form.name, "Typed");
        assert_eq!(form.request("ann").1["observedDestinationRevision"], "9");
    }
}
