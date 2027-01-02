use super::*;
use crate::device::apple_sync;
use crate::device::{ChapterMember, MediaRole, PendingChapter, SyncManifestSession};
use crate::device_io::DeviceIO;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub(crate) fn needs_metadata_sync(manifest: &DeviceManifest) -> bool {
    if manifest.mode == crate::device::DeviceMode::Apple {
        // Playlists are in the database of the iPod: only files of another mode are still to go.
        let exports = &manifest.audiobook_exports;
        return !exports.playlists.is_empty() || !exports.pending_playlists.is_empty();
    }
    if !manifest.audiobook_exports.is_empty() {
        return true;
    }
    let mut folders = HashSet::new();
    manifest
        .synced_items
        .iter()
        .filter(|item| item.media_role == MediaRole::Audiobook)
        .filter_map(|item| item.local_path.rsplit_once('/').map(|(folder, _)| folder))
        .any(|folder| !folders.insert(folder))
}

/// Known subjects carry exact per-file evidence. Legacy tracks retain the
/// original existence check, including devices which cannot report a length.
pub(super) async fn resident_exists(
    manifest: &DeviceManifest,
    path: &str,
    io: &dyn DeviceIO,
) -> Result<bool> {
    let is_pending = |path: &str| {
        manifest
            .audiobook_exports
            .pending
            .keys()
            .any(|pending| pending.eq_ignore_ascii_case(path))
    };
    if is_pending(path) {
        return Ok(false);
    }
    let Some(members) = manifest.audiobook_exports.parts.get(path) else {
        return Ok(io.file_length(path).await?.is_some());
    };
    if members.first().is_none_or(|first| first.path != path) {
        return Ok(false);
    }
    let parent = Path::new(path).parent();
    for member in members {
        if Path::new(&member.path).parent() != parent
            || is_pending(&member.path)
            || validate_device_relative_path(&member.path).is_err()
            || io.file_length(&member.path).await? != Some(member.size_bytes)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn bounded_filename(folder: &Path, stem: &str, suffix: &str, extension: &str) -> Result<String> {
    let windows_limit =
        WINDOWS_MAX_PATH.saturating_sub(folder.to_string_lossy().chars().count() + 1);
    let extension_bytes = extension.len() + 1;
    let byte_limit = MAX_PATH_COMPONENT_LEN.saturating_sub(suffix.len() + extension_bytes);
    let char_limit = windows_limit.saturating_sub(suffix.chars().count() + extension_bytes);
    anyhow::ensure!(
        byte_limit > 0 && char_limit > 0,
        "Audiobook filename exceeds device path limit"
    );
    let stem_end = stem
        .char_indices()
        .take(char_limit)
        .take_while(|(index, c)| index + c.len_utf8() <= byte_limit)
        .last()
        .map_or(0, |(index, c)| index + c.len_utf8());
    let stem = stem[..stem_end].trim_end_matches([' ', '.']);
    let stem = if stem.is_empty() { "_" } else { stem };
    Ok(format!("{stem}{suffix}.{extension}"))
}

fn chapter_title_number(title: &str) -> Option<(usize, &str)> {
    let leading_digits = title.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, rest) = title.split_at(leading_digits);
    if digits.is_empty()
        || rest
            .as_bytes()
            .first()
            .is_some_and(|c| !matches!(c, b' ' | b'-' | b'.' | b'_'))
    {
        return None;
    }
    let digits = digits.trim_start_matches('0');
    let number = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    Some((number, rest))
}

fn ordered_chapter_names<'a>(titles: impl Iterator<Item = Option<&'a str>>) -> Vec<String> {
    let titles: Vec<_> = titles
        .map(|title| sanitize_path_component(title.unwrap_or("")))
        .collect();
    let prefixes: Vec<_> = titles
        .iter()
        .map(|title| chapter_title_number(title))
        .collect();
    // Numbered parts can start at zero or continue the sequence of an earlier
    // part. Use the embedded numbers when they already match playback order.
    let existing_numbers = prefixes.iter().all(Option::is_some)
        && prefixes
            .windows(2)
            .all(|pair| matches!(pair, [Some((left, _)), Some((right, _))] if left < right));
    let last_number = if existing_numbers {
        prefixes
            .last()
            .and_then(|prefix| *prefix)
            .map_or(0, |(number, _)| number)
    } else {
        0
    };
    let width = 2.max(titles.len().max(last_number).to_string().len());
    titles
        .iter()
        .zip(prefixes)
        .enumerate()
        .map(|(index, (title, prefix))| {
            let ordinal = index + 1;
            match prefix {
                Some((number, rest)) if existing_numbers || number == ordinal => {
                    format!("{number:0width$}{rest}")
                }
                _ if title.is_empty() => format!("{ordinal:0width$}"),
                _ => format!("{ordinal:0width$} - {title}"),
            }
        })
        .collect()
}

