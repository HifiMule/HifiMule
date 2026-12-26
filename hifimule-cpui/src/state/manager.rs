//! The manager of device profiles: which one is shown, and what is being changed in it.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::numeric::Rules;
use super::profiles::{self, BITRATE, Constraints, Draft, Errors, Mode, Profile};
use crate::client::RpcError;
use crate::text::{Strings, describe_error};

/// What waits for unsaved changes to be given up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    Open(String),
    New,
    Clone,
    Close,
}

/// What to ask the daemon.
#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    /// The limits, the list, and the profile to begin with if one is named.
    Load(Option<String>),
    Open(String),
    Save(&'static str, Value),
    /// The profile just saved, and the list.
    Refresh(String),
}

pub struct Loaded {
    pub constraints: Constraints,
    pub list: Vec<Profile>,
    pub profile: Option<Value>,
}

/// The manager is left.
#[derive(Debug, PartialEq, Eq)]
pub struct Closed;

#[derive(Default)]
pub struct Manager {
    pub list: Vec<Profile>,
    pub constraints: Constraints,
    /// The profile shown, as it was last saved.
    pub profile: Option<Value>,
    pub draft: Option<Draft>,
    /// The draft before any change. A copy that was not saved yet has none.
    clean: Option<Draft>,
    pub creating: bool,
    /// What the profile shown is a copy of.
    source: Option<String>,
    pub busy: bool,
    /// What is under way must not be left alone.
    saving: bool,
    pub error: Option<String>,
    /// Numbers typed or sent: only these are told to be wrong.
    touched: BTreeSet<&'static str>,
    refused: Errors,
    pub asking: Option<Next>,
    pub open: [bool; 3],
}

impl Manager {
    /// `create` starts a new profile; otherwise the one named is shown, or the first.
    pub fn new(selected: Option<String>, create: bool, text: &Strings) -> (Manager, Job) {
        let mut manager = Manager {
            busy: true,
            ..Manager::default()
        };
        if create {
            manager.show(profiles::new(text), true);
        }
        (manager, Job::Load(selected))
    }

    pub fn id(&self) -> &str {
        let id = self
            .profile
            .as_ref()
            .and_then(|profile| profile["id"].as_str());
        id.unwrap_or_default()
    }

    /// Comes with the program: it can only be copied.
    pub fn is_system(&self) -> bool {
        let profile = self.profile.as_ref();
        profile.is_some_and(|profile| profile["ownership"] == "system")
    }

    pub fn unsupported(&self) -> Vec<String> {
        self.profile
            .as_ref()
            .map(profiles::unsupported)
            .unwrap_or_default()
    }

    pub fn is_changed(&self) -> bool {
        self.draft.is_some() && self.draft != self.clean
    }

    fn show(&mut self, profile: Value, creating: bool) {
        self.draft = Some(Draft::of(&profile));
        self.clean.clone_from(&self.draft);
        self.profile = Some(profile);
        self.creating = creating;
        self.error = None;
        self.touched.clear();
        self.refused.clear();
        if !creating {
            self.source = None;
        }
    }

    /// Does this, once unsaved changes are given up. Returns what to ask for, or `Err` when the
    /// manager closes.
    pub fn go(&mut self, next: Next, text: &Strings) -> Result<Option<Job>, Closed> {
        if self.busy && (self.saving || next != Next::Close) {
            return Ok(None);
        }
        if self.is_changed() && self.asking.is_none() {
            self.asking = Some(next);
            return Ok(None);
        }
        self.asking = None;
        match next {
            Next::Open(id) => {
                self.busy = true;
                return Ok(Some(Job::Open(id)));
            }
            Next::New => {
                self.source = None;
                self.show(profiles::new(text), true);
            }
            Next::Clone => {
                let Some(mut copy) = self.profile.clone() else {
                    return Ok(None);
                };
                let source = self.id().to_owned();
                let name = self.name(text);
                copy["id"] = "".into();
                copy["name"] = text.with("profiles.copy_name", &[("name", &name)]).into();
                copy["ownership"] = "custom".into();
                copy["revision"] = 0.into();
                if let Some(copy) = copy.as_object_mut() {
                    copy.remove("usage");
                }
                self.show(copy, true);
                self.source = Some(source);
                self.clean = None;
            }
            Next::Close => return Err(Closed),
        }
        Ok(None)
    }

    /// The name shown, in the language of the interface if it is one of the program's own.
    pub fn name(&self, text: &Strings) -> String {
        let shown = self.profile.as_ref();
        let shown = shown.and_then(|profile| Profile::read(profile, text));
        shown.map(|profile| profile.name).unwrap_or_default()
    }

