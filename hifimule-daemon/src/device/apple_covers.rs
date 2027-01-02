//! Covers in the library of an iPod. It shows only what its `ArtworkDB` holds, in the sizes of its model, and
//! not the pictures inside the files.
use super::apple_library::read_bounded;
use super::apple_snapshot as snapshot;
use super::apple_sync::{Loaded, Model, itunes, load, managed, track_path, write};
use super::{DeviceManifest, SyncedItem};
use crate::covers::picture;
use anyhow::{Context, Result};
use rpodlib::artwork::Thumb;
use rpodlib::image::{OwnedThumbnailPixels, PixelLayout};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// In the iTunes folder: which cover each file of HifiMule was given. It is not in the manifest because it
/// describes the library beside it, and goes with it when the iPod is restored.
const GIVEN: &str = "hifimule-covers";
pub(super) const MAX_ARTWORK_BYTES: u64 = 256 * 1024 * 1024;
/// What is prepared in memory before it is written.
pub(super) const PART_BYTES: u64 = 64 * 1024 * 1024;
/// Writing less than this at a time is not worth it: then the iPod counts as full.
const SMALLEST_PART_BYTES: u64 = 1024 * 1024;

/// What a file was given.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Given {
    /// Names its cover. None: the server has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cover: Option<String>,
    #[serde(default, skip_serializing_if = "Ask::is_no")]
    ask: Ask,
}

/// Whether the server is to be asked again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Ask {
    #[default]
    No,
    /// By any sync that takes place, but none is started for it: it may fail each time.
    Retry,
    /// The file is new.
    Now,
}

impl Ask {
    fn is_no(&self) -> bool {
        *self == Ask::No
    }
}

/// What the server answered for a track.
pub enum Found {
    Cover(Arc<Vec<u8>>),
    Nothing,
    Failed,
}

/// A track that needs a cover, or may need another one.
pub struct Wanted {
    path: String,
    pub item: SyncedItem,
    /// What it was given, if the iPod still has it.
    shown: Option<String>,
    has_image: bool,
    /// Only tracks of the same one can have the same images.
    album: Option<String>,
}

pub enum Plan {
    Nothing,
    /// Covers cannot be written, and why.
    LeftOut(&'static str),
    Covers(Covers),
}

/// The covers of one sync, written in parts.
pub struct Covers {
    root: PathBuf,
    /// The longest side of the largest image.
    pub size: u32,
    /// What the images of one cover take on the iPod.
    each: u64,
    /// Whether tracks can have the same images.
    shared: bool,
    pub wanted: Vec<Wanted>,
    /// A sync has to be started for them.
    missing: bool,
    given: BTreeMap<String, Given>,
    /// What is new since the last write.
    answers: BTreeMap<String, Given>,
    images: HashMap<String, Option<Thumb>>,
    /// The tracks whose answer is written.
    done: HashSet<String>,
    pictures: HashMap<String, Thumb>,
    /// The images to be made, by album and picture.
    made: HashSet<(Option<String>, String)>,
    /// For the copies of the library during a write.
    reserve: u64,
    /// What the images of the next write take.
    pub bytes: u64,
}

impl Plan {
    pub fn new(root: &Path, manifest: &DeviceManifest) -> Result<Plan> {
        Self::of(root, manifest, &load(root)?)
    }

