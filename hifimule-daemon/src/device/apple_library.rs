//! Reads the music database of an iPod in apple mode: its tracks and playlists. Never writes:
//! that is up to `apple_sync`.
use crate::device_io::FileEntry;
use crate::domain::models::{Playlist, Song};
use anyhow::{Context, Result, ensure};
use rpodlib::{ItunesDb, Track};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A track takes about 1 KiB, so this is far more than an iPod holds.
pub(super) const MAX_DATABASE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ON_THE_GO_BYTES: u64 = 1024 * 1024;
/// Set in the header when what follows it is compressed.
const COMPRESSED: usize = 0xa8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlaylistKind {
    Master,
    Podcasts,
    Smart,
    OnTheGo,
    Normal,
}

/// A track as the server's are described, and its file on the device.
#[derive(Debug, Clone)]
pub struct DeviceTrack {
    pub song: Song,
    pub file: Option<FileEntry>,
}

#[derive(Debug, Clone)]
pub struct DevicePlaylist {
    pub playlist: Playlist,
    pub kind: PlaylistKind,
    /// Positions in [`AppleLibrary::tracks`].
    pub tracks: Vec<usize>,
}

#[derive(Debug)]
pub struct AppleLibrary {
    pub tracks: Vec<DeviceTrack>,
    pub playlists: Vec<DevicePlaylist>,
    version: FileVersion,
}

/// Tells whether another program has replaced the database since it was read.
pub(super) type FileVersion = (PathBuf, Option<SystemTime>, u64);

impl AppleLibrary {
    /// Whether it still is what the device holds.
    pub(super) fn is_current(&self, root: &Path) -> bool {
        find_database(root).is_ok_and(|version| version == self.version)
    }
}

pub(crate) fn read(root: &Path) -> Result<AppleLibrary> {
    let (version, mut db) = open(root)?;

    let mut tracks_of = Vec::new();
    for playlist in &db.playlists {
        let kind = match playlist {
            p if p.is_master => PlaylistKind::Master,
            p if p.is_podcast => PlaylistKind::Podcasts,
            p if p.is_spl => PlaylistKind::Smart,
            _ => PlaylistKind::Normal,
        };
        let id = playlist.id.to_string();
        tracks_of.push((id, playlist.name.clone(), kind, playlist.track_ids.clone()));
    }
    for (number, tracks) in on_the_go(&mut db, root, &mut Vec::new()) {
        let (id, name) = (format!("otg-{number}"), format!("On-The-Go {number}"));
        tracks_of.push((id, name, PlaylistKind::OnTheGo, tracks));
    }

    let positions: HashMap<u32, usize> = (0..)
        .zip(&db.tracks)
        .map(|(at, track)| (track.id, at))
        .collect();
    let tracks: Vec<_> = db.tracks.iter().map(device_track).collect();
    let mut ids = HashSet::new();
    let playlists = (0..)
        .zip(tracks_of)
        .map(|(at, (mut id, name, kind, track_ids))| {
            if !ids.insert(id.clone()) {
                id = format!("{id}-{at}");
                ids.insert(id.clone());
            }
            // Podcasts are grouped under entries that are no tracks.
            let members: Vec<usize> = track_ids
                .iter()
                .filter_map(|id| positions.get(id).copied())
                .collect();
            let seconds = members.iter().map(|at| tracks[*at].song.duration_seconds);
            let playlist = Playlist {
                id,
                name,
                song_count: Some(members.len() as u32),
                duration_seconds: Some(seconds.fold(0, u32::saturating_add)),
                cover_art_id: None,
            };
            DevicePlaylist {
                playlist,
                kind,
                tracks: members,
            }
        });
    let playlists = playlists.collect();
    Ok(AppleLibrary {
        tracks,
        playlists,
        version,
    })
}

