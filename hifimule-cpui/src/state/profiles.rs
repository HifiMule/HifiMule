//! Device profiles: what a device can play, and how the rest is converted for it.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::devices::Rockbox;
use super::numeric::{self, Rules};
use crate::text::Strings;

pub const PASSTHROUGH: &str = "passthrough";

/// A profile as it is listed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Comes with the program and cannot be changed.
    pub system: bool,
    pub aliases: Vec<String>,
    /// Folders for a new device.
    pub folders: Folders,
    pub artwork: bool,
    /// The maximum size of thumbnails for a new device, if the profile has its own.
    pub artwork_size: Option<u32>,
    pub rockbox: Option<Rockbox>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folders {
    pub music: Option<String>,
    pub playlists: Option<String>,
    pub audiobooks: Option<String>,
    pub podcasts: Option<String>,
}

fn size(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
}

fn text_of(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

impl Profile {
    pub fn read(entry: &Value, text: &Strings) -> Option<Profile> {
        let id = text_of(&entry["id"])?;
        let system = entry["ownership"] == "system";
        let mut name = text_of(&entry["name"])?;
        let mut description = text_of(&entry["description"]).unwrap_or_default();
        // The daemon's own profiles are in English. What someone else wrote is shown as it is.
        if system || id == PASSTHROUGH {
            let bare = bare(&id);
            let (named, described) = if bare == PASSTHROUGH {
                let named = "basket.profile.no_transcoding";
                (named.to_owned(), format!("{named}_desc"))
            } else {
                let key = |field| format!("device.profile.{bare}.{field}");
                (key("name"), key("description"))
            };
            let original = "No Transcoding (Download Original)";
            let stock = bare == PASSTHROUGH && name == original;
            if stock || name == Strings::ENGLISH.get(&named) {
                name = text.get(&named);
            }
            if description == Strings::ENGLISH.get(&described) {
                description = text.get(&described);
            }
        }
        let aliases = entry["aliases"].as_array().into_iter().flatten();
        Some(Profile {
            id,
            name,
            description,
            system,
            aliases: aliases.filter_map(text_of).collect(),
            folders: Folders {
                music: text_of(&entry["defaultMusicFolder"]),
                playlists: text_of(&entry["defaultPlaylistFolder"]),
                audiobooks: text_of(&entry["defaultAudiobookFolder"]),
                podcasts: text_of(&entry["defaultPodcastFolder"]),
            },
            artwork: entry["defaultFolderArtwork"] == true,
            artwork_size: size(&entry["defaultFolderArtworkMaxSize"]),
            rockbox: serde_json::from_value(entry["defaultRockbox"].clone()).ok(),
        })
    }

    /// For when the profiles cannot be had: files as they are.
    pub fn passthrough(text: &Strings) -> Profile {
        Profile {
            id: PASSTHROUGH.into(),
            name: text.get("basket.profile.no_transcoding"),
            description: text.get("basket.profile.no_transcoding_desc"),
            ..Profile::default()
        }
    }
}

/// Reads the daemon's list, those someone made first.
pub fn read_list(list: &Value, text: &Strings) -> Vec<Profile> {
    let list = list.as_array().into_iter().flatten();
    let mut list: Vec<Profile> = list
        .filter_map(|entry| Profile::read(entry, text))
        .collect();
    list.sort_by_key(|profile| profile.system);
    list
}

/// What the daemon calls a profile of its own, without what makes its id unique.
fn bare(id: &str) -> &str {
    let id = id.strip_prefix("system:").unwrap_or(id);
    id.split(':').next().unwrap_or(id)
}

/// The daemon's own profile of this name.
pub fn built_in<'a>(profiles: &'a [Profile], name: &str) -> Option<&'a Profile> {
    let own = |profile: &&Profile| profile.system && bare(&profile.id) == name;
    profiles.iter().find(own)
}

/// The profile a device names, which can be by a name it had before.
pub fn find<'a>(profiles: &'a [Profile], id: &str) -> Option<&'a Profile> {
    let known =
        |profile: &&Profile| profile.id == id || profile.aliases.iter().any(|alias| alias == id);
    profiles.iter().find(known)
}

/// A kind of file: what it is called here, on screen, as a container, and as a codec.
pub struct Format {
    pub id: &'static str,
    pub label: &'static str,
    container: &'static str,
    codec: &'static str,
}

const fn format(
    id: &'static str,
    label: &'static str,
    container: &'static str,
    codec: &'static str,
) -> Format {
    Format {
        id,
        label,
        container,
        codec,
    }
}