    pub fn loaded(&mut self, answer: Result<Loaded, RpcError>, text: &Strings) {
        self.busy = false;
        match answer {
            Ok(loaded) => {
                self.constraints = loaded.constraints;
                self.list = loaded.list;
                if let Some(profile) = loaded.profile.filter(|_| !self.creating) {
                    self.show(profile, false);
                }
            }
            Err(error) => self.fail("profiles.error", &error, text),
        }
    }

    pub fn opened(&mut self, answer: Result<Value, RpcError>, text: &Strings) {
        self.busy = false;
        match answer {
            Ok(profile) => self.show(profile, false),
            Err(error) => self.fail("profiles.error", &error, text),
        }
    }

    fn fail(&mut self, key: &str, error: &RpcError, text: &Strings) {
        let error = describe_error(error, text);
        self.error = Some(format!("{} {error}", text.get(key)));
    }

    /// Every number that is wrong, those the daemon refused too.
    fn errors(&self, text: &Strings) -> Errors {
        let (Some(draft), Some(profile)) = (&self.draft, &self.profile) else {
            return Errors::new();
        };
        let mut errors = profiles::numeric_errors(draft, profile, &self.constraints, text);
        errors.extend(self.refused.clone());
        errors
    }

    pub fn error_of(&self, key: &'static str, text: &Strings) -> Option<String> {
        self.touched
            .contains(key)
            .then(|| self.errors(text).remove(key))?
    }

    pub fn typed(&mut self, key: &'static str) {
        self.touched.insert(key);
        self.refused.remove(key);
    }

    /// Another way to convert has other limits.
    pub fn converted_otherwise(&mut self) {
        self.refused.clear();
    }

    pub fn rules(&self, key: &str) -> Rules {
        let output = self
            .draft
            .as_ref()
            .map_or("mp3", |draft| draft.audio.output);
        profiles::rules(key, output, &self.constraints)
    }

    pub fn save(&mut self, text: &Strings) -> Option<Job> {
        if self.busy || self.is_system() {
            return None;
        }
        self.touched.extend(profiles::LIMITS);
        self.touched.insert(BITRATE);
        let limits_wrong = self.errors(text).keys().any(|key| *key != BITRATE);
        if limits_wrong {
            self.open[0] = true;
        }
        if !self.errors(text).is_empty() {
            return None;
        }
        let (draft, profile) = (self.draft.as_ref()?, self.profile.as_ref()?);
        self.error = profiles::error(draft, text);
        if self.error.is_some() {
            return None;
        }
        let mut params = json!({
            "profile": draft.applied_to(profile), "revision": profile["revision"],
        });
        let method = match &self.source {
            Some(source) if self.creating => {
                params["sourceId"] = source.as_str().into();
                "device_profiles.clone"
            }
            _ if self.creating => "device_profiles.create",
            _ => "device_profiles.update",
        };
        self.busy = true;
        self.saving = true;
        Some(Job::Save(method, params))
    }

    /// Returns the profile as it is listed now, and what to ask for next.
    pub fn saved(
        &mut self,
        answer: Result<Value, RpcError>,
        text: &Strings,
    ) -> Option<(Profile, Job)> {
        self.saving = false;
        let error = match answer {
            Ok(mut saved) => {
                let listed = Profile::read(&saved, text);
                // It exists now, whatever follows: saving again must not make another.
                let usage = self.profile.as_mut().map(|before| before["usage"].take());
                saved["usage"] = usage.filter(Value::is_array).unwrap_or_else(|| json!([]));
                self.show(saved, false);
                let Some(listed) = listed else {
                    self.busy = false;
                    return None;
                };
                let id = listed.id.clone();
                return Some((listed, Job::Refresh(id)));
            }
            Err(error) => error,
        };
        self.busy = false;
        if error.data["errorCode"] == "PROFILE_NUMERIC_CONSTRAINT"
            && let Some(key) = error.data["field"].as_str()
            && let Some(key) = profiles::LIMITS
                .into_iter()
                .chain([BITRATE])
                .find(|k| *k == key)
        {
            let output = self
                .draft
                .as_ref()
                .map_or("mp3", |draft| draft.audio.output);
            let min = error.data["min"].as_f64().unwrap_or(0.0);
            let told = if key == "MaxAudioSampleRate" {
                profiles::sample_rate_error(min, output, text)
            } else {
                let rate = key == BITRATE || key == "MaxStreamingBitrate";
                let unit = if rate { 1000.0 } else { 1.0 };
                let max = error.data["max"].as_f64().unwrap_or(0.0);
                let (min, max) = ((min / unit).to_string(), (max / unit).to_string());
                text.with("numeric.whole_hint", &[("min", &min), ("max", &max)])
            };
            self.refused.insert(key, told);
            self.touched.insert(key);
            self.open[0] |= key != BITRATE;
        } else {
            self.fail("profiles.error", &error, text);
        }
        None
    }