/// The database as it is stored, without what the iPod noted beside it.
pub(super) fn open(root: &Path) -> Result<(FileVersion, ItunesDb)> {
    let version = find_database(root)?;
    let name = version.0.file_name().unwrap_or_default().to_string_lossy();
    let db = read_bounded(&version.0, MAX_DATABASE_BYTES)
        .and_then(|bytes| parse(bytes, rpodlib::tzinfo::timezone_for_mountpoint(root)))
        .with_context(|| format!("{name} cannot be used"))?;
    Ok((version, db))
}

pub(super) fn find_database(root: &Path) -> Result<FileVersion> {
    let path = rpodlib::get_itunesdb_path(root).context("there is no iTunesDB")?;
    let data = std::fs::metadata(&path).context("iTunesDB cannot be read")?;
    Ok((path, data.modified().ok(), data.len()))
}

pub(super) fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    bounded(std::fs::File::open(path)?, limit)
}

fn bounded(from: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    from.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "it is larger than {} MiB",
        limit >> 20
    );
    Ok(bytes)
}

fn parse(mut bytes: Vec<u8>, timezone: i32) -> Result<ItunesDb> {
    ensure!(bytes.starts_with(b"mhbd"), "it is not a music database");
    let whole = Span {
        bytes: &bytes,
        end: bytes.len(),
    };
    let (header, total) = (whole.number(4)?, whole.number(8)?);
    ensure!(
        header >= 0x20 && header <= total && total == bytes.len(),
        "it is incomplete"
    );
    if header > COMPRESSED && bytes[COMPRESSED] == 1 {
        let content = bounded(
            flate2::read::ZlibDecoder::new(&bytes[header..]),
            MAX_DATABASE_BYTES,
        )?;
        bytes.truncate(header);
        bytes.extend(content);
        bytes[COMPRESSED] = 0;
    }
    check_structure(&bytes).context("it is damaged")?;
    let db = ItunesDb::parse_with_timezone(&bytes, timezone)?;
    // Every iPod has one. Without it, a damaged list of playlists would pass for an empty one.
    ensure!(
        db.playlists.iter().any(|playlist| playlist.is_master),
        "it has no master playlist"
    );
    Ok(db)
}

/// rpodlib trusts the numbers it reads: a wrong one can make it ask for more memory than there is, which
/// ends the daemon, or leave out the tracks that follow. So every record it will visit must be there.
fn check_structure(bytes: &[u8]) -> Result<()> {
    let file = Span {
        bytes,
        end: bytes.len(),
    };
    let mut at = file.number(4)?;
    for _ in 0..file.number(0x14)? {
        let section = file.record(at, b"mhsd", 16)?;
        match file.number(at + 12)? {
            1 => check_list(&section, at, b"mhlt", check_track)?,
            2 | 3 | 5 => check_list(&section, at, b"mhlp", check_playlist)?,
            _ => {}
        }
        at = section.end;
    }
    Ok(())
}

/// Part of the file, from its start to the end of a record.
#[derive(Clone, Copy)]
struct Span<'a> {
    bytes: &'a [u8],
    end: usize,
}

impl<'a> Span<'a> {
    fn number(&self, at: usize) -> Result<usize> {
        let bytes = self.bytes[..self.end]
            .get(at..)
            .and_then(|rest| rest.first_chunk());
        Ok(u32::from_le_bytes(*bytes.context("a record is cut off")?) as usize)
    }

    fn header(&self, at: usize, name: &[u8; 4], least: usize) -> Result<usize> {
        let length = self.number(at + 4)?;
        ensure!(
            self.bytes[at..].starts_with(name) && length >= least && at + length <= self.end,
            "the {} at {at} is not valid",
            String::from_utf8_lossy(name)
        );
        Ok(at + length)
    }