pub const FORMATS: [Format; 8] = [
    format("mp3", "MP3", "mp3", "mp3"),
    format("aac", "AAC / M4A", "mp4", "aac"),
    format("alac", "ALAC / M4A", "m4a", "alac"),
    format("m4b", "AAC / M4B", "m4b", "aac"),
    format("flac", "FLAC", "flac", "flac"),
    format("vorbis", "Ogg / Vorbis", "ogg", "vorbis"),
    format("opus", "Opus", "opus", "opus"),
    format("wav", "WAV", "wav", "pcm_s16le"),
];

impl Format {
    pub fn is_output(&self) -> bool {
        self.id != "m4b"
    }

    fn is(&self, container: &str, codec: &str) -> bool {
        // Two names of one container.
        let same = |name: &str| matches!(name, "mp4" | "m4a");
        codec == self.codec
            && (container == self.container || (same(container) && same(self.container)))
    }
}

/// The sizes of pictures offered: the longest side, in pixels.
pub const SIZES: [u32; 4] = [128, 256, 512, 1024];
/// The size of thumbnails where none was chosen.
pub const THUMBNAIL: u32 = 512;

pub const LIMITS: [&str; 4] = [
    "MaxAudioSampleRate",
    "MaxAudioBitDepth",
    "MaxAudioChannels",
    "MaxStreamingBitrate",
];
/// The daemon's name for the bitrate of converted music.
pub const BITRATE: &str = "MusicStreamingTranscodingBitrate";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Originals,
    Compatible,
    Always,
}

/// The part of a draft that says how audio is treated.
#[derive(Debug, Clone, PartialEq)]
pub struct Audio {
    pub mode: Mode,
    pub formats: Vec<&'static str>,
    pub output: &'static str,
    /// In kilobits a second, as typed.
    pub bitrate: String,
    /// As typed, in the order of `LIMITS`; empty for none.
    pub limits: [String; 4],
}

/// A profile being edited.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub name: String,
    pub description: String,
    pub music: String,
    pub playlists: String,
    pub audiobooks: String,
    pub podcasts: String,
    pub artwork: bool,
    pub artwork_size: Option<u32>,
    /// The maximum size of covers in audio files, 0 to keep them. None follows the conversion.
    pub cover_size: Option<u32>,
    pub rockbox: Rockbox,
    pub audio: Audio,
}

/// Whether what it is converted to has no bitrate to choose.
pub fn is_lossless(output: &str) -> bool {
    ["flac", "alac", "wav"].contains(&output)
}

fn only(object: &Value, fields: &[&str]) -> bool {
    let object = object.as_object();
    object.is_some_and(|object| object.keys().all(|key| fields.contains(&&**key)))
}

/// The formats a rule lets through. None if any part of it is not understood: the checkboxes
/// could not put it together again.
fn row_formats(row: &Value) -> Vec<&'static str> {
    let list = |field: &str| -> Option<Vec<String>> {
        let list = row[field].as_str()?.to_lowercase();
        Some(list.split(',').map(|name| name.trim().to_owned()).collect())
    };
    let plain = row["Type"] == "Audio" && only(row, &["Container", "AudioCodec", "Type"]);
    let (true, Some(containers), Some(codecs)) = (plain, list("Container"), list("AudioCodec"))
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for container in &containers {
        for codec in &codecs {
            let before = found.len();
            let formats = FORMATS.iter().filter(|format| format.is(container, codec));
            found.extend(formats.map(|format| format.id));
            if found.len() == before {
                return Vec::new();
            }
        }
    }
    found
}

fn rows<'a>(audio: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    audio[field].as_array().into_iter().flatten()
}

/// A rate in the kilobits people use.
fn kbps(bits: &Value) -> Option<String> {
    Some((bits.as_f64()? / 1000.0).to_string())
}

fn bits(kbps: &str) -> Option<u64> {
    let (whole, rest) = kbps.trim().split_once('.').unwrap_or((kbps.trim(), "0"));
    let plain = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !plain(whole) || !plain(rest) || rest.len() > 3 {
        return None;
    }
    let bits = whole.parse::<u64>().ok()?.checked_mul(1000)?;
    let bits = bits.checked_add(format!("{rest:0<3}").parse().ok()?)?;
    (bits > 0).then_some(bits)
}