pub(super) async fn chapter_destinations(
    track: &StagedTrack,
    device: &Path,
    io: &dyn DeviceIO,
    owners: &HashMap<String, String>,
    replacement_id: &str,
) -> Result<Vec<ChapterMember>> {
    let (folder, _) = track
        .rel_path
        .rsplit_once('/')
        .context("Book folder missing")?;
    let extension = Path::new(&track.rel_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .context("Chapter target extension missing")?;
    let part = track.add_item.track_number.unwrap_or(0);
    let id = &track.add_item.jellyfin_id;
    let on_ipod = apple_sync::is_ours(&track.rel_path);
    let hash = blake3::hash(id.as_bytes()).to_hex();
    let mut used = HashSet::new();
    let mut members = Vec::new();
    let chapter_names = ordered_chapter_names(
        track
            .chapters
            .iter()
            .map(|chapter| chapter.title.as_deref()),
    );
    for (number, (chapter, chapter_name)) in track.chapters.iter().zip(chapter_names).enumerate() {
        let stem = format!("{part:02} - {chapter_name}");
        let mut selected = None;
        for attempt in 0..1024 {
            let suffix = if attempt == 0 {
                String::new()
            } else {
                format!(" [{}-{attempt}]", &hash[..8])
            };
            let filename = if on_ipod {
                let identity = (&track.add_item.server_id, id, number, attempt);
                apple_sync::file_name(1, &identity, extension)[4..].to_owned()
            } else {
                bounded_filename(&device.join(folder), &stem, &suffix, extension)?
            };
            let path = format!("{folder}/{filename}");
            let key = MusicDestinations::key(&path);
            if used.contains(&key) {
                continue;
            }
            match owners.get(&key) {
                Some(owner) if owner == id || owner == replacement_id => {}
                Some(_) => continue,
                None if io.file_length(&path).await?.is_some() => continue,
                None => {}
            }
            if io.file_length(&format!("{path}.tmp")).await?.is_some() {
                continue;
            }
            used.insert(key);
            selected = Some(ChapterMember {
                path,
                size_bytes: chapter.size,
            });
            break;
        }
        members.push(selected.context("Cannot allocate unique chapter filename")?);
    }
    Ok(members)
}

async fn hash_file(path: PathBuf) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(std::fs::File::open(path)?)?;
        Ok(hasher.finalize().to_hex().to_string())
    })
    .await?
}

/// Persist expected bytes before the first write. If the device vanishes, the
/// next sync can recognize exactly the published files without claiming others.
pub(super) async fn remember_chapter_writes(
    staged: &StagedTrack,
    members: &[ChapterMember],
    checkpoint: &SyncManifestSession,
) -> Result<()> {
    let mut pending = BTreeMap::new();
    for (chapter, member) in staged.chapters.iter().zip(members) {
        pending.insert(
            member.path.clone(),
            PendingChapter {
                size_bytes: chapter.size,
                hash: hash_file(chapter.path.to_path_buf()).await?,
            },
        );
    }
    if members.is_empty() {
        pending.insert(
            staged.rel_path.clone(),
            PendingChapter {
                size_bytes: staged.staged_size,
                hash: hash_file(staged.staged_path.clone()).await?,
            },
        );
    }
    checkpoint
        .stage(0, |manifest| {
            manifest.audiobook_exports.pending.extend(pending)
        })
        .await?;
    checkpoint.flush_now().await
}

pub(super) fn clear_pending_chapter(exports: &mut crate::device::AudiobookExports, path: &str) {
    exports
        .pending
        .retain(|pending, _| !pending.eq_ignore_ascii_case(path));
}

