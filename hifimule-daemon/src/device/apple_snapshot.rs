//! A copy of the music database of an iPod while it is replaced. Pulling out the iPod at that moment can
//! leave a database that is cut off, or only some of its files: the next sync then starts from the copy.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

/// In the iTunes folder. It only has this name when it is complete.
const SAVED: &str = "hifimule-saved";
const UNFINISHED: &str = "hifimule-unfinished";
/// Later iPods keep a second form of the database in this folder.
const COMPANIONS: &str = "iTunes Library.itlp";
const DATABASES: [&str; 2] = ["iTunesDB", "iTunesCDB"];
/// Where rpodlib prepares several files, and what it keeps there while it replaces them.
const STAGE: &str = ".rpodlib-stage-";
const STAGE_BACKUP: &str = ".rpodlib-backup";

/// What is replaced or removed when the database is written, from the iTunes folder.
fn files(itunes: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(itunes)? {
        let entry = entry?;
        let name = entry.file_name();
        let known = name.to_str().is_some_and(|name| {
            let name = name.to_lowercase();
            let counts = ["itunessd", "play counts", "itunesstats", "itunesshuffle"];
            DATABASES.iter().any(|known| name == known.to_lowercase())
                || counts.contains(&&*name)
                || name.starts_with("otgplaylistinfo")
        });
        if known && entry.file_type()?.is_file() {
            files.push(name.into());
        }
    }
    if let Some(folder) = rpodlib::resolve_path(itunes, [COMPANIONS]) {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                files.push(Path::new(COMPANIONS).join(entry.file_name()));
            }
        }
    }
    Ok(files)
}

/// What a write needs at most: a copy of these files and the new ones, and the first backup.
pub(super) fn space(itunes: &Path) -> u64 {
    let files = files(itunes).unwrap_or_default();
    let sizes = files
        .iter()
        .filter_map(|file| std::fs::metadata(itunes.join(file)).ok());
    3 * sizes.map(|data| data.len()).sum::<u64>() + 1024 * 1024
}

/// Copies and waits until the copy is on the disk.
pub(super) fn copy(from: &Path, to: &Path) -> Result<()> {
    std::fs::copy(from, to)?;
    sync(to)
}

fn sync(path: &Path) -> Result<()> {
    let file = std::fs::OpenOptions::new().append(true).open(path)?;
    Ok(file.sync_all()?)
}

/// To be called before the database is written, and `finish` after.
pub(super) fn save(itunes: &Path) -> Result<()> {
    let unfinished = itunes.join(UNFINISHED);
    remove(&unfinished)?;
    std::fs::create_dir(&unfinished)?;
    for file in files(itunes)? {
        let to = unfinished.join(&file);
        std::fs::create_dir_all(to.parent().unwrap_or(&unfinished))?;
        copy(&itunes.join(&file), &to)?;
    }
    Ok(std::fs::rename(&unfinished, itunes.join(SAVED))?)
}

/// Waits until the new files are on the disk, and only then gives up the copy.
pub(super) fn finish(itunes: &Path) -> Result<()> {
    for file in files(itunes)? {
        sync(&itunes.join(file))?;
    }
    forget(itunes)
}

fn forget(itunes: &Path) -> Result<()> {
    // Removing takes several steps, after which the rest must not pass for a complete copy.
    let unfinished = itunes.join(UNFINISHED);
    remove(&unfinished)?;
    std::fs::rename(itunes.join(SAVED), &unfinished)?;
    remove(&unfinished)
}

fn remove(folder: &Path) -> Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

pub(super) fn exists(itunes: &Path) -> bool {
    itunes.join(SAVED).is_dir()
}

/// Undoes a write that was cut off. `is_readable` tells whether the database can be used as it is.
pub(super) fn recover(itunes: &Path, is_readable: impl Fn() -> bool) -> Result<()> {
    let stages = stages(itunes)?;
    if !exists(itunes) {
        let pending = stages
            .iter()
            .find(|stage| stage.join(STAGE_BACKUP).exists());
        ensure!(
            pending.is_none(),
            "another program was cut off while it changed the library. Its files are in {pending:?}"
        );
        return Ok(());
    }
    let saved = itunes.join(SAVED);
    let files = files(&saved)?;
    // Plays were counted for the old database: they must neither be counted twice nor be taken for other tracks.
    let counted_before = files.iter().any(|file| {
        let database = DATABASES
            .iter()
            .any(|name| file.as_os_str().eq_ignore_ascii_case(name));
        let (old, new) = (saved.join(file), itunes.join(file));
        !database
            && std::fs::read(new).is_ok_and(|new| std::fs::read(old).is_ok_and(|old| old == new))
    });
    let several = files.iter().any(|file| file.starts_with(COMPANIONS));
    if several || counted_before || !is_readable() {
        crate::daemon_log!(
            "[iPod] The music library was being written when the iPod left: it is put back"
        );
        for name in DATABASES {
            let was_there = files
                .iter()
                .any(|file| file.as_os_str().eq_ignore_ascii_case(name));
            if let Some(new) = rpodlib::resolve_path(itunes, [name]).filter(|_| !was_there) {
                std::fs::remove_file(new)?;
            }
        }
        for file in &files {
            let to = itunes.join(file);
            let folder = to.parent().context("a file without a folder")?;
            std::fs::create_dir_all(folder)?;
            let temporary = folder.join("hifimule.tmp");
            copy(&saved.join(file), &temporary)?;
            std::fs::rename(&temporary, &to)?;
        }
    }
    for stage in stages {
        remove(&stage)?;
    }
    forget(itunes)
}

fn stages(itunes: &Path) -> Result<Vec<PathBuf>> {
    let mut stages = Vec::new();
    for entry in std::fs::read_dir(itunes)? {
        let entry = entry?;
        let is_stage = entry.file_name().to_string_lossy().starts_with(STAGE);
        if is_stage && entry.file_type()?.is_dir() {
            stages.push(entry.path());
        }
    }
    Ok(stages)
}