impl Draft {
    pub fn of(profile: &Value) -> Draft {
        let field = |name: &str| text_of(&profile[name]).unwrap_or_default();
        let audio = &profile["deviceProfile"];
        let target = &audio["TranscodingProfiles"][0];
        let into = target["Container"]
            .as_str()
            .zip(target["AudioCodec"].as_str());
        let output = into.and_then(|(container, codec)| {
            FORMATS
                .iter()
                .find(|format| format.is_output() && format.is(container, codec))
        });
        let direct: Vec<_> = rows(audio, "DirectPlayProfiles")
            .flat_map(row_formats)
            .collect();
        let formats = FORMATS.iter().map(|format| format.id);
        Draft {
            name: field("name"),
            description: field("description"),
            music: field("defaultMusicFolder"),
            playlists: field("defaultPlaylistFolder"),
            audiobooks: field("defaultAudiobookFolder"),
            podcasts: field("defaultPodcastFolder"),
            artwork: profile["defaultFolderArtwork"] == true,
            artwork_size: size(&profile["defaultFolderArtworkMaxSize"]),
            cover_size: size(&profile["embeddedCoverMaxSize"]),
            rockbox: serde_json::from_value(profile["defaultRockbox"].clone()).unwrap_or_default(),
            audio: Audio {
                mode: if audio.is_null() {
                    Mode::Originals
                } else if rows(audio, "DirectPlayProfiles").next().is_some() {
                    Mode::Compatible
                } else {
                    Mode::Always
                },
                formats: formats.filter(|id| direct.contains(id)).collect(),
                output: output.map_or("mp3", |format| format.id),
                bitrate: kbps(&audio[BITRATE]).unwrap_or_else(|| "256".into()),
                limits: LIMITS.map(|key| match &audio[key] {
                    Value::Null => String::new(),
                    limit if key == "MaxStreamingBitrate" => kbps(limit).unwrap_or_default(),
                    limit => limit.to_string(),
                }),
            },
        }
    }

    /// The size covers are reduced to, whether it was chosen or not.
    pub fn shown_cover_size(&self, constraints: &Constraints) -> u32 {
        let (key, usual) = match self.audio.mode {
            Mode::Originals => ("originals", 0),
            Mode::Compatible | Mode::Always => ("converting", 128),
        };
        let usual = || size(&constraints.0["covers"][key]).unwrap_or(usual);
        self.cover_size.unwrap_or_else(usual)
    }

    /// The profile with what was changed in this draft, ready to be saved.
    pub fn applied_to(&self, base: &Value) -> Value {
        let mut result = base.clone();
        let fields = result.as_object_mut().expect("a profile is an object");
        fields.remove("usage");
        fields.remove("usageIncomplete");
        let folder = |typed: &str| match typed.trim() {
            "" => Value::Null,
            folder => folder.into(),
        };
        for (name, value) in [
            ("name", self.name.trim().into()),
            ("description", self.description.clone().into()),
            ("defaultMusicFolder", folder(&self.music)),
            ("defaultPlaylistFolder", folder(&self.playlists)),
            ("defaultAudiobookFolder", folder(&self.audiobooks)),
            ("defaultPodcastFolder", folder(&self.podcasts)),
            ("defaultFolderArtwork", self.artwork.into()),
            ("defaultRockbox", json!(self.rockbox)),
        ] {
            fields.insert(name.into(), value);
        }
        // What was not chosen stays out, and follows the daemon.
        for (name, chosen) in [
            ("defaultFolderArtworkMaxSize", self.artwork_size),
            ("embeddedCoverMaxSize", self.cover_size),
        ] {
            if let Some(chosen) = chosen {
                fields.insert(name.into(), chosen.into());
            }
        }
        let before = Draft::of(base).audio;
        // Rules that cannot be shown here stay as they are, and so does all that is not touched.
        if unsupported(base).is_empty() && self.audio != before {
            result["deviceProfile"] = self.audio.applied_to(&base["deviceProfile"], &before);
        }
        result
    }
}

