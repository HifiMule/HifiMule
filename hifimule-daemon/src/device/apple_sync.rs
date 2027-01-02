//! Keeps the music database of an iPod in step with the files HifiMule puts on it. An iPod plays only what
//! its database lists. Entries and playlists of other programs are kept as they are.
use super::apple_covers as covers;
use super::apple_library::{device_file, on_the_go, open, read_bounded};
use super::apple_snapshot as snapshot;
use super::{DeviceManifest, DeviceMode, MediaRole, SyncedItem};
use crate::device_music_scan::{Progress, Tags, probe_path};
use anyhow::{Context, Result, ensure};
use rpodlib::{
    ChecksumType, DeviceCapabilities, FlatSysInfo, ItunesDb, MEDIA_TYPE_AUDIOBOOK,
    MEDIA_TYPE_PODCAST, Playlist, SysInfoProperties, Track,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where an iPod keeps its files, in folders named F00, F01 and so on.
pub const MUSIC: &str = "iPod_Control/Music";
const PREFIX: &str = "hifimule";
const ID_LENGTH: usize = 12;
/// On an iPod that has none yet.
const DEFAULT_FOLDERS: usize = 20;
/// Before the name of a playlist in the manifest that is in the database rather than in a file.
const PLAYLIST: &str = "itunesdb:";
const MEDIA_TYPE_MUSIC: u32 = 1;
/// What the database was before HifiMule first changed it.
const BACKUP: &str = "before-hifimule";
/// In the iTunes folder as long as the database may list files of HifiMule.
const LISTED: &str = "hifimule-listed";
/// What a track takes at most in the database and its copies.
const ENTRY_BYTES: u64 = 4096;

/// Names the file of an item, always the same: a repeated or resumed transfer replaces it. Names are
/// short because the oldest iPods do not find files with long ones.
pub fn file_name(folders: usize, identity: &impl serde::Serialize, extension: &str) -> String {
    let identity = serde_json::to_vec(identity).unwrap_or_default();
    let hash = blake3::hash(&identity);
    let folder = u32::from_le_bytes(*hash.as_bytes().last_chunk().unwrap()) as usize % folders;
    let id = &hash.to_hex()[..ID_LENGTH];
    // To an iPod, mp4 is video.
    let extension = if extension.eq_ignore_ascii_case("mp4") {
        "m4a"
    } else {
        extension
    };
    format!("F{folder:02}/{PREFIX}{id}.{extension}")
}

/// Whether HifiMule named this file.
pub fn is_ours(path: &str) -> bool {
    let path = key(path);
    let below = path.strip_prefix(&format!("{}/", key(MUSIC)));
    let name = below.and_then(|path| path.rsplit('/').next());
    let id = name.and_then(|name| name.strip_prefix(PREFIX)?.get(..ID_LENGTH));
    id.is_some_and(|id| id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// FAT and HFS+ do not tell capitals apart.
pub(super) fn key(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').to_lowercase()
}

/// The same for the same playlist of the server, so that an interrupted sync makes no second one.
pub fn playlist_id(server_id: &str) -> u64 {
    let hash = blake3::hash(format!("playlist {server_id}").as_bytes());
    u64::from_le_bytes(*hash.as_bytes().first_chunk().unwrap()).max(1)
}

pub fn playlist_record(id: u64) -> String {
    format!("{PLAYLIST}{id:016x}")
}

pub fn recorded_playlist(record: &str) -> Option<u64> {
    let record = record.rsplit('/').next()?.strip_prefix(PLAYLIST)?;
    u64::from_str_radix(record, 16).ok()
}

fn recorded_playlists(manifest: &DeviceManifest) -> HashSet<u64> {
    let playlists = manifest.playlists.iter();
    playlists
        .filter_map(|playlist| recorded_playlist(&playlist.filename))
        .collect()
}

/// A playlist as it has to be, with the paths of its tracks.
#[derive(Debug)]
pub struct PlannedPlaylist {
    pub id: u64,
    pub name: String,
    pub files: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Updated {
    pub written: bool,
    /// Files described anew.
    pub tracks: usize,
    pub warnings: Vec<String>,
}

/// The work on the database during one sync.
pub struct Session {
    root: PathBuf,
    pub folders: usize,
    /// Space to leave for the database, which is written beside the old one.
    pub reserved_bytes: u64,
    /// What the manifest listed before, for what is not recognized by its name.
    files: HashSet<String>,
    playlists: HashSet<u64>,
    /// Of the files transferred during this sync.
    tags: HashMap<String, Tags>,
}

impl Session {
    /// Makes sure that the database can be read and written, before anything is transferred.
    pub fn open(root: &Path, manifest: &DeviceManifest) -> Result<Session> {
        let itunes = itunes(root)?;
        let library = super::apple_plays::lock();
        let db = snapshot::recover(&itunes, || open(root).is_ok())
            .and_then(|()| load(root))
            .context("The music library of this iPod cannot be used")?;
        drop(library);
        can_be_written(root, &db.database)
            .context("The music library of this iPod cannot be changed")?;
        let folders = if manifest.mode == DeviceMode::Apple {
            music_folders(root)?
        } else {
            DEFAULT_FOLDERS
        };
        Ok(Session {
            root: root.to_owned(),
            folders,
            reserved_bytes: snapshot::space(&itunes),
            files: managed(manifest).keys().cloned().collect(),
            playlists: recorded_playlists(manifest),
            tags: HashMap::new(),
        })
    }

    /// Keeps what was found in a file before it went to the iPod, which is slow to read from.
    pub fn remember(&mut self, path: &str, tags: Tags) {
        self.tags.insert(key(path), tags);
    }

    /// Makes the database list what the manifest does. Without `playlists`, those of HifiMule stay.
    pub fn update(
        mut self,
        manifest: &DeviceManifest,
        playlists: Option<&[PlannedPlaylist]>,
    ) -> Result<Updated> {
        // Read again: another program may have changed it during the transfers.
        let mut loaded = load(&self.root)?;
        let database = &mut loaded.database;
        let files = managed(manifest);
        let fresh: HashSet<_> = self.tags.keys().cloned().collect();
        let mut changed = compare(database, &self.root, &files, &self.files, &fresh);
        let pending = database.tracks_number_nontransferred();
        let new = { database.tracks.iter() }.filter(|track| !track.transferred);
        let new = new.filter_map(track_path).collect::<HashSet<_>>();
        if let Err(error) = covers::forget(&self.root, &new) {
            crate::daemon_log!("[iPod] Covers may stay as they were: {error:#}");
        }
        crate::daemon_log!("[iPod] {pending} files to describe in the music library");
        let warnings = self.describe(database, &files)?;
        if let Some(playlists) = playlists {
            changed |= set_playlists(database, playlists, &self.playlists);
        }
        let listed = itunes(&self.root)?.join(LISTED);
        if changed {
            if manifest.mode == DeviceMode::Apple {
                std::fs::write(&listed, [])?;
            }
            write(&self.root, loaded)
                .context("The music library of this iPod could not be written")?;
        }
        if manifest.mode != DeviceMode::Apple && playlists.is_some() && listed.exists() {
            if let Err(error) = covers::remove_record(&self.root) {
                crate::daemon_log!("[iPod] The record of covers stays: {error:#}");
            }
            std::fs::remove_file(listed)?;
        }
        Ok(Updated {
            written: changed,
            tracks: pending,
            warnings,
        })
    }

    /// Fills in the entries of transferred files, as libgpod finalizes the tracks it has copied.
    fn describe(
        &mut self,
        database: &mut ItunesDb,
        files: &HashMap<String, Managed>,
    ) -> Result<Vec<String>> {
        let mut dbids: HashSet<u64> = database.tracks.iter().map(|track| track.dbid).collect();
        let (mut unread, mut unplayable) = (Vec::new(), Vec::new());
        for track in database
            .tracks
            .iter_mut()
            .filter(|track| !track.transferred)
        {
            let path = track_path(track).context("A new track has no path")?;
            let file = files.get(&path).context("A new track has no file")?;
            let on_disk = self.root.join(file.path);
            let tags = self.tags.remove(&path);
            let tags = match tags
                .map_or_else(|| probe_path(&on_disk, &Arc::new(Progress::default())), Ok)
            {
                Ok(tags) => Some(tags),
                Err(error) => {
                    crate::daemon_log!("[iPod] {on_disk:?} cannot be examined: {error:#}");
                    unread.push(file.item.name.clone());
                    None
                }
            };
            let kind = tags.as_ref().map(|tags| kind(&tags.codec));
            if kind == Some(None) {
                unplayable.push(file.item.name.clone());
            }
            fill(track, file, tags.as_ref(), kind.flatten());
            track.finalize_copy(&self.root, &on_disk)?;
            track.apply_defaults(false, &dbids);
            dbids.insert(track.dbid);
        }
        let mut warnings = Vec::new();
        for (names, what) in [
            (
                unread,
                "could not be examined: the iPod shows little about them",
            ),
            (
                unplayable,
                "are in a format iPods do not play: choose the profile \"Apple iPod\" for this device",
            ),
        ] {
            if let Some(first) = names.first() {
                warnings.push(format!(
                    "[iPod] {} files {what} (first: '{first}')",
                    names.len()
                ));
            }
        }
        Ok(warnings)
    }
}

/// Whether a sync has something to do although no file is to be transferred or removed, as after one that was
/// cut off.
pub fn is_out_of_step(root: &Path, manifest: &DeviceManifest) -> Result<bool> {
    if snapshot::exists(&itunes(root)?) {
        return Ok(true);
    }
    let mut loaded = load(root)?;
    if covers::are_missing(root, manifest, &loaded)? {
        return Ok(true);
    }
    let database = &mut loaded.database;
    let missing = recorded_playlists(manifest)
        .iter()
        .any(|id| !database.playlist_exists(*id));
    let none = HashSet::new();
    Ok(missing || compare(database, root, &managed(manifest), &none, &none))
}

/// Whether the database concerns this device: in apple mode, and until what that mode left is gone.
pub fn is_needed(root: &Path, manifest: &DeviceManifest) -> bool {
    manifest.mode == DeviceMode::Apple
        || !recorded_playlists(manifest).is_empty()
        || itunes(root).is_ok_and(|itunes| itunes.join(LISTED).exists())
}

/// What is left for music when the database needs its part, which grows with the music.
pub fn usable_space(free: u64, root: &Path, manifest: &DeviceManifest) -> u64 {
    if !is_needed(root, manifest) {
        return free;
    }
    let space = itunes(root).map_or(0, |itunes| snapshot::space(&itunes));
    // A track of one megabyte is a short one.
    let free = free.saturating_sub(space);
    let free = free - free / (1024 * 1024 / ENTRY_BYTES);
    free - covers::space(root, free)
}

/// What the entries of new files need, besides the reserve of the session.
pub fn entries_space(files: usize) -> u64 {
    files as u64 * ENTRY_BYTES
}

pub(super) fn itunes(root: &Path) -> Result<PathBuf> {
    rpodlib::get_itunes_dir(root).context("there is no iTunes folder")
}

/// The number of folders for music, without gaps: names of files depend on it, so it must not change later.
fn music_folders(root: &Path) -> Result<usize> {
    let music = root.join(MUSIC);
    std::fs::create_dir_all(&music)?;
    let mut numbers = HashSet::new();
    for entry in std::fs::read_dir(&music)? {
        let entry = entry?;
        let name = entry.file_name();
        let number = name.to_str().and_then(|name| name.strip_prefix(['F', 'f']));
        let number = number.filter(|number| number.len() == 2);
        if let Some(number) = number.and_then(|number| number.parse::<usize>().ok())
            && entry.file_type()?.is_dir()
        {
            numbers.insert(number);
        }
    }
    let count = numbers
        .iter()
        .max()
        .map_or(DEFAULT_FOLDERS, |last| last + 1);
    // The last one first: should this be cut off, the number is the same next time.
    for number in (0..count).rev().filter(|number| !numbers.contains(number)) {
        std::fs::create_dir(music.join(format!("F{number:02}")))?;
    }
    Ok(count)
}

pub(super) struct Managed<'a> {
    path: &'a str,
    pub(super) item: &'a SyncedItem,
    /// The number of this chapter, for an item in several files.
    chapter: Option<usize>,
}

/// The files of the manifest that are where the iPod looks for them.
pub(super) fn managed(manifest: &DeviceManifest) -> HashMap<String, Managed<'_>> {
    let mut files = HashMap::new();
    let mut add = |path, item, chapter| {
        let key = key(path);
        if key.starts_with(&self::key(MUSIC)) {
            files.insert(
                key,
                Managed {
                    path,
                    item,
                    chapter,
                },
            );
        }
    };
    for item in &manifest.synced_items {
        match manifest.audiobook_exports.parts.get(&item.local_path) {
            Some(parts) => (1..)
                .zip(parts)
                .for_each(|(number, part)| add(&part.path, item, Some(number))),
            None => add(&item.local_path, item, None),
        }
    }
    files
}

pub(super) struct Loaded {
    pub(super) database: ItunesDb,
    /// Those that can be read.
    pub(super) covers: Vec<Arc<rpodlib::artwork::Artwork>>,
    /// Files with playlists made on the iPod, now in the database.
    otg: Vec<PathBuf>,
    /// Such files that cannot be read.
    unusable: Vec<PathBuf>,
}

/// Reads the database with what the iPod noted beside it: plays and ratings, and the playlists made on it. Both
/// speak of tracks by their position, so they must come first.
pub(super) fn load(root: &Path) -> Result<Loaded> {
    let (_, mut database) = open(root)?;
    let folder = itunes(root)?;
    let mut unusable = Vec::new();
    for (number, tracks) in on_the_go(&mut database, root, &mut unusable) {
        let name = (number..)
            .map(|number| format!("On-The-Go {number}"))
            .find(|name| database.playlist_by_name(name).is_none());
        let mut playlist = Playlist::new(name.unwrap_or_default(), false);
        playlist.track_ids = tracks;
        database.add_playlist(playlist, None);
    }
    let files = (0..).map_while(|number: usize| {
        let suffix = if number == 0 {
            String::new()
        } else {
            format!("_{number}")
        };
        rpodlib::resolve_path(&folder, [&format!("OTGPlaylistInfo{suffix}")])
    });
    let otg = files.filter(|file| !unusable.contains(file)).collect();
    let timezone = rpodlib::tzinfo::timezone_for_mountpoint(root);
    if let Err(error) =
        rpodlib::merge_playcounts_from_dir_with_timezone(&mut database.tracks, &folder, timezone)
    {
        crate::daemon_log!("[iPod] The play counts cannot be used: {error:#}");
    }
    let mut covers = Vec::new();
    if let Some(path) = rpodlib::get_artworkdb_path(root).filter(|path| path.exists()) {
        match read_bounded(&path, covers::MAX_ARTWORK_BYTES)
            .and_then(|bytes| Ok(rpodlib::artworkdb::parse_photo_db(&bytes)?))
        {
            Ok(artwork) => {
                database.associate_artwork_ids(&artwork.photos);
                covers = artwork.photos;
            }
            // The music can do without.
            Err(error) => crate::daemon_log!("[iPod] ArtworkDB cannot be used: {error:#}"),
        }
    }
    database.mountpoint = Some(root.to_owned());
    database.sysinfo = FlatSysInfo::read(root);
    Ok(Loaded {
        database,
        covers,
        otg,
        unusable,
    })
}

/// What the files of an iPod say about its model.
pub(super) struct Model {
    generation: rpodlib::IpodGeneration,
    extended: Option<SysInfoProperties>,
}

impl Model {
    pub(super) fn of(root: &Path, database: &ItunesDb) -> Result<Model> {
        let device = rpodlib::get_device_dir(root);
        let extended = device.and_then(|device| rpodlib::resolve_path(&device, ["SysInfoExtended"]));
        let extended = extended.map(SysInfoProperties::from_file).transpose()?;
        let known = database.sysinfo.as_ref();
        let info = rpodlib::resolve_ipod_info(
            known.and_then(|info| info.get("SerialNumber")),
            known.and_then(|info| info.get("ModelNumStr")),
        );
        Ok(Model {
            generation: info.generation,
            extended,
        })
    }

    pub(super) fn is_known(&self) -> bool {
        self.extended.is_some() || self.generation != rpodlib::IpodGeneration::Unknown
    }

    pub(super) fn capabilities(&self) -> DeviceCapabilities<'_> {
        match &self.extended {
            Some(extended) => DeviceCapabilities::with_sysinfo(self.generation, extended),
            None => DeviceCapabilities::new(self.generation),
        }
    }
}

/// Later iPods ignore a database without the signature of their model: then nothing would play any more.
fn can_be_written(root: &Path, database: &ItunesDb) -> Result<()> {
    let folder = itunes(root)?;
    let device = rpodlib::get_device_dir(root);
    let in_device = |name: &str| rpodlib::resolve_path(device.as_ref()?, [name]);
    let known = database.sysinfo.as_ref();
    let model = Model::of(root, database)?;
    let extended = &model.extended;
    let model = model.capabilities();
    ensure!(
        !model.is_iphone_family(),
        "only iPods with a disk or a click wheel are supported"
    );
    let (path, ..) = super::apple_library::find_database(root)?;
    let signed = read_bounded(&path, super::apple_library::MAX_DATABASE_BYTES)?
        .get(0x30..0x32)
        .is_some_and(|scheme| scheme != [0, 0]);
    match model.checksum_type() {
        ChecksumType::None => ensure!(
            !signed,
            "it has to be signed, but this iPod does not say which model it is. Restore it with Apple's software, then try again"
        ),
        checksum => {
            let guid = known.and_then(|info| info.get_uuid());
            let guid = guid.or_else(|| extended.as_ref()?.firewire_id());
            ensure!(
                guid.is_some(),
                "it has to be signed, but the iPod does not say its FirewireGuid"
            );
            ensure!(
                checksum != ChecksumType::Hash72 || in_device("HashInfo").is_some(),
                "it has to be signed, but the iPod has no HashInfo file"
            );
        }
    }
    tempfile::tempfile_in(&folder).context("the iPod does not accept files")?;
    Ok(())
}

pub(super) fn track_path(track: &Track) -> Option<String> {
    let file = device_file(track.ipod_path.as_deref()?, track.size)?;
    Some(key(&file.path))
}

fn text(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Brings the list of tracks in line with the files, and tells whether that changed anything. What has to be
/// described is left marked as not transferred. `before` and `fresh` are files formerly listed and just written.
fn compare(
    database: &mut ItunesDb,
    root: &Path,
    files: &HashMap<String, Managed>,
    before: &HashSet<String>,
    fresh: &HashSet<String>,
) -> bool {
    let size = |path: &str| {
        let data = std::fs::metadata(root.join(path)).ok()?;
        data.is_file()
            .then(|| data.len().min(u32::MAX.into()) as u32)
    };
    let mut changed = false;
    let (mut gone, mut listed) = (HashSet::new(), HashSet::new());
    for track in &mut database.tracks {
        let Some(path) = track_path(track) else {
            continue;
        };
        let Some(file) = files.get(&path) else {
            if (is_ours(&path) || before.contains(&path)) && size(&path).is_none() {
                gone.insert(track.id);
            }
            continue;
        };
        // A second entry for the same file would come from a program that went wrong: leave it.
        if !listed.insert(path.clone()) {
            continue;
        }
        match size(file.path) {
            None => _ = gone.insert(track.id),
            Some(size) if size != track.size || fresh.contains(&path) => track.transferred = false,
            Some(_) => changed |= rename(track, file),
        }
    }
    if !gone.is_empty() {
        database.tracks.retain(|track| !gone.contains(&track.id));
        let special = database.mhsd5_playlists.iter_mut();
        for playlist in database.playlists.iter_mut().chain(special) {
            playlist.track_ids.retain(|id| !gone.contains(id));
        }
    }
    let next = database
        .tracks
        .iter()
        .map(|track| track.id)
        .max()
        .unwrap_or(0)
        + 1;
    let mut new: Vec<_> = files
        .iter()
        .filter(|(path, file)| !listed.contains(*path) && size(file.path).is_some())
        .collect();
    new.sort_by(|(_, a), (_, b)| {
        (&a.item.synced_at, a.path, a.chapter).cmp(&(&b.item.synced_at, b.path, b.chapter))
    });
    for (id, (_, file)) in (next..).zip(new) {
        let mut track = Track::new();
        track.id = id;
        track.ipod_path = Some(rpodlib::filename_fs_to_ipod(&format!("/{}", file.path)));
        track.time_added = chrono::Utc::now().timestamp();
        // Podcasts are in their own list only, and not among the songs.
        let podcast = file.item.media_role == MediaRole::Podcast;
        if podcast && database.podcasts_playlist().is_none() {
            let mut podcasts = Playlist::new("Podcasts", false);
            podcasts.is_podcast = true;
            database.add_playlist(podcasts, None);
        }
        let list = database.playlists.iter_mut();
        if let Some(list) = { list }.find(|list| {
            if podcast {
                list.is_podcast
            } else {
                list.is_master
            }
        }) {
            list.track_ids.push(track.id);
        }
        database.tracks.push(track);
    }
    changed || !gone.is_empty() || database.tracks_number_nontransferred() > 0
}

/// Takes over the names from the server. Returns whether one was different.
fn rename(track: &mut Track, file: &Managed) -> bool {
    let item = file.item;
    let mut changed = false;
    let mut set = |field: &mut Option<String>, value: Option<String>| {
        if value.is_some() && *field != value {
            *field = value;
            changed = true;
        }
    };
    if file.chapter.is_none() {
        set(&mut track.title, text(Some(&item.name)));
    }
    set(&mut track.album, text(item.album.as_deref()));
    set(&mut track.artist, text(item.artist.as_deref()));
    changed
}

/// What to call a format, and whether it is the one of MP3. `None` when iPods do not play it.
fn kind(codec: &str) -> Option<(&'static str, bool)> {
    Some(match codec {
        "mp3" => ("MPEG audio file", true),
        "aac" => ("AAC audio file", false),
        "alac" => ("Apple Lossless audio file", false),
        codec if codec.starts_with("pcm_") => ("WAV audio file", false),
        _ => return None,
    })
}

fn fill(track: &mut Track, file: &Managed, tags: Option<&Tags>, kind: Option<(&str, bool)>) {
    let item = file.item;
    if let Some(tags) = tags {
        let tag = |value: &str| text(Some(value));
        track.title = tag(&tags.title);
        track.artist = tag(&tags.artist);
        track.album = tag(&tags.album);
        track.album_artist = tag(&tags.album_artist);
        track.genre = tag(&tags.genre);
        track.composer = tag(&tags.composer);
        track.comment = tag(&tags.comment);
        track.grouping = tag(&tags.grouping);
        track.year = tags.year.unwrap_or(0);
        track.track_number = tags.track.unwrap_or(0);
        track.disc_number = tags.disc.unwrap_or(0);
        track.duration_ms = tags.duration_ms.min(u32::MAX.into()) as u32;
        track.bitrate = tags.bitrate.unwrap_or(0) / 1000;
        let rate = tags.source_audio.sample_rate_hz.unwrap_or(0);
        track.sample_rate = rate.try_into().unwrap_or(0);
    }
    if let Some(number) = file.chapter {
        track.track_number = number as u32;
        track
            .title
            .get_or_insert_with(|| format!("{} {number}", item.name));
    } else if track.track_number == 0 && item.media_role != MediaRole::Podcast {
        track.track_number = item.track_number.unwrap_or(0);
    }
    rename(track, file);
    track.filetype = kind.map(|(name, _)| name.to_owned());
    track.type2 = kind.is_some_and(|(_, mp3)| mp3).into();
    // Set from the format by the defaults.
    (track.unk126, track.unk144) = (0, 0);
    let spoken = item.media_role != MediaRole::Music;
    track.media_type = match item.media_role {
        MediaRole::Music => MEDIA_TYPE_MUSIC,
        MediaRole::Audiobook => MEDIA_TYPE_AUDIOBOOK,
        MediaRole::Podcast => MEDIA_TYPE_PODCAST,
    };
    track.remember_playback_position = spoken;
    track.skip_when_shuffling = spoken;
    if item.media_role == MediaRole::Podcast {
        track.time_released = item.track_number.and_then(day).unwrap_or(0);
    }
    track.checked = true;
    track.time_modified = chrono::Utc::now().timestamp();
}

/// Episodes are numbered by their day, as 20260131.
fn day(number: u32) -> Option<i64> {
    let day = chrono::NaiveDate::from_ymd_opt(
        (number / 10_000) as i32,
        number / 100 % 100,
        number % 100,
    )?;
    Some(day.and_hms_opt(12, 0, 0)?.and_utc().timestamp())
}

fn set_playlists(
    database: &mut ItunesDb,
    planned: &[PlannedPlaylist],
    before: &HashSet<u64>,
) -> bool {
    let wanted: HashSet<u64> = planned.iter().map(|playlist| playlist.id).collect();
    let count = database.playlists.len();
    database.playlists.retain(|playlist| {
        playlist.is_master || wanted.contains(&playlist.id) || !before.contains(&playlist.id)
    });
    let mut changed = database.playlists.len() != count;
    let ids: HashMap<_, _> = database
        .tracks
        .iter()
        .filter_map(|track| Some((track_path(track)?, track.id)))
        .collect();
    for playlist in planned {
        let files = playlist.files.iter();
        let tracks: Vec<u32> = files
            .filter_map(|file| ids.get(&key(file)).copied())
            .collect();
        let mut stored = database.playlists.iter_mut();
        if let Some(stored) = stored.find(|stored| stored.id == playlist.id) {
            if stored.name != playlist.name || stored.track_ids != tracks {
                stored.name.clone_from(&playlist.name);
                stored.track_ids = tracks;
                changed = true;
            }
            continue;
        }
        let mut new = Playlist::new(&playlist.name, false);
        new.id = playlist.id;
        new.track_ids = tracks;
        database.add_playlist(new, None);
        changed = true;
    }
    changed
}

pub(super) fn write(root: &Path, loaded: Loaded) -> Result<()> {
    let _library = super::apple_plays::lock();
    let Loaded {
        mut database,
        otg,
        unusable,
        ..
    } = loaded;
    let waiting = database.tracks_number_nontransferred();
    ensure!(waiting == 0, "{waiting} tracks have no file yet");
    let (path, ..) = super::apple_library::find_database(root)?;
    let backup = path.with_extension(BACKUP);
    if !backup.exists() {
        // Renamed when complete, so that a cut-off copy does not pass for the original.
        let unfinished = path.with_extension("unfinished");
        snapshot::copy(&path, &unfinished)?;
        std::fs::rename(&unfinished, &backup)?;
    }
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("iTunesCDB"))
    {
        // rpodlib refuses tracks that announce a cover when there is none.
        let tracks = database.tracks.iter_mut();
        tracks
            .filter(|track| track.has_artwork == 1 && track.artwork_id == 0)
            .for_each(|track| track.has_artwork = 2);
    }
    let itunes = itunes(root)?;
    // Gaps between images are closed when there is room, but never at the cost of the library.
    let free = super::get_storage_info_free_bytes(root).unwrap_or(0);
    let room = free.saturating_sub(snapshot::space(&itunes)) / 4;
    database.artwork_compaction_limit = Some(room.min(covers::PART_BYTES));
    snapshot::save(&itunes)?;
    // Kept, because what cannot be read here is not worthless, and rpodlib removes such files.
    for file in &unusable {
        std::fs::rename(file, file.with_extension("bak"))?;
    }
    if let Err(error) = database.write_to_mountpoint() {
        // Nothing was replaced, or only a part: the iPod is still here to put that right.
        snapshot::recover(&itunes, || open(root).is_ok())?;
        return Err(error.into());
    }
    // Its plays are in the library now. rpodlib retires the other such files itself.
    if let Some(counts) = rpodlib::resolve_path(&itunes, ["PlayCounts.plist"]) {
        std::fs::rename(&counts, counts.with_extension("bak"))?;
    }
    for file in otg.iter().filter(|file| file.exists()) {
        std::fs::remove_file(file)?;
    }
    snapshot::finish(&itunes)
}

#[cfg(test)]
#[path = "apple_sync_tests.rs"]
mod tests;