    /// The record that starts there, which ends within this one.
    fn record(&self, at: usize, name: &[u8; 4], least: usize) -> Result<Span<'a>> {
        let content = self.header(at, name, least)?;
        let end = at + self.number(at + 8)?;
        ensure!(
            content <= end && end <= self.end,
            "a record at {at} has a wrong length"
        );
        Ok(Span {
            bytes: self.bytes,
            end,
        })
    }

    /// Checks that many data objects, and returns where they end.
    fn objects(&self, mut at: usize, count: usize) -> Result<usize> {
        for _ in 0..count {
            let object = self.record(at, b"mhod", 16)?;
            if self.number(at + 12)? == 51 {
                object.check_rules(at + self.number(at + 4)?)?;
            }
            at = object.end;
        }
        Ok(at)
    }

    /// The rules of a smart playlist, the only part with its numbers the other way round.
    fn check_rules(&self, start: usize) -> Result<()> {
        let number = |at| {
            self.number(at)
                .map(|number| (number as u32).swap_bytes() as usize)
        };
        if !self.bytes[start..].starts_with(b"SLst") {
            return Ok(());
        }
        let count = number(start + 8)?;
        let mut at = start + 136;
        for _ in 0..count {
            at += 56 + number(at + 52)?;
            ensure!(at <= self.end, "a smart playlist is cut off");
        }
        Ok(())
    }
}

fn check_list(
    section: &Span,
    start: usize,
    name: &[u8; 4],
    check: fn(&Span, usize) -> Result<usize>,
) -> Result<()> {
    let list = start + section.number(start + 4)?;
    let mut at = section.header(list, name, 12)?;
    for _ in 0..section.number(list + 8)? {
        at = check(section, at)?;
    }
    ensure!(at == section.end, "a list does not hold what it says");
    Ok(())
}

fn check_track(list: &Span, at: usize) -> Result<usize> {
    let track = list.record(at, b"mhit", 0x9c)?;
    track.objects(at + track.number(at + 4)?, track.number(at + 12)?)?;
    Ok(track.end)
}

fn check_playlist(list: &Span, start: usize) -> Result<usize> {
    let playlist = list.record(start, b"mhyp", 48)?;
    let objects = playlist.number(start + 12)?;
    let mut at = playlist.objects(start + playlist.number(start + 4)?, objects)?;
    for _ in 0..playlist.number(start + 16)? {
        let content = playlist.header(at, b"mhip", 36)?;
        let end = playlist.objects(content, playlist.number(at + 12)?)?;
        let stated = playlist.record(at, b"mhip", 36)?.end;
        // Before iTunes 4.8 the length of an entry did not count its objects.
        at = if stated == content { end } else { stated };
    }
    Ok(playlist.end)
}

/// The playlists made on the iPod itself, each in its own file, as their number and track ids.
/// Files that cannot be used are added to `unusable`.
pub(super) fn on_the_go(
    db: &mut ItunesDb,
    root: &Path,
    unusable: &mut Vec<PathBuf>,
) -> Vec<(usize, Vec<u32>)> {
    let mut found = Vec::new();
    let Some(folder) = rpodlib::get_itunes_dir(root) else {
        return found;
    };
    let mut file = "OTGPlaylistInfo".to_owned();
    for number in 1.. {
        let Some(path) = rpodlib::resolve_path(&folder, [&file]) else {
            break;
        };
        match read_on_the_go(db, &path) {
            Ok(tracks) if tracks.is_empty() => {}
            Ok(tracks) => found.push((found.len() + 1, tracks)),
            Err(error) => {
                crate::daemon_log!("[Device] {path:?} cannot be used: {error:#}");
                unusable.push(path);
            }
        }
        file = format!("OTGPlaylistInfo_{number}");
    }
    found
}

fn read_on_the_go(db: &mut ItunesDb, path: &Path) -> Result<Vec<u32>> {
    let bytes = read_bounded(path, MAX_ON_THE_GO_BYTES)?;
    // rpodlib reserves memory for as many tracks as the file says.
    let count = Span {
        bytes: &bytes,
        end: bytes.len(),
    }
    .number(12)?;
    ensure!(count <= bytes.len() / 4, "it is cut off");
    let added = db.add_otg_playlist(&bytes, None)?;
    let playlist = if added { db.playlists.pop() } else { None };
    Ok(playlist
        .map(|playlist| playlist.track_ids)
        .unwrap_or_default())
}