impl Audio {
    fn applied_to(&self, base: &Value, before: &Audio) -> Value {
        if self.mode == Mode::Originals {
            return Value::Null;
        }
        let new = base.is_null();
        let mut audio: Map<String, Value> = base.as_object().cloned().unwrap_or_else(|| {
            let name = ("Name".to_owned(), json!("HifiMule-Custom"));
            [name, ("CodecProfiles".to_owned(), json!([]))]
                .into_iter()
                .collect()
        });
        let row = |format: &Format| json!({ "Container": format.container, "AudioCodec": format.codec, "Type": "Audio" });
        if new || self.mode != before.mode || self.formats != before.formats {
            let kept = |format: &&Format| {
                self.mode == Mode::Compatible && self.formats.contains(&format.id)
            };
            let direct: Vec<Value> = FORMATS.iter().filter(kept).map(row).collect();
            audio.insert("DirectPlayProfiles".into(), direct.into());
        }
        if new || self.output != before.output {
            let output = FORMATS.iter().find(|format| format.id == self.output);
            let mut target = row(output.unwrap_or(&FORMATS[0]));
            target["Protocol"] = "http".into();
            target["EstimateContentLength"] = true.into();
            target["EnableMpegtsM2TsMode"] = false.into();
            audio.insert("TranscodingProfiles".into(), json!([target]));
        }
        let bitrate = (!is_lossless(self.output)).then(|| bits(&self.bitrate));
        let limits = LIMITS.iter().zip(&self.limits).map(|(key, typed)| {
            let value = if *key == "MaxStreamingBitrate" {
                bits(typed)
            } else {
                typed.trim().parse::<f64>().ok().map(|limit| limit as u64)
            };
            (*key, value)
        });
        for (key, value) in limits.chain([(BITRATE, bitrate.flatten())]) {
            match value {
                Some(value) => audio.insert(key.into(), value.into()),
                None => audio.remove(key),
            };
        }
        audio.into()
    }
}

/// The names of rules this editor cannot show. A profile with any keeps all of its rules.
pub fn unsupported(profile: &Value) -> Vec<String> {
    let audio = &profile["deviceProfile"];
    let Some(fields) = audio.as_object() else {
        return Vec::new();
    };
    let known = |key: &str| {
        let known = [
            "Name",
            "DirectPlayProfiles",
            "TranscodingProfiles",
            "CodecProfiles",
            BITRATE,
        ];
        known.contains(&key) || LIMITS.contains(&key)
    };
    let mut found: Vec<String> = fields.keys().filter(|key| !known(key)).cloned().collect();
    let conditional = |row: &Value| {
        row["Conditions"]
            .as_array()
            .is_some_and(|all| !all.is_empty())
    };
    if rows(audio, "CodecProfiles").any(conditional) {
        found.push("CodecProfiles".into());
    }
    if rows(audio, "DirectPlayProfiles").any(|row| row_formats(row).is_empty()) {
        found.push("DirectPlayProfiles".into());
    }
    let fields = [
        "Container",
        "AudioCodec",
        "Type",
        "Protocol",
        "EstimateContentLength",
        "EnableMpegtsM2TsMode",
    ];
    if rows(audio, "TranscodingProfiles").any(|row| !only(row, &fields)) {
        found.push("TranscodingProfiles rules".into());
    }
    let mut targets = rows(audio, "TranscodingProfiles");
    let target = targets.next().zip(Some(targets.next().is_none()));
    let understood = target.is_some_and(|(row, alone)| {
        let named = row["Container"].as_str().zip(row["AudioCodec"].as_str());
        alone
            && named.is_some_and(|(container, codec)| {
                let mut outputs = FORMATS.iter().filter(|format| format.is_output());
                outputs.any(|format| format.is(container, codec))
            })
    });
    if !understood {
        found.push("TranscodingProfiles".into());
    }
    found
}

/// What the daemon says of the limits. Without it, the limits it had at first hold.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Constraints(pub Value);

impl Constraints {
    pub fn sizes(&self) -> Vec<u32> {
        let told = self.0["covers"]["sizes"].as_array();
        told.map_or(SIZES.into(), |told| told.iter().filter_map(size).collect())
    }

    pub fn thumbnail(&self) -> u32 {
        size(&self.0["covers"]["thumbnail"]).unwrap_or(THUMBNAIL)
    }
}

/// The rules for a limit, or for the bitrate.
pub fn rules(key: &str, output: &str, constraints: &Constraints) -> Rules {
    let field = &constraints.0["fields"][key];
    let rate = key == BITRATE || key == "MaxStreamingBitrate";
    let max = match key {
        "MaxAudioChannels" => 32.0,
        "MaxAudioBitDepth" => 64.0,
        "MaxAudioSampleRate" => 768_000.0,
        _ => 100_000_000.0,
    };
    let codec = FORMATS.iter().find(|format| format.id == output);
    let codec = &constraints.0["codecs"][codec.map_or("", |format| format.codec)];
    let floor = match key {
        "MaxAudioSampleRate" => codec["sampleRateMin"].as_f64(),
        "MaxAudioBitDepth" => codec["bitDepthMin"].as_f64(),
        _ => None,
    };
    let min = field["min"]
        .as_f64()
        .unwrap_or(1.0)
        .max(floor.unwrap_or(1.0));
    let max = field["max"].as_f64().unwrap_or(max);
    let unit = if rate { 1000.0 } else { 1.0 };
    Rules {
        required: key == BITRATE,
        integer: !rate,
        min: min / unit,
        max: max / unit,
        decimals: rate.then_some(3),
        ..numeric::AMOUNT
    }
}

