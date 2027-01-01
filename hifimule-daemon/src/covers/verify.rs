//! Compares a file whose pictures were rewritten with its original.
//! Nothing here uses the library that did the rewriting: it must not vouch for itself.

use super::embedded::{Kind, kind, tag_length};
use anyhow::{Context, Result, bail, ensure};
use id3::TagLike;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Metadata larger than this is not taken into memory: the file is then left as it was.
const MAX_METADATA: u64 = 128 * 1024 * 1024;

/// Returns how many pictures each file has.
pub fn same_except_pictures(before: &Path, after: &Path) -> Result<(usize, usize)> {
    let format = kind(before)?.context("The audio format is not handled")?;
    ensure!(
        kind(after)? == Some(format),
        "The rewritten file changed format"
    );
    match format {
        Kind::Mp3 => mp3(before, after),
        Kind::Mp4 => mp4(before, after),
        Kind::Flac => flac(before, after),
        Kind::Opus | Kind::Vorbis => ogg(before, after, format),
    }
}

/// The bytes of both files, from the given positions to their ends.
fn same_rest(before: &Path, from: u64, after: &Path, after_from: u64) -> Result<bool> {
    let hash = |path: &Path, from: u64| -> Result<blake3::Hash> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(from))?;
        let mut hasher = blake3::Hasher::new();
        std::io::copy(&mut file, &mut hasher)?;
        Ok(hasher.finalize())
    };
    Ok(hash(before, from)? == hash(after, after_from)?)
}

fn mp3(before: &Path, after: &Path) -> Result<(usize, usize)> {
    let (old, new) = (tag_length(before)?, tag_length(after)?);
    ensure!(
        same_rest(before, old, after, new)?,
        "The audio or the tags at the end changed"
    );
    ensure!(new > 0, "The tag disappeared");
    type Tags = (id3::Tag, (Vec<[u8; 4]>, usize));
    let read = |path| -> Result<Tags> {
        let tag = id3::Tag::read_from_path(path).context("The ID3 tag cannot be read")?;
        Ok((comparable(&tag), frame_ids(path)?))
    };
    let (new, (new_ids, has)) = read(after)?;
    if old == 0 {
        ensure!(new_ids.is_empty(), "Tags appeared");
        return Ok((0, has));
    }
    let (old, (old_ids, had)) = read(before)?;
    ensure!(old.version() == new.version(), "The ID3 version changed");
    // Tag's own equality ignores how often a frame occurs, and frames it could not read.
    ensure!(old_ids == new_ids, "ID3 frames appeared or disappeared");
    // And it only looks for the frames of one side in the other.
    let holds = |tag: &id3::Tag, other: &id3::Tag| tag == other;
    ensure!(
        holds(&old, &new) && holds(&new, &old),
        "The ID3 tags changed"
    );
    Ok((had, has))
}

/// Without pictures, nor the zeros that may end a text: FFmpeg writes them, others do not.
fn comparable(tag: &id3::Tag) -> id3::Tag {
    use id3::{Content, Frame};
    let trim = |text: &mut String| text.truncate(text.trim_end_matches('\0').len());
    let mut kept = id3::Tag::with_version(tag.version());
    for frame in tag.frames().filter(|frame| frame.id() != "APIC") {
        let content = match frame.content().clone() {
            Content::ExtendedText(mut text) => {
                trim(&mut text.value);
                Content::ExtendedText(text)
            }
            Content::Comment(mut comment) => {
                trim(&mut comment.text);
                Content::Comment(comment)
            }
            Content::Lyrics(mut lyrics) => {
                trim(&mut lyrics.text);
                Content::Lyrics(lyrics)
            }
            other => other,
        };
        kept.add_frame(Frame::with_content(frame.id(), content));
    }
    kept
}