pub(super) async fn recover_chapter_writes(
    manifest: &DeviceManifest,
    io: &dyn DeviceIO,
    device: &Path,
    is_mtp: bool,
    checkpoint: &SyncManifestSession,
) -> Result<()> {
    if manifest.audiobook_exports.pending.is_empty() {
        return Ok(());
    }
    let resident_paths: HashSet<_> = manifest
        .synced_items
        .iter()
        .map(|item| item.local_path.as_str())
        .chain(
            manifest
                .audiobook_exports
                .parts
                .values()
                .flatten()
                .map(|member| member.path.as_str()),
        )
        .map(str::to_ascii_lowercase)
        .collect();
    for (path, expected) in &manifest.audiobook_exports.pending {
        if resident_paths.contains(&path.to_ascii_lowercase()) {
            continue;
        }
        validate_owned_manifest_delete_path(device, path, is_mtp).map_err(anyhow::Error::msg)?;
        if io.file_length(path).await? != Some(expected.size_bytes) {
            continue;
        }
        let hash = if let Some(local) = io.metadata_path(path).await? {
            hash_file(local).await?
        } else {
            let staged = tempfile::NamedTempFile::new()?;
            io.stage_metadata_file(path, staged.path(), expected.size_bytes, Default::default())
                .await?;
            hash_file(staged.path().to_path_buf()).await?
        };
        if hash == expected.hash
            && let Err(error) = io.delete_file(path).await
            && !is_missing_delete_error(&error)
        {
            return Err(error).context("Cannot retire interrupted chapter output");
        }
    }
    checkpoint
        .stage(0, |manifest| {
            manifest
                .audiobook_exports
                .pending
                .retain(|path, _| resident_paths.contains(&path.to_ascii_lowercase()))
        })
        .await
}