pub type Errors = BTreeMap<&'static str, String>;

/// What is wrong with the numbers of a draft, by field.
pub fn numeric_errors(
    draft: &Draft,
    base: &Value,
    constraints: &Constraints,
    text: &Strings,
) -> Errors {
    let mut errors = Errors::new();
    let audio = &draft.audio;
    let fixed = base["ownership"] == "system" || !unsupported(base).is_empty();
    // The daemon keeps rules from before there were limits, as long as they are not touched.
    if fixed || audio.mode == Mode::Originals || Draft::of(base).audio == *audio {
        return errors;
    }
    let limits = LIMITS.iter().zip(&audio.limits);
    for (key, typed) in limits.chain([(&BITRATE, &audio.bitrate)]) {
        if *key == BITRATE && is_lossless(audio.output) {
            continue;
        }
        let rules = rules(key, audio.output, constraints);
        let Some(error) = numeric::error(typed, rules, text) else {
            continue;
        };
        let rate = typed.trim().parse::<f64>().unwrap_or(0.0);
        let low = *key == "MaxAudioSampleRate" && rate > 0.0 && rate < rules.min;
        let error = if low {
            sample_rate_error(rules.min, audio.output, text)
        } else {
            error
        };
        errors.insert(key, error);
    }
    errors
}

pub fn sample_rate_error(min: f64, output: &str, text: &Strings) -> String {
    let (min, codec) = (min.to_string(), output.to_uppercase());
    text.with("numeric.sample_rate", &[("min", &min), ("codec", &codec)])
}

/// Whether a player could find its files under this path.
pub fn is_rockbox_valid(rockbox: &Rockbox) -> bool {
    let prefix = &rockbox.path_prefix;
    ["4.0", "3.15"].contains(&&*rockbox.format) && prefix.starts_with('/') && !is_odd(prefix)
}

/// Whether a path has a part no folder on a device should have.
fn is_odd(path: &str) -> bool {
    path.contains(['\\', ':', '\0']) || path.split('/').any(|part| part == "." || part == "..")
}

/// What is wrong with everything but the numbers.
pub fn error(draft: &Draft, text: &Strings) -> Option<String> {
    let name = draft.name.trim().encode_utf16().count();
    let folders = [
        &draft.music,
        &draft.playlists,
        &draft.audiobooks,
        &draft.podcasts,
    ];
    let key = if !is_rockbox_valid(&draft.rockbox) {
        "rockbox.invalid"
    } else if name == 0 || name > 120 {
        "profiles.invalid_name"
    } else if folders
        .iter()
        .any(|path| path.starts_with('/') || is_odd(path))
    {
        "profiles.invalid_folder"
    } else {
        return None;
    };
    Some(text.get(key))
}