/// The names of all frames but pictures, sorted, and how many pictures. ID3v2.3 and 2.4 only.
fn frame_ids(path: &Path) -> Result<(Vec<[u8; 4]>, usize)> {
    let length = tag_length(path)?;
    ensure!(length <= MAX_METADATA, "The ID3 tag is too large");
    let mut tag = Vec::new();
    File::open(path)?.take(length).read_to_end(&mut tag)?;
    ensure!(tag.len() >= 10, "The ID3 tag is incomplete");
    let (version, flags) = (tag[3], tag[5]);
    ensure!(matches!(version, 3 | 4), "The ID3 version is not handled");
    let mut body = tag.split_off(10);
    if version == 4 && flags & 0x10 != 0 {
        body.truncate(body.len().saturating_sub(10));
    }
    if version == 3 && flags & 0x80 != 0 {
        let mut previous = 0;
        body.retain(|byte| {
            let inserted = previous == 0xff && *byte == 0;
            previous = *byte;
            !inserted
        });
    }
    let size = |bytes: &[u8], safe: bool| {
        let shift = if safe { 7 } else { 8 };
        bytes
            .iter()
            .fold(0usize, |size, byte| (size << shift) | usize::from(*byte))
    };
    let mut at = 0;
    if flags & 0x40 != 0 {
        let header = body.get(..4).context("The ID3 tag is incomplete")?;
        at = if version == 4 {
            size(header, true)
        } else {
            size(header, false) + 4
        };
    }
    let (mut ids, mut pictures) = (Vec::new(), 0);
    while let Some(header) = body.get(at..at + 10) {
        if header[0] == 0 {
            break;
        }
        let id: [u8; 4] = header[..4].try_into().unwrap();
        let next = at + 10 + size(&header[4..8], version == 4);
        ensure!(next <= body.len(), "An ID3 frame is longer than its tag");
        if &id == b"APIC" {
            pictures += 1;
        } else {
            ids.push(id);
        }
        at = next;
    }
    ids.sort_unstable();
    Ok((ids, pictures))
}

fn mp4(before: &Path, after: &Path) -> Result<(usize, usize)> {
    ensure!(atoms(before)? == atoms(after)?, "The MP4 structure changed");
    let tags = |path| -> Result<(mp4ameta::Tag, usize)> {
        let mut tag = mp4ameta::Tag::read_from_path(path).context("The MP4 tags cannot be read")?;
        let pictures = tag.data_of(&mp4ameta::Fourcc(*b"covr")).count();
        tag.remove_artworks();
        Ok((tag, pictures))
    };
    let ((old, had), (new, has)) = (tags(before)?, tags(after)?);
    ensure!(old == new, "The MP4 tags or chapters changed");
    same_packets(before, after)?;
    Ok((had, has))
}

/// Every atom but the tags, the free space and the positions, which the audio packets check.
fn atoms(path: &Path) -> Result<Vec<(Vec<[u8; 4]>, blake3::Hash)>> {
    fn walk(
        file: &mut BufReader<File>,
        end: u64,
        parents: &mut Vec<[u8; 4]>,
        found: &mut Vec<(Vec<[u8; 4]>, blake3::Hash)>,
    ) -> Result<()> {
        while file.stream_position()? + 8 <= end {
            let start = file.stream_position()?;
            let mut header = [0; 8];
            file.read_exact(&mut header)?;
            let name: [u8; 4] = header[4..].try_into().unwrap();
            let size = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
                0 => end - start,
                1 => {
                    let mut long = [0; 8];
                    file.read_exact(&mut long)?;
                    u64::from_be_bytes(long)
                }
                size => u64::from(size),
            };
            let next = start
                .checked_add(size)
                .filter(|next| *next <= end && *next >= start + 8)
                .context("An MP4 atom has a wrong size")?;
            parents.push(name);
            match &name {
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"udta" => {
                    walk(file, next, parents, found)?
                }
                b"meta" if parents.iter().any(|parent| parent == b"udta") => {
                    // Apple's is a full atom; QuickTime's has no version.
                    let mut version = [0; 4];
                    file.read_exact(&mut version)?;
                    if version != [0; 4] {
                        file.seek_relative(-4)?;
                    }
                    walk(file, next, parents, found)?;
                }
                // An empty tag gets its handler with its first cover.
                b"free" | b"skip" | b"stco" | b"co64" | b"ilst" => {}
                b"hdlr" if parents.iter().any(|parent| parent == b"meta") => {}
                _ => {
                    let mut hasher = blake3::Hasher::new();
                    let length = next - file.stream_position()?;
                    std::io::copy(&mut file.by_ref().take(length), &mut hasher)?;
                    found.push((parents.clone(), hasher.finalize()));
                }
            }
            parents.pop();
            file.seek(SeekFrom::Start(next))?;
        }
        Ok(())
    }
    let file = File::open(path)?;
    let end = file.metadata()?.len();
    let mut found = Vec::new();
    walk(&mut BufReader::new(file), end, &mut Vec::new(), &mut found)?;
    Ok(found)
}