    pub fn refreshed(&mut self, answer: Result<(Value, Vec<Profile>), RpcError>, text: &Strings) {
        self.busy = false;
        match answer {
            Ok((profile, list)) => {
                self.show(profile, false);
                self.list = list;
            }
            Err(error) => self.fail("profiles.saved_refresh_failed", &error, text),
        }
    }

    /// What the profile does, in a sentence.
    pub fn summary(&self, text: &Strings) -> String {
        let Some(draft) = &self.draft else {
            return String::new();
        };
        let audio = &draft.audio;
        let key = match audio.mode {
            _ if !self.unsupported().is_empty() => "profiles.summary_preserved",
            Mode::Originals => "profiles.summary_originals",
            Mode::Compatible => "profiles.summary_compatible",
            Mode::Always => "profiles.summary_always",
        };
        let formats = profiles::FORMATS.iter();
        let kept = formats
            .clone()
            .filter(|format| audio.formats.contains(&format.id));
        let kept: Vec<&str> = kept.map(|format| format.label).collect();
        let kept = if kept.is_empty() {
            text.get("profiles.none")
        } else {
            kept.join(", ")
        };
        let output = formats.clone().find(|format| format.id == audio.output);
        let bitrate = if profiles::is_lossless(audio.output) {
            String::new()
        } else {
            format!("{} kbps", audio.bitrate.trim())
        };
        let output = output.map_or("", |format| format.label);
        let values = [
            ("formats", &*kept),
            ("output", output),
            ("bitrate", &bitrate),
        ];
        text.with(key, &values).replace(" .", ".")
    }