pub fn new(text: &Strings) -> Value {
    json!({
        "id": "", "name": text.get("profiles.untitled"), "description": "",
        "ownership": "custom", "revision": 0,
        "deviceProfile": {
            "Name": "HifiMule-Custom",
            "DirectPlayProfiles": [{ "Container": "mp3", "AudioCodec": "mp3", "Type": "Audio" }],
            "TranscodingProfiles": [{
                "Container": "mp3", "AudioCodec": "mp3", "Type": "Audio", "Protocol": "http",
                "EstimateContentLength": true, "EnableMpegtsM2TsMode": false,
            }],
            "CodecProfiles": [], (BITRATE): 256_000,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: Strings = Strings::ENGLISH;

    fn fresh() -> (Value, Draft) {
        let profile = new(&TEXT);
        let draft = Draft::of(&profile);
        (profile, draft)
    }

    fn valid(draft: &Draft, base: &Value) -> bool {
        error(draft, &TEXT).is_none()
            && numeric_errors(draft, base, &Constraints::default(), &TEXT).is_empty()
    }

    fn bundled() -> Value {
        let file = include_str!("../../../hifimule-daemon/assets/device-profiles.json");
        serde_json::from_str(file).unwrap()
    }

    #[test]
    fn a_new_profile_plays_mp3_and_converts_the_rest() {
        let (profile, draft) = fresh();
        assert_eq!(draft.audio.mode, Mode::Compatible);
        assert_eq!(
            (draft.audio.formats.clone(), draft.audio.output),
            (vec!["mp3"], "mp3")
        );
        assert_eq!(
            (&*draft.audio.bitrate, &draft.audio.limits[0]),
            ("256", &String::new())
        );
        assert!(unsupported(&profile).is_empty() && valid(&draft, &profile));
    }

    #[test]
    fn renaming_leaves_the_rules_of_every_bundled_profile_alone() {
        let bundled = bundled();
        assert!(bundled["profiles"].as_array().unwrap().len() > 5);
        for profile in bundled["profiles"].as_array().unwrap() {
            let mut draft = Draft::of(profile);
            draft.name = " My name ".into();
            draft.music = "New/Music".into();
            let result = draft.applied_to(profile);
            assert_eq!(
                result["deviceProfile"], profile["deviceProfile"],
                "{}",
                profile["id"]
            );
            assert_eq!(
                (&result["name"], &result["defaultMusicFolder"]),
                (&json!("My name"), &json!("New/Music"))
            );
        }
    }

    #[test]
    fn kinds_that_share_a_codec_or_a_container_are_told_apart() {
        let (profile, mut draft) = fresh();
        draft.audio.formats = vec!["aac", "alac", "m4b"];
        draft.audio.limits[2] = "2".into();
        draft.audio.bitrate = "192".into();
        let audio = draft.applied_to(&profile)["deviceProfile"].take();
        let direct = json!([
            {"Container": "mp4", "AudioCodec": "aac", "Type": "Audio"},
            {"Container": "m4a", "AudioCodec": "alac", "Type": "Audio"},
            {"Container": "m4b", "AudioCodec": "aac", "Type": "Audio"},
        ]);
        assert_eq!(audio["DirectPlayProfiles"], direct);
        assert_eq!(
            (&audio[BITRATE], &audio["MaxAudioChannels"]),
            (&json!(192_000), &json!(2))
        );
        assert_eq!(audio["MaxAudioSampleRate"], Value::Null);
        draft.audio.mode = Mode::Always;
        assert_eq!(
            draft.applied_to(&profile)["deviceProfile"]["DirectPlayProfiles"],
            json!([])
        );
        draft.audio.mode = Mode::Originals;
        assert_eq!(draft.applied_to(&profile)["deviceProfile"], Value::Null);
    }

    #[test]
    fn the_cover_size_follows_the_conversion_until_chosen() {
        let constraints = Constraints::default();
        let (profile, mut draft) = fresh();
        assert_eq!(draft.shown_cover_size(&constraints), 128);
        draft.audio.mode = Mode::Originals;
        assert_eq!(draft.shown_cover_size(&constraints), 0);
        assert!(
            draft
                .applied_to(&profile)
                .get("embeddedCoverMaxSize")
                .is_none()
        );
        // The daemon may have other defaults.
        let other = Constraints(json!({"covers": {"converting": 256, "originals": 1024}}));
        assert_eq!(draft.shown_cover_size(&other), 1024);
        for chosen in [256, 0] {
            draft.cover_size = Some(chosen);
            for mode in [Mode::Compatible, Mode::Originals, Mode::Always] {
                draft.audio.mode = mode;
                assert_eq!(draft.shown_cover_size(&constraints), chosen);
            }
            let saved = draft.applied_to(&profile);
            assert_eq!(saved["embeddedCoverMaxSize"], chosen);
            assert_eq!(Draft::of(&saved).cover_size, Some(chosen));
        }
    }

    #[test]
    fn the_thumbnail_size_is_read_and_saved() {
        let (profile, mut draft) = fresh();
        let saved = draft.applied_to(&profile);
        assert!(saved.get("defaultFolderArtworkMaxSize").is_none());
        draft.artwork_size = Some(1024);
        let mut saved = draft.applied_to(&profile);
        assert_eq!(saved["defaultFolderArtworkMaxSize"], 1024);
        assert_eq!(Draft::of(&saved).artwork_size, Some(1024));
        saved["id"] = "mine".into();
        assert_eq!(
            Profile::read(&saved, &TEXT).unwrap().artwork_size,
            Some(1024)
        );
    }

    #[test]
    fn a_lossless_output_has_no_bitrate() {
        let (profile, mut draft) = fresh();
        draft.audio.output = "flac";
        draft.audio.bitrate = "nonsense".into();
        assert!(valid(&draft, &profile));
        let audio = draft.applied_to(&profile)["deviceProfile"].take();
        assert_eq!(audio["TranscodingProfiles"][0]["AudioCodec"], "flac");
        assert!(audio.get(BITRATE).is_none());
    }

    #[test]
    fn rules_that_cannot_be_shown_are_named_and_kept() {
        let odd: [(&str, Value, &str); 6] = [
            (
                "CodecProfiles",
                json!([{"Conditions": [{"Property": "x"}]}]),
                "CodecProfiles",
            ),
            ("FutureAudioRule", json!({"value": 42}), "FutureAudioRule"),
            (
                "DirectPlayProfiles",
                json!([{"Container": "mp3,aiff", "AudioCodec": "mp3,pcm_s16le", "Type": "Audio"}]),
                "DirectPlayProfiles",
            ),
            (
                "DirectPlayProfiles",
                json!([{"Container": "mp3", "AudioCodec": "mp3", "Type": "Video"}]),
                "DirectPlayProfiles",
            ),
            (
                "DirectPlayProfiles",
                json!([{"Container": "mp3", "AudioCodec": "mp3", "Unknown": true, "Type": "Audio"}]),
                "DirectPlayProfiles",
            ),
            ("TranscodingProfiles", json!([]), "TranscodingProfiles"),
        ];
        for (field, value, told) in odd {
            let (mut profile, _) = fresh();
            profile["deviceProfile"][field] = value;
            assert_eq!(unsupported(&profile), [told]);
            let mut draft = Draft::of(&profile);
            draft.name = "Renamed".into();
            draft.audio.output = "flac";
            draft.audio.limits[0] = "0".into();
            assert_eq!(
                draft.applied_to(&profile)["deviceProfile"],
                profile["deviceProfile"]
            );
            assert!(
                valid(&draft, &profile),
                "what cannot be changed is not judged"
            );
        }
    }

    #[test]
    fn rules_in_another_order_stay_so() {
        let (mut profile, _) = fresh();
        let rows = json!([
            {"Container": "flac", "AudioCodec": "flac", "Type": "Audio"},
            {"Container": "mp3", "AudioCodec": "mp3", "Type": "Audio"},
        ]);
        profile["deviceProfile"]["DirectPlayProfiles"] = rows;
        let mut draft = Draft::of(&profile);
        assert_eq!(draft.audio.formats, ["mp3", "flac"]);
        draft.name = "Renamed".into();
        assert_eq!(
            draft.applied_to(&profile)["deviceProfile"],
            profile["deviceProfile"]
        );
    }

    #[test]
    fn kilobits_become_bits_without_rounding() {
        let (mut profile, _) = fresh();
        profile["deviceProfile"]["MaxStreamingBitrate"] = 321_999.into();
        profile["deviceProfile"][BITRATE] = 321_999.into();
        let mut draft = Draft::of(&profile);
        assert_eq!(
            (&*draft.audio.bitrate, &*draft.audio.limits[3]),
            ("321.999", "321.999")
        );
        draft.audio.bitrate = " 1.001 ".into();
        draft.audio.limits[3] = "0.001".into();
        let audio = draft.applied_to(&profile)["deviceProfile"].take();
        assert_eq!(
            (&audio[BITRATE], &audio["MaxStreamingBitrate"]),
            (&json!(1001), &json!(1))
        );
        draft.audio.bitrate = "321.9999".into();
        assert!(!valid(&draft, &profile));
    }

    #[test]
    fn numbers_stay_within_what_the_daemon_and_the_codec_allow() {
        let (profile, mut draft) = fresh();
        draft.audio.output = "aac";
        let constraints = Constraints(json!({"codecs": {
            "aac": {"sampleRateMin": 7350, "bitDepthMin": 1}, "flac": {"bitDepthMin": 16},
        }}));
        for (at, low, high) in [
            (0, "7350", "768000"),
            (1, "1", "64"),
            (2, "1", "32"),
            (3, "0.001", "100000"),
        ] {
            for (typed, good) in [
                (low, true),
                (high, true),
                ("", true),
                ("0", false),
                ("Infinity", false),
                ("9999999", false),
            ] {
                draft.audio.limits[at] = typed.into();
                let errors = numeric_errors(&draft, &profile, &constraints, &TEXT);
                assert_eq!(
                    errors.is_empty(),
                    good,
                    "{} {typed}: {errors:?}",
                    LIMITS[at]
                );
            }
            draft.audio.limits[at].clear();
        }
        draft.audio.limits[0] = "48".into();
        let errors = numeric_errors(&draft, &profile, &constraints, &TEXT);
        assert!(errors["MaxAudioSampleRate"].starts_with("For AAC, enter at least 7350 Hz"));
        assert!(valid(&draft, &profile), "without the daemon's word on it");
        draft.audio.output = "flac";
        draft.audio.limits = ["".into(), "8".into(), "".into(), "".into()];
        assert!(!numeric_errors(&draft, &profile, &constraints, &TEXT).is_empty());
        draft.audio.mode = Mode::Originals;
        assert!(numeric_errors(&draft, &profile, &constraints, &TEXT).is_empty());
    }

    #[test]
    fn old_limits_are_judged_once_audio_is_changed() {
        let (mut profile, _) = fresh();
        profile["deviceProfile"]["MaxAudioChannels"] = 33.into();
        let mut draft = Draft::of(&profile);
        draft.name = "Another".into();
        assert!(valid(&draft, &profile));
        assert_eq!(
            draft.applied_to(&profile)["deviceProfile"]["MaxAudioChannels"],
            33
        );
        draft.audio.bitrate = "192".into();
        assert!(!valid(&draft, &profile));
    }

    #[test]
    fn names_and_folders_are_checked() {
        let (_, good) = fresh();
        let wrong = |change: fn(&mut Draft)| {
            let mut draft = good.clone();
            change(&mut draft);
            error(&draft, &TEXT).unwrap_or_default()
        };
        assert!(wrong(|draft| draft.name = " ".into()).contains("1–120"));
        assert!(wrong(|draft| draft.name = "x".repeat(121)).contains("1–120"));
        for folder in ["../Music", "/Music", "a/./b", "C:Music", "a\\b"] {
            let mut draft = good.clone();
            draft.podcasts = folder.into();
            assert!(error(&draft, &TEXT).is_some(), "{folder}");
        }
        assert!(!wrong(|draft| draft.rockbox.path_prefix = "Music".into()).is_empty());
        assert!(!wrong(|draft| draft.rockbox.format = "5".into()).is_empty());
        assert_eq!(wrong(|draft| draft.music = "Music/HiFi..".into()), "");
    }

    #[test]
    fn only_the_programs_own_words_are_translated() {
        let french = Strings::new("fr");
        let stock = json!({"id": "system:car-usb-mp3", "ownership": "system",
            "name": Strings::ENGLISH.get("device.profile.car-usb-mp3.name"), "description": "Mine"});
        let read = Profile::read(&stock, &french).unwrap();
        assert_eq!(read.name, french.get("device.profile.car-usb-mp3.name"));
        assert_eq!(read.description, "Mine");
        let mut own = stock.clone();
        own["ownership"] = "custom".into();
        assert_eq!(Profile::read(&own, &french).unwrap().name, stock["name"]);
    }

    /// A profile is translated only while the catalog says in English what the daemon says.
    #[test]
    fn the_ipod_profiles_are_translated() {
        let shipped = include_str!("../../../hifimule-daemon/assets/device-profiles.json");
        let shipped: Value = serde_json::from_str(shipped).unwrap();
        let stock = shipped["profiles"].as_array().unwrap().iter();
        let ipods: Vec<_> = stock
            .filter(|profile| profile["id"].as_str().unwrap().starts_with("apple-ipod"))
            .collect();
        assert_eq!(ipods.len(), 3);
        for profile in ipods {
            for language in ["fr", "es", "de"] {
                let read = Profile::read(profile, &Strings::new(language)).unwrap();
                assert_ne!(
                    profile["description"], read.description,
                    "{language} {}",
                    read.id
                );
            }
        }
    }

    #[test]
    fn a_profile_is_found_by_an_earlier_name() {
        let list = json!([
            {"id": "system:rockbox-mp3-320:1", "name": "R", "ownership": "system", "aliases": ["rockbox-mp3-320"]},
            {"id": "mine", "name": "M", "ownership": "custom"},
        ]);
        let list = read_list(&list, &TEXT);
        assert_eq!(list[0].id, "mine");
        assert_eq!(find(&list, "rockbox-mp3-320").unwrap().name, "R");
        assert_eq!(find(&list, "gone"), None);
    }
}