/// Audio packets as a player would read them: bytes, times and order.
fn same_packets(before: &Path, after: &Path) -> Result<()> {
    let hash = |path: &Path| -> Result<(u64, blake3::Hash)> {
        ffmpeg_next::init()?;
        let mut input = ffmpeg_next::format::input(path)?;
        let (mut count, mut hasher) = (0, blake3::Hasher::new());
        for (stream, packet) in input.packets() {
            if stream.parameters().medium() != ffmpeg_next::media::Type::Audio {
                continue;
            }
            count += 1;
            let data = packet.data().unwrap_or_default();
            hasher.update(
                format!(
                    "{}|{:?}|{:?}|{}|{}|",
                    stream.index(),
                    packet.pts(),
                    packet.dts(),
                    packet.duration(),
                    data.len()
                )
                .as_bytes(),
            );
            hasher.update(data);
        }
        Ok((count, hasher.finalize()))
    };
    let old = hash(before)?;
    ensure!(
        old.0 > 0 && old == hash(after)?,
        "The audio packets changed"
    );
    Ok(())
}

/// Vendor, comments in order without pictures, and what follows them.
#[derive(Debug, PartialEq)]
struct Comments {
    vendor: Vec<u8>,
    items: Vec<Vec<u8>>,
    rest: Vec<u8>,
}

fn comments(mut bytes: &[u8]) -> Result<(Comments, usize)> {
    fn take<'a>(bytes: &mut &'a [u8], length: usize) -> Result<&'a [u8]> {
        let (taken, rest) = bytes
            .split_at_checked(length)
            .context("The comments are incomplete")?;
        *bytes = rest;
        Ok(taken)
    }
    fn number(bytes: &mut &[u8]) -> Result<usize> {
        Ok(u32::from_le_bytes(take(bytes, 4)?.try_into().unwrap()) as usize)
    }
    let length = number(&mut bytes)?;
    let vendor = take(&mut bytes, length)?.to_vec();
    let (mut items, mut pictures) = (Vec::new(), 0);
    for _ in 0..number(&mut bytes)? {
        let length = number(&mut bytes)?;
        let item = take(&mut bytes, length)?;
        const PICTURE: &[u8] = b"METADATA_BLOCK_PICTURE=";
        if !item
            .get(..PICTURE.len())
            .is_some_and(|key| key.eq_ignore_ascii_case(PICTURE))
        {
            items.push(item.to_vec());
        } else {
            pictures += 1;
        }
    }
    let end = bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |i| i + 1);
    let rest = bytes[..end].to_vec();
    let kept = Comments {
        vendor,
        items,
        rest,
    };
    Ok((kept, pictures))
}