    fn of(root: &Path, manifest: &DeviceManifest, loaded: &Loaded) -> Result<Plan> {
        let files = managed(manifest);
        if files.is_empty() {
            return Ok(Plan::Nothing);
        }
        let model = Model::of(root, &loaded.database)?;
        if !model.is_known() {
            return Ok(Plan::LeftOut(
                "this iPod does not say which model it is, so the size of its covers is not known",
            ));
        }
        let model = model.capabilities();
        let formats = model.cover_art_formats();
        let sides = formats
            .iter()
            .flat_map(|format| [format.width, format.height]);
        let Some(size) = sides.max().and_then(|side| u32::try_from(side).ok()) else {
            return Ok(Plan::Nothing);
        };
        if let Some(path) = rpodlib::get_artworkdb_path(root).filter(|path| path.exists()) {
            // rpodlib refuses to change what it could not write again in the same way.
            let covers: Vec<_> = loaded
                .covers
                .iter()
                .map(|cover| (**cover).clone())
                .collect();
            let same = rpodlib::artworkdb::serialize_artwork_db(&covers, &formats);
            let stored = read_bounded(&path, MAX_ARTWORK_BYTES);
            if !same.is_ok_and(|same| stored.is_ok_and(|stored| stored == same)) {
                return Ok(Plan::LeftOut(
                    "the covers that another program put on this iPod could not be kept",
                ));
            }
        }
        let each = formats.iter().map(format_bytes).sum();

        let mut given = read(root);
        given.retain(|path, _| files.contains_key(path));
        let intact = intact(root, loaded);
        let mut wanted = Vec::new();
        let (mut missing, mut albums, mut seen) = (false, HashSet::new(), HashSet::new());
        for track in &loaded.database.tracks {
            let Some(path) = track_path(track) else {
                continue;
            };
            let Some(file) = files.get(&path) else {
                continue;
            };
            // A second entry for the same file is not ours.
            if !seen.insert(path.clone()) {
                continue;
            }
            let id = [track.mhii_link, track.artwork_id];
            let id = id.into_iter().find(|id| *id != 0);
            let has_image = track.has_artwork == 1 && id.is_some_and(|id| intact.contains(&id));
            let record = given.get(&path).cloned();
            let ask = match &record {
                Some(given) if given.cover.is_some() && !has_image => Ask::Now,
                Some(given) => given.ask,
                None => Ask::Now,
            };
            missing |= ask == Ask::Now;
            if ask != Ask::No {
                albums.insert(album(file.item));
            }
            wanted.push(Wanted {
                path,
                item: file.item.clone(),
                shown: record.and_then(|given| given.cover).filter(|_| has_image),
                has_image,
                album: track.album.clone(),
            });
        }
        // Those of an album have the same one: it may have changed for all of them.
        wanted.retain(|wanted| albums.contains(&album(&wanted.item)));
        if wanted.is_empty() {
            return Ok(Plan::Nothing);
        }
        wanted.sort_by(|a, b| (album(&a.item), &a.path).cmp(&(album(&b.item), &b.path)));
        Ok(Plan::Covers(Covers {
            root: root.to_owned(),
            size,
            each,
            shared: model.supports_sparse_artwork(),
            wanted,
            missing,
            given,
            answers: BTreeMap::new(),
            images: HashMap::new(),
            done: HashSet::new(),
            pictures: HashMap::new(),
            made: HashSet::new(),
            reserve: snapshot::space(&itunes(root)?),
            bytes: 0,
        }))
    }
}

/// Whether tracks wait for their covers. Those a server failed to give wait for a sync with another reason.
pub(super) fn are_missing(root: &Path, manifest: &DeviceManifest, loaded: &Loaded) -> Result<bool> {
    let plan = Plan::of(root, manifest, loaded)?;
    Ok(matches!(plan, Plan::Covers(covers) if covers.missing))
}

/// What to keep free for the covers of this much music.
pub(super) fn space(root: &Path, music: u64) -> u64 {
    /// A track of usual length.
    const TRACK: u64 = 4 * 1024 * 1024;
    /// Few albums have less.
    const TRACKS_OF_AN_ALBUM: u64 = 5;
    let Ok(model) = super::apple_library::open(root).and_then(|(_, mut database)| {
        database.sysinfo = rpodlib::FlatSysInfo::read(root);
        Model::of(root, &database)
    }) else {
        return 0;
    };
    let model = model.capabilities();
    let each: u64 = model.cover_art_formats().iter().map(format_bytes).sum();
    let tracks = match model.supports_sparse_artwork() {
        true => TRACK * TRACKS_OF_AN_ALBUM,
        false => TRACK,
    };
    (music as u128 * each as u128 / (tracks + each) as u128) as u64
}

fn format_bytes(format: &rpodlib::ArtworkFormat) -> u64 {
    let side = |side: i32| u64::try_from(side).unwrap_or(0);
    // Two bytes for a pixel, or the place reserved for an image.
    (side(format.width) * side(format.height) * 2).max(side(format.padding))
}

fn album(item: &SyncedItem) -> (Option<&str>, &str) {
    let album = item.provider_album_id.as_ref();
    (
        item.server_id.as_deref(),
        album.unwrap_or(&item.jellyfin_id),
    )
}

/// The covers whose images are all there.
fn intact(root: &Path, loaded: &Loaded) -> HashSet<u32> {
    let folder = rpodlib::get_artwork_dir(root).and_then(|folder| std::fs::read_dir(folder).ok());
    let files: HashMap<String, u64> = { folder.into_iter().flatten().flatten() }
        .filter_map(|file| {
            let name = file.file_name().to_str()?.to_lowercase();
            Some((name, file.metadata().ok()?.len()))
        })
        .collect();
    let is_there = |image: &rpodlib::artwork::IpodThumbItem| {
        let name = image.filename.trim_start_matches(':').to_lowercase();
        let end = u64::from(image.offset) + u64::from(image.size);
        files.get(&name).is_some_and(|size| *size >= end)
    };
    let covers = loaded.covers.iter().filter(|cover| {
        matches!(&cover.thumbnail, Some(Thumb::Ipod { items, .. })
            if !items.is_empty() && items.iter().all(is_there))
    });
    covers.map(|cover| cover.id).collect()
}

fn read(root: &Path) -> BTreeMap<String, Given> {
    let read = || -> Result<_> {
        let bytes = read_bounded(&itunes(root)?.join(GIVEN), MAX_ARTWORK_BYTES)?;
        Ok(serde_json::from_slice(&bytes)?)
    };
    // Without it, all covers are asked for again.
    read().unwrap_or_default()
}

fn save(root: &Path, given: &BTreeMap<String, Given>) -> Result<()> {
    let path = itunes(root)?.join(GIVEN);
    let unfinished = path.with_extension("unfinished");
    std::fs::write(&unfinished, serde_json::to_vec(given)?)?;
    Ok(std::fs::rename(unfinished, path)?)
}

/// These files are new: their covers may be too.
pub(super) fn forget(root: &Path, paths: &HashSet<String>) -> Result<()> {
    let mut given = read(root);
    let mut changed = false;
    for given in
        { given.iter_mut() }.filter_map(|(path, given)| paths.contains(path).then_some(given))
    {
        changed |= given.ask != Ask::Now;
        given.ask = Ask::Now;
    }
    if changed {
        save(root, &given)?;
    }
    Ok(())
}

/// For another mode.
pub(super) fn remove_record(root: &Path) -> Result<()> {
    match std::fs::remove_file(itunes(root)?.join(GIVEN)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn pixels(bytes: &[u8], size: u32) -> Result<Thumb> {
    let picture = picture::rgb(bytes, size)?;
    Ok(Thumb::new_from_pixels(OwnedThumbnailPixels {
        width: picture.width() as usize,
        height: picture.height() as usize,
        layout: PixelLayout::Rgb,
        pixels: picture.into_raw(),
    })?)
}

impl Covers {
    /// Keeps the answer for the next write. Err: the picture cannot be used, which counts as a failure.
    pub fn take(&mut self, wanted: &Wanted, found: Found) -> Result<()> {
        let (cover, image) = match found {
            Found::Cover(bytes) => {
                let id = blake3::hash(&bytes).to_hex()[..16].to_owned();
                if wanted.shown.as_ref() == Some(&id) {
                    (Some(id), None)
                } else {
                    match self.picture(&id, &bytes, &wanted.album) {
                        Ok(picture) => (Some(id), Some(Some(picture))),
                        Err(error) => {
                            self.retry(wanted);
                            return Err(error);
                        }
                    }
                }
            }
            Found::Nothing => (None, wanted.has_image.then_some(None)),
            Found::Failed => {
                self.retry(wanted);
                return Ok(());
            }
        };
        if let Some(image) = image {
            self.images.insert(wanted.path.clone(), image);
        }
        let ask = Ask::No;
        self.answers
            .insert(wanted.path.clone(), Given { cover, ask });
        Ok(())
    }

    /// To be asked for by a later sync. What the iPod shows stays.
    fn retry(&mut self, wanted: &Wanted) {
        let given = Given {
            cover: wanted.shown.clone(),
            ask: Ask::Retry,
        };
        self.images.remove(&wanted.path);
        self.answers.insert(wanted.path.clone(), given);
    }

    fn picture(&mut self, id: &str, bytes: &[u8], album: &Option<String>) -> Result<Thumb> {
        let picture = match self.pictures.get(id) {
            Some(picture) => picture.clone(),
            None => {
                let picture = pixels(bytes, self.size)?;
                self.pictures.insert(id.to_owned(), picture.clone());
                picture
            }
        };
        if self.made.insert((album.clone(), id.to_owned())) || !self.shared {
            self.bytes += self.each;
        }
        Ok(picture)
    }

    /// Whether to write now, given the free space. None: there is no room for what is waiting.
    pub fn is_part_complete(&self, free: u64) -> Option<bool> {
        // Images are prepared on the iPod, then copied to their place.
        let part = (free.saturating_sub(self.reserve) / 2).min(PART_BYTES);
        if self.bytes > 0 && part < SMALLEST_PART_BYTES {
            return None;
        }
        Some(self.bytes > 0 && self.bytes + self.each > part)
    }

    /// For these, all that is not written yet is to be tried again. Returns how many would have changed.
    pub fn give_up(&mut self, wanted: &[Wanted]) -> Result<usize> {
        let waiting: HashSet<_> = std::mem::take(&mut self.images).into_keys().collect();
        for wanted in wanted
            .iter()
            .filter(|wanted| {
                waiting.contains(&wanted.path)
                    || !self.answers.contains_key(&wanted.path) && !self.done.contains(&wanted.path)
            })
            .collect::<Vec<_>>()
        {
            self.retry(wanted);
        }
        self.write()?;
        Ok(waiting.len())
    }

    /// Returns the number of tracks whose cover changed.
    pub fn write(&mut self) -> Result<usize> {
        let images = std::mem::take(&mut self.images);
        self.pictures.clear();
        self.made.clear();
        self.bytes = 0;
        let changed = images.len();
        if changed > 0 {
            let paths: Vec<_> = images.keys().cloned().collect();
            if let Err(error) = self.write_images(images) {
                // It may fail each time: that must not start a sync whenever the iPod comes back.
                for path in paths {
                    let (cover, ask) = (None, Ask::Retry);
                    self.answers.insert(path, Given { cover, ask });
                }
                self.given.append(&mut self.answers);
                let _ = save(&self.root, &self.given);
                return Err(error);
            }
        }
        if !self.answers.is_empty() {
            self.done.extend(self.answers.keys().cloned());
            self.given.append(&mut self.answers);
            save(&self.root, &self.given)?;
        }
        Ok(changed)
    }

    fn write_images(&self, mut images: HashMap<String, Option<Thumb>>) -> Result<()> {
        let mut loaded = load(&self.root)?;
        if rpodlib::get_artwork_dir(&self.root).is_none() {
            let itunes = itunes(&self.root)?;
            let control = itunes.parent().context("there is no control folder")?;
            std::fs::create_dir(control.join("Artwork"))?;
        }
        let known: HashSet<u32> = loaded.covers.iter().map(|cover| cover.id).collect();
        for track in &mut loaded.database.tracks {
            // rpodlib refuses tracks that name a cover when there is none.
            let id = [track.mhii_link, track.artwork_id];
            if { id.iter() }.any(|id| *id != 0 && !known.contains(id))
                || (track.has_artwork == 1 && id == [0, 0])
            {
                track.remove_thumbnails();
            }
            match track_path(track).and_then(|path| images.remove(&path)) {
                Some(Some(image)) => track.set_pixbuf_thumbnail(image)?,
                Some(None) => track.remove_thumbnails(),
                None => {}
            }
        }
        write(&self.root, loaded)
    }
}

#[cfg(test)]
#[path = "apple_covers_tests.rs"]
mod tests;
