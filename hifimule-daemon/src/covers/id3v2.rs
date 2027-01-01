//! Changes the pictures of an ID3v2 tag, and not one byte of its other frames.
//! The library would write them all anew, and refuses some that are common in real files.

use super::embedded::tag_length;
use anyhow::{Context, Result, ensure};
use lofty::picture::{MimeType, Picture};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const UNSYNCHRONISED: u8 = 0x80;
const EXTENDED_HEADER: u8 = 0x40;
const FOOTER: u8 = 0x10;

/// What becomes of a picture that is in the tag.
pub enum Change<'a> {
    Keep,
    Replace(&'a Picture),
}

/// Fills `file` with what `original` holds. `changes` are for its pictures, in their order.
pub fn write(
    original: &Path,
    file: &mut File,
    changes: &[Change],
    add: Option<&Picture>,
) -> Result<()> {
    let length = tag_length(original)?;
    let mut source = File::open(original)?;
    // A new tag is written as ID3v2.3, which old players read.
    let (version, old) = match length {
        0 => (3, Vec::new()),
        _ => {
            let mut tag = Vec::new();
            (&source).take(length).read_to_end(&mut tag)?;
            ensure!(tag.len() as u64 == length, "The ID3 tag is incomplete");
            frames(tag)?
        }
    };
    let (mut body, mut changes) = (Vec::new(), changes.iter());
    for whole in old {
        if !whole.starts_with(b"APIC") {
            body.extend(whole);
            continue;
        }
        match changes.next().context("An ID3 picture was not read")? {
            Change::Keep => body.extend(whole),
            Change::Replace(picture) => body.extend(frame(version, picture)?),
        }
    }
    ensure!(changes.next().is_none(), "An ID3 picture was not found");
    if let Some(picture) = add {
        body.extend(frame(version, picture)?);
    }
    file.rewind()?;
    file.set_len(0)?;
    file.write_all(&[b'I', b'D', b'3', version, 0, 0])?;
    file.write_all(&number(body.len(), 7)?)?;
    file.write_all(&body)?;
    source.seek(SeekFrom::Start(length))?;
    std::io::copy(&mut source, file)?;
    Ok(())
}

/// The version of a tag, and its frames with their headers.
fn frames(mut tag: Vec<u8>) -> Result<(u8, Vec<Vec<u8>>)> {
    let (version, flags) = (tag[3], tag[5]);
    ensure!(matches!(version, 3 | 4), "The ID3 version is not handled");
    let mut body = tag.split_off(10);
    if version == 4 && flags & FOOTER != 0 {
        body.truncate(body.len().saturating_sub(10));
    }
    // In ID3v2.4 each frame says it for itself.
    if version == 3 && flags & UNSYNCHRONISED != 0 {
        let mut previous = 0;
        body.retain(|byte| {
            let inserted = previous == 0xff && *byte == 0;
            previous = *byte;
            !inserted
        });
    }
    let size = |at: usize, bits: u32| -> Result<usize> {
        let bytes = body.get(at..at + 4).context("The ID3 tag is incomplete")?;
        Ok(bytes
            .iter()
            .fold(0, |size, byte| (size << bits) | usize::from(*byte)))
    };
    let bits = if version == 4 { 7 } else { 8 };
    let mut at = match flags & EXTENDED_HEADER {
        0 => 0,
        _ if version == 4 => size(0, 7)?,
        _ => size(0, 8)? + 4,
    };
    let mut found = Vec::new();
    // Zeros fill the room that is left.
    while body.len() >= at + 10 && body[at] != 0 {
        let end = at + 10 + size(at + 4, bits)?;
        let whole = body.get(at..end);
        found.push(
            whole
                .context("An ID3 frame is longer than its tag")?
                .to_vec(),
        );
        at = end;
    }
    Ok((version, found))
}

fn number(size: usize, bits: u32) -> Result<[u8; 4]> {
    ensure!(size < 1 << 28, "The ID3 tag would be too large");
    Ok([3, 2, 1, 0].map(|place| (size >> (place * bits)) as u8 & ((1u16 << bits) - 1) as u8))
}

fn frame(version: u8, picture: &Picture) -> Result<Vec<u8>> {
    let format = picture.mime_type().unwrap_or(&MimeType::Jpeg).as_str();
    let text = picture.description().unwrap_or_default();
    let mut body = vec![u8::from(!text.is_ascii())];
    body.extend(format.as_bytes());
    body.extend([0, picture.pic_type().as_u8()]);
    if text.is_ascii() {
        body.extend(text.as_bytes());
        body.push(0);
    } else {
        // UTF-16, which both versions have.
        body.extend([0xff, 0xfe]);
        body.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        body.extend([0, 0]);
    }
    body.extend(picture.data());
    let mut whole = b"APIC".to_vec();
    whole.extend(number(body.len(), if version == 4 { 7 } else { 8 })?);
    whole.extend([0, 0]);
    whole.extend(body);
    Ok(whole)
}

#[cfg(test)]
mod tests {
    use super::super::embedded::tests::{image, tagged};
    use super::*;
    use lofty::picture::PictureType;

    #[test]
    fn other_frames_are_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let cover = image(64, 64, image::ImageFormat::Png);
        for kind in ["mp3-v23", "mp3-v24", "mp3-language", "mp3-v24-unsync"] {
            let source = tagged(dir.path(), kind, &cover);
            let copy = dir.path().join("copy");
            let new = Picture::unchecked(b"new".to_vec())
                .pic_type(PictureType::CoverBack)
                .mime_type(MimeType::Jpeg)
                .description("Arri\u{e8}re")
                .build();
            let mut file = File::create(&copy).unwrap();
            write(&source, &mut file, &[Change::Replace(&new)], None).unwrap();
            let (before, after) = (
                std::fs::read(&source).unwrap(),
                std::fs::read(&copy).unwrap(),
            );
            let picture = |bytes: &[u8]| bytes.windows(4).position(|w| w == b"APIC").unwrap();
            let same = picture(&before);
            assert!(before[10..same] == after[10..picture(&after)], "{kind}");
            let tag = id3::Tag::read_from_path(&copy).unwrap();
            let read = tag.pictures().next().unwrap();
            assert_eq!(
                (read.description.as_str(), &*read.data),
                ("Arri\u{e8}re", &b"new"[..])
            );
            assert_eq!(read.picture_type, id3::frame::PictureType::CoverBack);
            // As many pictures as were announced, or nothing.
            for wrong in [&[][..], &[Change::Keep, Change::Keep]] {
                assert!(write(&source, &mut file, wrong, None).is_err());
            }
        }
    }
}