fn flac(before: &Path, after: &Path) -> Result<(usize, usize)> {
    type Blocks = (Vec<u8>, Vec<(u8, Vec<u8>)>, Option<Comments>, u64, usize);
    let read = |path: &Path| -> Result<Blocks> {
        let start = tag_length(path)?;
        ensure!(start <= MAX_METADATA, "The metadata is too large");
        let mut file = BufReader::new(File::open(path)?);
        let mut leading = vec![0; start as usize + 4];
        file.read_exact(&mut leading)?;
        let (mut blocks, mut found, mut total) = (Vec::new(), None, 0);
        let mut pictures = 0;
        loop {
            let mut header = [0; 4];
            file.read_exact(&mut header)?;
            let length = u32::from_be_bytes([0, header[1], header[2], header[3]]);
            total += u64::from(length);
            ensure!(total <= MAX_METADATA, "The metadata is too large");
            let mut block = vec![0; length as usize];
            file.read_exact(&mut block)?;
            match header[0] & 0x7f {
                1 => {}
                6 => pictures += 1,
                4 if found.is_none() => {
                    let (kept, more) = comments(&block)?;
                    found = Some(kept);
                    pictures += more;
                }
                kind => blocks.push((kind, block)),
            }
            if header[0] & 0x80 != 0 {
                break;
            }
        }
        Ok((leading, blocks, found, file.stream_position()?, pictures))
    };
    let (old, new) = (read(before)?, read(after)?);
    ensure!(
        old.0 == new.0 && old.1 == new.1,
        "The FLAC metadata changed"
    );
    match (old.2, new.2) {
        (old, new) if old == new => {}
        // A cover needs this block: it may appear, empty.
        (None, Some(new)) if new.items.is_empty() => {}
        _ => bail!("The FLAC comments changed"),
    }
    ensure!(
        same_rest(before, old.3, after, new.3)?,
        "The FLAC audio changed"
    );
    Ok((old.4, new.4))
}

fn ogg(before: &Path, after: &Path, format: Kind) -> Result<(usize, usize)> {
    let (headers, signature): (usize, &[u8]) = match format {
        Kind::Opus => (2, b"OpusTags"),
        _ => (3, b"\x03vorbis"),
    };
    type Parts = (Vec<Vec<u8>>, (Comments, usize), blake3::Hash);
    let read = |path: &Path| -> Result<Parts> {
        let mut file = BufReader::new(File::open(path)?);
        let (mut packets, mut open) = (Vec::new(), Vec::new());
        let (mut total, mut hasher) = (0, blake3::Hasher::new());
        loop {
            let mut header = [0; 27];
            match file.read_exact(&mut header) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error.into()),
            }
            ensure!(&header[..4] == b"OggS", "The Ogg pages are damaged");
            let mut sizes = vec![0; usize::from(header[26])];
            file.read_exact(&mut sizes)?;
            let mut body = vec![0; sizes.iter().map(|size| usize::from(*size)).sum()];
            file.read_exact(&mut body)?;
            if packets.len() == headers {
                // Page numbers and checksums follow the number of header pages.
                hasher.update(&header[..18]);
                hasher.update(&sizes);
                hasher.update(&body);
                continue;
            }
            total += body.len() as u64;
            ensure!(total <= MAX_METADATA, "The metadata is too large");
            let mut body = body.as_slice();
            for size in sizes {
                ensure!(packets.len() < headers, "Audio begins inside the headers");
                let (part, rest) = body.split_at(usize::from(size));
                open.extend_from_slice(part);
                body = rest;
                if size < 255 {
                    packets.push(std::mem::take(&mut open));
                }
            }
        }
        ensure!(packets.len() == headers, "The Ogg headers are incomplete");
        let tags = packets.remove(1);
        let tags = tags
            .strip_prefix(signature)
            .context("The Ogg comments are missing")?;
        Ok((packets, comments(tags)?, hasher.finalize()))
    };
    let (old, new) = (read(before)?, read(after)?);
    ensure!(old.0 == new.0, "The Ogg headers changed");
    ensure!(old.1.0 == new.1.0, "The Ogg comments changed");
    ensure!(old.2 == new.2, "The Ogg audio changed");
    same_packets(before, after)?;
    Ok((old.1.1, new.1.1))
}