    /// The devices that use the profile, for a profile that can be changed.
    pub fn usage(&self, text: &Strings) -> Option<String> {
        let usage = self.profile.as_ref()?["usage"].as_array()?;
        if self.is_system() || self.creating {
            return None;
        }
        let names = usage.iter().filter_map(|device| {
            let name = device["name"].as_str().filter(|name| !name.is_empty());
            name.or(device["id"].as_str())
        });
        let names: Vec<&str> = names.collect();
        let names = if names.is_empty() {
            text.get("profiles.none")
        } else {
            names.join(", ")
        };
        let count = usage.len().to_string();
        let used = text.with("profiles.usage", &[("count", &count), ("names", &names)]);
        Some(format!("{used} {}", text.get("profiles.offline_usage")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: Strings = Strings::ENGLISH;

    fn stored(id: &str, ownership: &str) -> Value {
        let mut profile = profiles::new(&TEXT);
        profile["id"] = id.into();
        profile["name"] = format!("Profile {id}").into();
        profile["ownership"] = ownership.into();
        profile["revision"] = 3.into();
        profile["usage"] = json!([{ "id": "d1", "name": "Player" }]);
        profile
    }

    fn failure(data: Value) -> RpcError {
        RpcError {
            code: json!(-1),
            message: "no".into(),
            data,
        }
    }

    fn showing(profile: Value) -> Manager {
        let id = profile["id"].as_str().unwrap().to_owned();
        let (mut manager, job) = Manager::new(Some(id.clone()), false, &TEXT);
        assert_eq!(job, Job::Load(Some(id)));
        let list = vec![Profile::read(&profile, &TEXT).unwrap()];
        let constraints = Constraints::default();
        manager.loaded(
            Ok(Loaded {
                constraints,
                list,
                profile: Some(profile),
            }),
            &TEXT,
        );
        assert!(!manager.busy && !manager.is_changed());
        manager
    }

    fn draft(manager: &mut Manager) -> &mut Draft {
        manager.draft.as_mut().unwrap()
    }

    #[test]
    fn changes_are_not_lost_without_asking() {
        let mut manager = showing(stored("a", "custom"));
        assert_eq!(manager.go(Next::Close, &TEXT), Err(Closed));
        draft(&mut manager).name = "Other".into();
        assert_eq!(manager.go(Next::Open("b".into()), &TEXT), Ok(None));
        assert_eq!(manager.asking, Some(Next::Open("b".into())));
        manager.asking = None; // keep editing
        assert_eq!(draft(&mut manager).name, "Other");
        let _ = manager.go(Next::Close, &TEXT);
        assert_eq!(manager.go(Next::Close, &TEXT), Err(Closed), "confirmed");
    }

    #[test]
    fn a_profile_that_cannot_be_opened_leaves_the_one_shown() {
        let mut manager = showing(stored("a", "custom"));
        assert_eq!(
            manager.go(Next::Open("b".into()), &TEXT),
            Ok(Some(Job::Open("b".into())))
        );
        assert_eq!(manager.go(Next::New, &TEXT), Ok(None), "one at a time");
        manager.opened(Err(failure(Value::Null)), &TEXT);
        assert_eq!(manager.id(), "a");
        assert!(manager.error.as_ref().unwrap().ends_with("no"));
    }

    #[test]
    fn a_copy_is_unsaved_from_the_start_and_names_its_source() {
        let mut manager = showing(stored("s", "system"));
        assert!(manager.is_system());
        assert_eq!(manager.save(&TEXT), None);
        assert_eq!(manager.go(Next::Clone, &TEXT), Ok(None));
        assert!(manager.is_changed() && manager.creating && !manager.is_system());
        let Some(Job::Save(method, params)) = manager.save(&TEXT) else {
            panic!("nothing to save")
        };
        assert_eq!(method, "device_profiles.clone");
        assert_eq!(params["sourceId"], "s");
        assert_eq!(params["revision"], 0);
        assert_eq!(params["profile"]["name"], "Copy of Profile s");
        assert_eq!(params["profile"]["ownership"], "custom");
        assert!(params["profile"].get("usage").is_none());
    }

    #[test]
    fn a_new_profile_is_created_once_even_if_the_refresh_fails() {
        let (mut manager, _) = Manager::new(None, true, &TEXT);
        manager.loaded(
            Ok(Loaded {
                constraints: Constraints::default(),
                list: vec![],
                profile: Some(stored("a", "custom")),
            }),
            &TEXT,
        );
        assert!(manager.creating, "the new one stays");
        draft(&mut manager).name = "Fresh".into();
        assert!(matches!(
            manager.save(&TEXT),
            Some(Job::Save("device_profiles.create", _))
        ));
        assert_eq!(manager.save(&TEXT), None, "under way");
        assert_eq!(
            manager.go(Next::Close, &TEXT),
            Ok(None),
            "until it is known what came of it"
        );
        let (listed, next) = manager.saved(Ok(stored("n", "custom")), &TEXT).unwrap();
        assert_eq!((&*listed.id, next), ("n", Job::Refresh("n".into())));
        manager.refreshed(Err(failure(Value::Null)), &TEXT);
        assert!(
            manager
                .error
                .as_ref()
                .unwrap()
                .starts_with("Profile saved.")
        );
        draft(&mut manager).name = "Fresher".into();
        assert!(matches!(
            manager.save(&TEXT),
            Some(Job::Save("device_profiles.update", _))
        ));
    }

    #[test]
    fn a_refused_number_is_told_at_its_field_until_it_is_changed() {
        let mut manager = showing(stored("a", "custom"));
        draft(&mut manager).audio.limits[1] = "8".into();
        assert!(manager.save(&TEXT).is_some());
        let refused = json!({"errorCode": "PROFILE_NUMERIC_CONSTRAINT", "field": "MaxAudioBitDepth", "min": 16, "max": 64});
        assert!(manager.saved(Err(failure(refused)), &TEXT).is_none());
        let told = manager.error_of("MaxAudioBitDepth", &TEXT).unwrap();
        assert_eq!(told, "Whole number from 16 to 64.");
        assert!(manager.error.is_none() && manager.open[0] && !manager.busy);
        assert_eq!(manager.save(&TEXT), None);
        manager.typed("MaxAudioBitDepth");
        assert!(manager.save(&TEXT).is_some());
    }

    #[test]
    fn numbers_are_not_judged_before_they_are_typed() {
        let mut manager = showing(stored("a", "custom"));
        draft(&mut manager).audio.limits[2] = "0".into();
        assert_eq!(manager.error_of("MaxAudioChannels", &TEXT), None);
        manager.typed("MaxAudioChannels");
        assert!(manager.error_of("MaxAudioChannels", &TEXT).is_some());
    }

    #[test]
    fn a_conflict_keeps_the_draft() {
        let mut manager = showing(stored("a", "custom"));
        draft(&mut manager).name = "Mine".into();
        assert!(manager.save(&TEXT).is_some());
        let data = json!({"errorCode": "PROFILE_SAVE_FAILED", "i18nKey": "profiles.conflict"});
        manager.saved(Err(failure(data)), &TEXT);
        assert!(
            manager
                .error
                .as_ref()
                .unwrap()
                .contains("changed elsewhere")
        );
        assert_eq!(draft(&mut manager).name, "Mine");
        assert!(manager.is_changed());
    }

    #[test]
    fn a_sentence_says_what_a_profile_does() {
        let mut manager = showing(stored("a", "custom"));
        assert_eq!(
            manager.summary(&TEXT),
            "Copies MP3 within the selected limits; converts other audio to MP3 256 kbps."
        );
        draft(&mut manager).audio.output = "flac";
        draft(&mut manager).audio.mode = Mode::Always;
        assert_eq!(manager.summary(&TEXT), "Converts all audio to FLAC.");
        assert!(
            manager
                .usage(&TEXT)
                .unwrap()
                .starts_with("Used by 1 known devices: Player.")
        );
    }
}