/// The order is numeric by source part, followed by the stored chapter order.
pub(super) async fn reconcile_playlists(
    manifest: &DeviceManifest,
    io: &dyn DeviceIO,
    device: &Path,
    is_mtp: bool,
    operations: &SyncOperationManager,
    operation_id: &str,
    checkpoint: &SyncManifestSession,
) -> Result<()> {
    let mut books: BTreeMap<&str, Vec<&SyncedItem>> = BTreeMap::new();
    for item in &manifest.synced_items {
        if item.media_role == MediaRole::Audiobook
            && let Some((folder, _)) = item.local_path.rsplit_once('/')
        {
            books.entry(folder).or_default().push(item);
        }
    }
    let mut previous = manifest.audiobook_exports.playlists.clone();
    let mut pending = manifest.audiobook_exports.pending_playlists.clone();
    let mut outputs = Vec::new();
    let mut base_counts = HashMap::new();
    for (folder, folder_parts) in books {
        let mut identities: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut known: HashSet<_> = folder_parts
            .iter()
            .filter_map(|part| {
                Some((
                    part.server_id.as_deref(),
                    part.provider_album_id.as_deref()?,
                ))
            })
            .collect();
        let qualified: HashSet<_> = known
            .iter()
            .filter_map(|(server, album)| server.map(|_| *album))
            .collect();
        known.retain(|(server, album)| server.is_some() || !qualified.contains(album));
        for part in folder_parts {
            let album = part.provider_album_id.as_deref();
            let server = part.server_id.as_deref();
            let mut matches = known.iter().filter(|(known_server, known_album)| {
                album.is_none_or(|album| album == *known_album)
                    && server.is_none_or(|server| *known_server == Some(server))
            });
            let compatible = matches.next().filter(|_| matches.next().is_none());
            let key = compatible.map_or(
                (server.filter(|_| album.is_some()), album),
                |(server, album)| (*server, Some(*album)),
            );
            identities.entry(key).or_default().push(part);
        }
        for (identity, mut parts) in identities {
            anyhow::ensure!(
                !operations.is_cancelled(operation_id).await,
                "Book playlist reconciliation cancelled"
            );
            parts.sort_by_key(|item| {
                let numeric_filename = Path::new(&item.local_path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.split_once(" - "))
                    .and_then(|(prefix, _)| prefix.parse::<u32>().ok());
                (
                    item.track_number.or(numeric_filename).unwrap_or(u32::MAX),
                    item.local_path.as_str(),
                )
            });
            let mut body = String::from("#EXTM3U\n");
            let mut seen = HashSet::new();
            let mut split = false;
            for part in &parts {
                if !resident_exists(manifest, &part.local_path, io).await? {
                    continue;
                }
                let members = manifest.audiobook_exports.parts.get(&part.local_path);
                split |= members.is_some();
                for path in members
                    .into_iter()
                    .flatten()
                    .map(|member| member.path.as_str())
                    .chain(members.is_none().then_some(part.local_path.as_str()))
                {
                    validate_device_relative_path(path).map_err(anyhow::Error::msg)?;
                    let entry = relative_device_path_from_folder(folder, path);
                    // Prevent M3U directives and line injection from older stored names.
                    if !entry.contains(['\r', '\n']) && seen.insert(MusicDestinations::key(path)) {
                        if entry.starts_with('#') {
                            body.push_str("./");
                        }
                        body.push_str(&entry);
                        body.push('\n');
                    }
                }
            }
            if body == "#EXTM3U\n" || (seen.len() < 2 && !split) {
                continue;
            }
            let raw_name = parts
                .first()
                .and_then(|part| part.album.as_deref())
                .unwrap_or_else(|| folder.rsplit('/').next().unwrap_or(folder));
            let cleaned = sanitize_path_component(raw_name);
            let stem = truncate_component(&cleaned, MAX_PATH_COMPONENT_LEN);
            // Prefix reserved legacy Windows names with an underscore.
            let stem = if is_reserved_playlist_name(&stem) {
                format!("_{stem}")
            } else {
                stem
            };
            let filename = bounded_filename(&device.join(folder), &stem, "", "m3u")?;
            let key = MusicDestinations::key(&format!("{folder}/{filename}"));
            *base_counts.entry(key.clone()).or_insert(0) += 1;
            outputs.push((folder, identity, stem, filename, key, body));
        }
    }

    let mut claimed = HashSet::new();
    for (folder, identity, stem, mut filename, key, body) in outputs {
        let hash = blake3::hash(&serde_json::to_vec(&identity)?).to_hex();
        let suffix = format!(" [{}]", &hash[..16]);
        let suffixed = bounded_filename(&device.join(folder), &stem, &suffix, "m3u");
        if base_counts[&key] > 1 {
            filename = suffixed?;
        } else if let Ok(suffixed) = suffixed {
            let suffixed_path = format!("{folder}/{suffixed}");
            if previous.contains_key(&suffixed_path) || pending.contains_key(&suffixed_path) {
                filename = suffixed;
            }
        }
        let path = format!("{folder}/{filename}");
        anyhow::ensure!(
            claimed.insert(MusicDestinations::key(&path)),
            "Book playlists resolve to the same path"
        );
        validate_owned_manifest_delete_path(device, &path, is_mtp).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            !operations.is_cancelled(operation_id).await,
            "Book playlist reconciliation cancelled"
        );
        let expected = previous.remove(&path);
        let intended = pending.remove(&path);
        reconcile_playlist(
            io,
            &path,
            body.as_bytes(),
            expected.as_deref(),
            intended.as_deref(),
            is_mtp,
            checkpoint,
        )
        .await?;
    }

    let retired: HashSet<_> = previous.keys().chain(pending.keys()).collect();
    for path in retired {
        anyhow::ensure!(
            !operations.is_cancelled(operation_id).await,
            "Book playlist reconciliation cancelled"
        );
        validate_owned_manifest_delete_path(device, path, is_mtp).map_err(anyhow::Error::msg)?;
        if let Some(size) = io.file_length(path).await?
            && size <= MAX_BOOK_PLAYLIST_BYTES
        {
            let actual = playlist_hash(&io.read_file(path).await?);
            if (previous.get(path) == Some(&actual) || pending.get(path) == Some(&actual))
                && let Err(error) = io.delete_file(path).await
                && !is_missing_delete_error(&error)
            {
                return Err(error).context("Cannot remove retired book playlist");
            }
        }
        forget_playlist(checkpoint, path).await?;
    }
    Ok(())
}

fn playlist_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