fn device_track(track: &Track) -> DeviceTrack {
    let file = track
        .ipod_path
        .as_deref()
        .and_then(|path| device_file(path, track.size));
    let number = |number: u32| (number > 0).then_some(number);
    let date = |time: i64| {
        let date = chrono::DateTime::from_timestamp(time, 0).filter(|_| time > 0)?;
        Some(date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    };
    let song = Song {
        id: track.id.to_string(),
        title: track.title.clone().unwrap_or_default(),
        artist_id: None,
        artist_name: track.artist.clone(),
        album_artist: track.album_artist.clone(),
        album_id: None,
        album_title: track.album.clone(),
        duration_seconds: track.duration_ms.saturating_add(500) / 1000,
        bitrate_kbps: number(track.bitrate),
        track_number: number(track.track_number),
        disc_number: number(track.disc_number),
        cover_art_id: None,
        date_added: date(track.time_added),
        last_played_at: date(track.time_played),
        play_count: Some(track.play_count),
        is_favorite: None,
        content_type: None,
        suffix: file
            .as_ref()
            .and_then(|file| Some(file.name.rsplit_once('.')?.1.to_lowercase())),
        size_bytes: Some(track.size.into()),
        album_loudness: Default::default(),
        track_loudness: Default::default(),
        provider_metadata: Default::default(),
    };
    DeviceTrack { song, file }
}

/// The file of a track, unless its path could lead out of the device.
pub(super) fn device_file(ipod_path: &str, size: u32) -> Option<FileEntry> {
    let path = rpodlib::filename_ipod_to_fs(ipod_path);
    let path = path.trim_start_matches('/');
    let safe = |part: &str| !matches!(part, "" | "." | "..") && !part.contains('\\');
    path.split('/').all(safe).then(|| FileEntry {
        path: path.to_owned(),
        name: path.rsplit('/').next().unwrap_or_default().to_owned(),
        size: size.into(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rpodlib::{ItunesDb, Playlist as IpodPlaylist, Track};

    const DATABASE: &str = "iPod_Control/iTunes/iTunesDB";

    fn track(number: u32, title: &str, artist: &str) -> Track {
        let mut track = Track::new();
        track.id = number;
        track.title = Some(title.into());
        track.artist = Some(artist.into());
        track.album = Some("Album".into());
        track.album_artist = Some("Various".into());
        track.ipod_path = Some(format!(":iPod_Control:Music:F00:T{number}.mp3"));
        track.duration_ms = 61_600;
        track.size = 1000 + number;
        track.bitrate = 192;
        track.track_number = number;
        track.time_added = 1_700_000_000;
        track.play_count = 3;
        track
    }

    fn playlist(name: &str, tracks: &[u32]) -> IpodPlaylist {
        let mut playlist = IpodPlaylist::new(name, false);
        playlist.track_ids = tracks.to_vec();
        playlist
    }

    /// Artist contains "Ann", though another track is stored.
    fn smart(name: &str, stored: &[u32]) -> IpodPlaylist {
        let mut playlist = IpodPlaylist::new(name, true);
        playlist.spl_rules.as_mut().unwrap().rules[0].value =
            rpodlib::SplRuleValue::String("Ann".into());
        playlist.track_ids = stored.to_vec();
        playlist
    }

    pub(crate) fn database() -> ItunesDb {
        let mut db = ItunesDb::new();
        for (number, title, artist) in [(1, "Été", "Ann"), (2, "Two", "Bob"), (3, "Three", "Ann")]
        {
            db.add_track(track(number, title, artist), None, false);
        }
        let mut master = playlist("My iPod", &[1, 2, 3]);
        master.is_master = true;
        db.add_playlist(master, None);
        let mut podcasts = playlist("Podcasts", &[2]);
        podcasts.is_podcast = true;
        db.add_playlist(podcasts, None);
        db.add_playlist(playlist("Mine", &[3, 1, 3]), None);
        db.add_playlist(smart("Ann's", &[2]), None);
        db
    }

    pub(crate) fn written(db: &ItunesDb) -> Vec<u8> {
        db.serialize().unwrap()
    }

    fn on_the_go(positions: &[u32]) -> Vec<u8> {
        let mut bytes = b"mhpo".to_vec();
        for number in [0x14, 4, positions.len() as u32, 0] {
            bytes.extend(number.to_le_bytes());
        }
        positions
            .iter()
            .for_each(|position| bytes.extend(position.to_le_bytes()));
        bytes
    }

    pub(crate) fn put(root: &Path, file: &str, bytes: &[u8]) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn ipod(database: &[u8]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        put(root.path(), DATABASE, database);
        root
    }

    fn shown(library: &AppleLibrary) -> Vec<(&str, PlaylistKind, Vec<&str>)> {
        let title = |at: &usize| library.tracks[*at].song.title.as_str();
        let playlists = library.playlists.iter();
        playlists
            .map(|p| {
                (
                    p.playlist.name.as_str(),
                    p.kind,
                    p.tracks.iter().map(title).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn tracks_and_every_kind_of_playlist_are_read() {
        let root = ipod(&written(&database()));
        put(
            root.path(),
            "iPod_Control/iTunes/OTGPlaylistInfo",
            &on_the_go(&[1, 0]),
        );
        put(
            root.path(),
            "iPod_Control/iTunes/OTGPlaylistInfo_1",
            &on_the_go(&[]),
        );
        put(
            root.path(),
            "iPod_Control/iTunes/OTGPlaylistInfo_2",
            &on_the_go(&[2]),
        );
        let library = read(root.path()).unwrap();

        assert_eq!(library.tracks.len(), 3);
        let DeviceTrack { song, file } = &library.tracks[0];
        let file = file.as_ref().unwrap();
        assert_eq!(
            (file.path.as_str(), file.name.as_str(), file.size),
            ("iPod_Control/Music/F00/T1.mp3", "T1.mp3", 1001)
        );
        assert_eq!(
            (song.title.as_str(), song.artist_name.as_deref()),
            ("Été", Some("Ann"))
        );
        assert_eq!(
            (song.album_title.as_deref(), song.album_artist.as_deref()),
            (Some("Album"), Some("Various"))
        );
        assert_eq!(
            (
                song.duration_seconds,
                song.bitrate_kbps,
                song.track_number,
                song.disc_number
            ),
            (62, Some(192), Some(1), None)
        );
        assert_eq!(
            (song.size_bytes, song.suffix.as_deref(), song.play_count),
            (Some(1001), Some("mp3"), Some(3))
        );
        assert!(
            song.date_added
                .as_deref()
                .unwrap()
                .starts_with("2023-11-14T")
        );
        assert_eq!(song.last_played_at, None);

        use PlaylistKind::*;
        assert_eq!(
            shown(&library),
            [
                ("My iPod", Master, vec!["Été", "Two", "Three"]),
                ("Podcasts", Podcasts, vec!["Two"]),
                ("Mine", Normal, vec!["Three", "Été", "Three"]),
                ("Ann's", Smart, vec!["Two"]),
                ("On-The-Go 1", OnTheGo, vec!["Two", "Été"]),
                ("On-The-Go 2", OnTheGo, vec!["Three"]),
            ]
        );
        let first = &library.playlists[2].playlist;
        assert_eq!(
            (first.song_count, first.duration_seconds),
            (Some(3), Some(186))
        );
        let ids: std::collections::HashSet<_> =
            library.playlists.iter().map(|p| &p.playlist.id).collect();
        assert_eq!(ids.len(), library.playlists.len());
        let again = read(root.path()).unwrap();
        assert!(
            library
                .playlists
                .iter()
                .zip(&again.playlists)
                .all(|(a, b)| a.playlist.id == b.playlist.id)
        );
    }

    /// iTunes knows playlists and orders that are not in the database, so its choice is the right one.
    #[test]
    fn a_smart_playlist_has_the_tracks_that_itunes_chose() {
        let library = read(ipod(&written(&database())).path()).unwrap();
        assert_eq!(
            shown(&library)[3],
            ("Ann's", PlaylistKind::Smart, vec!["Two"])
        );
    }

    fn change(bytes: &mut [u8], at: usize, by: impl Fn(u32) -> u32) {
        let number = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        bytes[at..at + 4].copy_from_slice(&by(number).to_le_bytes());
    }

    fn find(bytes: &[u8], name: &[u8; 4]) -> Vec<usize> {
        (0..bytes.len() - 4)
            .filter(|at| bytes[*at..].starts_with(name))
            .collect()
    }

    #[test]
    fn podcasts_grouped_by_show_are_read_without_their_groups() {
        let mut bytes = written(&database());
        // The entry of a show: no track, and its name in an object.
        let mut group = b"mhip".to_vec();
        for number in [76u32, 76 + 24, 1, 256, 7, 0] {
            group.extend(number.to_le_bytes());
        }
        group.resize(76, 0);
        group.extend(b"mhod");
        for number in [24u32, 24, 1, 0, 0] {
            group.extend(number.to_le_bytes());
        }
        let podcasts = find(&bytes, b"mhyp")[1];
        let section = *find(&bytes, b"mhsd")
            .iter()
            .rfind(|at| **at < podcasts)
            .unwrap();
        let first = *find(&bytes, b"mhip")
            .iter()
            .find(|at| **at > podcasts)
            .unwrap();
        bytes.splice(first..first, group.iter().copied());
        for total in [8, section + 8, podcasts + 8] {
            change(&mut bytes, total, |length| length + 100);
        }
        change(&mut bytes, podcasts + 16, |entries| entries + 1);
        let library = read(ipod(&bytes).path()).unwrap();
        assert_eq!(
            shown(&library)[1],
            ("Podcasts", PlaylistKind::Podcasts, vec!["Two"])
        );
        assert_eq!(library.playlists.len(), 4);
    }

    #[test]
    fn entries_as_itunes_wrote_them_before_4_8_are_read() {
        let mut bytes = written(&database());
        for entry in find(&bytes, b"mhip") {
            change(&mut bytes, entry + 8, |_| 76);
        }
        let library = read(ipod(&bytes).path()).unwrap();
        assert_eq!(shown(&library)[2].2, ["Three", "Été", "Three"]);
    }

    #[test]
    fn rules_outside_their_object_are_refused() {
        let mut bytes = written(&database());
        let rules = find(&bytes, b"SLst")[0];
        let object = *find(&bytes, b"mhod")
            .iter()
            .rfind(|at| **at < rules)
            .unwrap();
        change(&mut bytes, object + 8, |_| 24);
        // Leaves the tracks after it unread, and asks for as many rules as there can be.
        change(&mut bytes, rules + 8, |_| u32::MAX);
        let playlist = *find(&bytes, b"mhyp")
            .iter()
            .rfind(|at| **at < rules)
            .unwrap();
        change(&mut bytes, playlist + 16, |_| 0);
        assert!(parse(bytes, 0).is_err());
    }

    #[test]
    fn a_compressed_database_is_preferred() {
        let root = ipod(b"");
        let compressed = rpodlib::compress_itunescdb(&written(&database())).unwrap();
        put(root.path(), "iPod_Control/iTunes/iTunesCDB", &compressed);
        assert_eq!(read(root.path()).unwrap().tracks.len(), 3);
        put(
            root.path(),
            "iPod_Control/iTunes/iTunesCDB",
            &compressed[..compressed.len() - 20],
        );
        assert!(format!("{:#}", read(root.path()).unwrap_err()).contains("iTunesCDB"));
    }

    #[test]
    fn a_database_that_cannot_be_used_says_why() {
        let good = written(&database());
        let error = |root: &Path| format!("{:#}", read(root).unwrap_err());
        assert!(error(tempfile::tempdir().unwrap().path()).contains("no iTunesDB"));
        for bad in [
            &b""[..],
            b"mhbd",
            b"something else entirely",
            &good[..good.len() / 2],
            &good[..good.len() - 1],
        ] {
            assert!(error(ipod(bad).path()).contains("iTunesDB"));
        }
    }

    /// The daemon ends when the reader panics or asks for too much memory, so nothing may reach that,
    /// and a library with tracks missing must not pass for the whole one.
    #[test]
    fn damage_anywhere_gives_an_error_or_every_track() {
        let good = written(&database());
        let (mut refused, mut whole) = (0, 0);
        for at in (0..good.len() - 3).step_by(4) {
            for value in [0u32, 1, 0x7fff_ffff, u32::MAX] {
                let mut bad = good.clone();
                bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
                match parse(bad, 0) {
                    Ok(db) => {
                        assert_eq!(
                            (db.tracks.len(), db.playlists.len()),
                            (3, 4),
                            "{value:#x} at {at:#x}"
                        );
                        whole += 1;
                    }
                    Err(_) => refused += 1,
                }
            }
        }
        assert!(
            refused > 100 && whole > 100,
            "{refused} refused, {whole} whole"
        );
    }

    #[test]
    fn a_damaged_on_the_go_playlist_does_not_hide_the_rest() {
        let mut endless = on_the_go(&[0]);
        endless[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        for bad in [b"damaged".to_vec(), on_the_go(&[9]), endless] {
            let root = ipod(&written(&database()));
            put(root.path(), "iPod_Control/iTunes/OTGPlaylistInfo", &bad);
            put(
                root.path(),
                "iPod_Control/iTunes/OTGPlaylistInfo_1",
                &on_the_go(&[0]),
            );
            let library = read(root.path()).unwrap();
            assert_eq!(library.playlists.len(), 5);
            assert_eq!(library.playlists[4].kind, PlaylistKind::OnTheGo);
        }
    }

    #[test]
    fn a_path_that_leaves_the_device_or_a_track_that_is_gone_is_left_out() {
        let mut db = database();
        db.tracks[0].ipod_path = Some(":..:..:secret.mp3".into());
        db.tracks[1].ipod_path = None;
        let library = read(ipod(&written(&db)).path()).unwrap();
        let files: Vec<_> = library
            .tracks
            .iter()
            .map(|track| track.file.is_some())
            .collect();
        assert_eq!(files, [false, false, true]);
    }

    #[tokio::test]
    async fn the_library_is_read_on_mount_in_apple_mode_only_and_an_unusable_one_does_not_stop_it()
    {
        use crate::device::{DeviceManager, DeviceManifest, DeviceMode};
        let good = written(&database());
        for (mode, content, read) in [
            (DeviceMode::Apple, &good[..], true),
            (DeviceMode::Apple, b"damaged", false),
            (DeviceMode::Default, &good, false),
            (DeviceMode::Rockbox, &good, false),
        ] {
            let root = ipod(content);
            put(
                root.path(),
                "iPod_Control/Device/SysInfo",
                b"ModelNumStr: MA146",
            );
            let manager =
                DeviceManager::new(std::sync::Arc::new(crate::db::Database::memory().unwrap()));
            let mut manifest = DeviceManifest {
                device_id: "ipod".into(),
                mode,
                ..Default::default()
            };
            manifest.rockbox.enabled = mode == DeviceMode::Rockbox;
            let io = std::sync::Arc::new(crate::device_io::MscBackend::new(root.path().into()));
            manager
                .handle_device_detected(root.path().into(), manifest, io)
                .await
                .unwrap();
            let state = manager.state.read().await;
            assert_eq!(
                state.connected_devices[root.path()].library.is_some(),
                read,
                "{mode:?}"
            );
        }
    }
}