async fn reconcile_playlist(
    io: &dyn DeviceIO,
    path: &str,
    body: &[u8],
    expected: Option<&str>,
    intended: Option<&str>,
    is_mtp: bool,
    checkpoint: &SyncManifestSession,
) -> Result<()> {
    anyhow::ensure!(
        body.len() as u64 <= MAX_BOOK_PLAYLIST_BYTES,
        "Book playlist exceeds size limit"
    );
    let next = playlist_hash(body);
    let actual = if let Some(size) = io.file_length(path).await? {
        if expected.is_none() && intended.is_none() {
            return Ok(());
        }
        if size > MAX_BOOK_PLAYLIST_BYTES {
            return forget_playlist(checkpoint, path).await;
        }
        let actual = playlist_hash(&io.read_file(path).await?);
        if expected != Some(actual.as_str()) && intended != Some(actual.as_str()) {
            return forget_playlist(checkpoint, path).await;
        }
        Some(actual)
    } else {
        None
    };

    if actual.as_ref() != Some(&next) {
        checkpoint
            .stage(0, |manifest| {
                let exports = &mut manifest.audiobook_exports;
                // A prior pending publication may already have landed. Keep its
                // proven hash as the previous version before recording a new one.
                if let Some(actual) = &actual {
                    exports.playlists.insert(path.to_owned(), actual.clone());
                }
                exports
                    .pending_playlists
                    .insert(path.to_owned(), next.clone());
            })
            .await?;
        checkpoint.flush_now().await?;

        if let Some(actual) = &actual {
            let size = io
                .file_length(path)
                .await?
                .context("Book playlist disappeared before replacement")?;
            if size > MAX_BOOK_PLAYLIST_BYTES
                || playlist_hash(&io.read_file(path).await?) != *actual
            {
                return forget_playlist(checkpoint, path).await;
            }
            io.replace_sidecar(path, body).await?;
        } else if is_mtp {
            anyhow::ensure!(
                io.file_length(path).await?.is_none(),
                "Book playlist destination is occupied"
            );
            io.write_with_verify(path, body).await?;
        } else {
            io.publish_artwork(path, body).await?;
        }
        anyhow::ensure!(
            io.file_length(path).await? == Some(body.len() as u64)
                && playlist_hash(&io.read_file(path).await?) == next,
            "Book playlist verification failed for '{path}'"
        );
    }

    if expected != Some(next.as_str()) || intended.is_some() || actual.as_ref() != Some(&next) {
        checkpoint
            .stage(0, |manifest| {
                let exports = &mut manifest.audiobook_exports;
                exports.playlists.insert(path.to_owned(), next);
                exports.pending_playlists.remove(path);
            })
            .await?;
    }
    Ok(())
}

async fn forget_playlist(checkpoint: &SyncManifestSession, path: &str) -> Result<()> {
    checkpoint
        .stage(0, |manifest| {
            let exports = &mut manifest.audiobook_exports;
            exports.playlists.remove(path);
            exports.pending_playlists.remove(path);
        })
        .await
}

const MAX_BOOK_PLAYLIST_BYTES: u64 = 16 * 1024 * 1024;

fn is_reserved_playlist_name(stem: &str) -> bool {
    let name = stem.split('.').next().unwrap_or(stem).to_ascii_uppercase();
    matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (name.starts_with("COM") || name.starts_with("LPT"))
            && matches!(
                name.get(3..),
                Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
}

#[cfg(test)]
#[test]
fn m4b_chapter_names_preserve_order_with_missing_unsafe_and_repeated_titles() {
    assert_eq!(
        ordered_chapter_names(
            [
                None,
                Some("02 - Opening"),
                Some("../Part"),
                Some("../Part"),
                Some("02 - Opening")
            ]
            .into_iter()
        ),
        [
            "01",
            "02 - Opening",
            "03 - .._Part",
            "04 - .._Part",
            "05 - 02 - Opening"
        ]
    );
    assert_eq!(
        ordered_chapter_names([Some("02 - Opening"), Some("02 - Ending")].into_iter()),
        ["01 - 02 - Opening", "02 - Ending"]
    );
}

#[cfg(test)]
#[test]
fn book_and_chapter_filenames_cap_utf8_bytes_and_normalize_wide_ordinals() {
    let title = "📚".repeat(100);
    let path = bounded_filename(Path::new("Book"), &title, " [hash]", "flac").unwrap();
    assert!(path.len() <= MAX_PATH_COMPONENT_LEN);
    assert!(path.len() > MAX_PATH_COMPONENT_LEN - 4);
    assert!(path.ends_with(" [hash].flac"));
    assert!(
        path[..path.len() - " [hash].flac".len()]
            .chars()
            .all(|c| c == '📚')
    );
    assert_eq!(
        ordered_chapter_names(
            [Some("000000000000000000001 - Opening"), Some("2. Ending")].into_iter()
        ),
        ["01 - Opening", "02. Ending"]
    );
}

#[cfg(test)]
#[test]
fn m4b_keeps_embedded_chapter_numbers_from_zero_or_between_parts() {
    let mut titles = vec![
        "00 - Prologue".to_owned(),
        "01 - Two Men and the Mule".to_owned(),
    ];
    titles.extend((2..=22).map(|number| format!("{number:02} - Chapter")));
    assert_eq!(
        ordered_chapter_names(titles.iter().map(|title| Some(title.as_str()))),
        titles
    );
    assert_eq!(
        ordered_chapter_names([Some("98 - Opening"), Some("100 - Ending")].into_iter()),
        ["098 - Opening", "100 - Ending"]
    );
}
