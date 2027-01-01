//! The pictures inside an audio file.

use super::id3v2::{self, Change};
use super::picture;
use super::verify::same_except_pictures;
use anyhow::{Context, Result, ensure};
use lofty::TextEncoding;
use lofty::config::{GlobalOptions, ParseOptions, WriteOptions, apply_global_options};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::{AttachedPictureFrame, Frame, Id3v2Tag, Id3v2Version};
use lofty::mp4::{Atom, AtomData, AtomIdent, DataType, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::tag::VorbisComments;
use lofty::ogg::{OggPictureStorage, OpusFile, VorbisFile};
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::tag::TagExt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Mp3,
    Mp4,
    Flac,
    Opus,
    Vorbis,
}

/// The length of the ID3v2 tag a file begins with, 0 without one.
pub(super) fn tag_length(path: &Path) -> Result<u64> {
    let mut header = [0; 10];
    let mut file = File::open(path)?;
    if file.read_exact(&mut header).is_err() || &header[..3] != b"ID3" {
        return Ok(0);
    }
    let size = header[6..]
        .iter()
        .fold(0, |size, byte| (size << 7) | u64::from(byte & 0x7f));
    let footer = if header[5] & 0x10 != 0 { 10 } else { 0 };
    Ok(10 + size + footer)
}

/// Judged by content: staged files have no reliable name.
pub(super) fn kind(path: &Path) -> Result<Option<Kind>> {
    let tagged = tag_length(path)?;
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(tagged))?;
    let mut start = Vec::new();
    file.take(64).read_to_end(&mut start)?;
    let mpeg = |bytes: &[u8]| {
        bytes.len() > 2
            && bytes[0] == 0xff
            && bytes[1] & 0xe0 == 0xe0
            && bytes[1] & 0x06 != 0
            && bytes[2] & 0xf0 != 0xf0
    };
    Ok(if start.starts_with(b"fLaC") {
        Some(Kind::Flac)
    } else if start.starts_with(b"OggS") {
        let packet = start
            .get(26)
            .and_then(|count| start.get(27 + usize::from(*count)..))
            .unwrap_or_default();
        if packet.starts_with(b"OpusHead") {
            Some(Kind::Opus)
        } else if packet.starts_with(b"\x01vorbis") {
            Some(Kind::Vorbis)
        } else {
            None
        }
    } else if start.get(4..8) == Some(b"ftyp") {
        Some(Kind::Mp4)
    } else if mpeg(&start) || (tagged > 0 && start.first() == Some(&0)) {
        // Some taggers leave space between the tag and the audio.
        Some(Kind::Mp3)
    } else {
        None
    })
}

pub struct Pictures {
    pub total: usize,
    /// Those to make smaller. They are not decoded here: some may turn out to be broken.
    pub too_big: usize,
    /// Those that stay as they are: broken, over the limits, or of another type.
    pub unreadable: usize,
    /// An ID3v2.2 tag, which cannot be written.
    pub old_tag: bool,
}

/// None: a format whose pictures are not handled.
pub fn inspect(path: &Path, max: u32) -> Result<Option<Pictures>> {
    let Some((_, audio)) = Audio::open(path, false)? else {
        return Ok(None);
    };
    let mut found = Pictures {
        total: 0,
        too_big: 0,
        unreadable: 0,
        old_tag: matches!(&audio, Audio::Mp3(audio)
            if audio.id3v2().is_some_and(|tag| tag.original_version() == Id3v2Version::V2)),
    };
    for picture in audio.pictures() {
        found.total += 1;
        match picture::dimensions(picture.data()) {
            Ok((width, height)) => found.too_big += usize::from(width > max || height > max),
            Err(_) => found.unreadable += 1,
        }
    }
    Ok(Some(found))
}

/// Writes `copy`, with `add` as front cover if given.
/// Returns how many pictures could not be read, and were kept as they are.
/// Err, and no `copy` left, if anything else would differ, or once `stop` is set.
pub fn rewrite(
    source: &Path,
    copy: &Path,
    max: u32,
    add: Option<&[u8]>,
    stop: &AtomicBool,
) -> Result<usize> {
    let go_on = || {
        ensure!(!stop.load(Ordering::Relaxed), "Cancelled");
        Ok(())
    };
    let write = || -> Result<usize> {
        std::fs::copy(source, copy)?;
        let (mut file, mut audio) =
            Audio::open(copy, true)?.context("The audio format is not handled")?;
        let (mut changed, mut unreadable) = (add.is_some(), 0);
        audio.change(|old| {
            go_on().ok()?;
            match picture::reduce(old.data(), max) {
                Ok(small) => {
                    changed |= small.is_some();
                    Some(picture_like(small?, old.pic_type(), old.description()))
                }
                Err(_) => {
                    unreadable += 1;
                    None
                }
            }
        });
        go_on()?;
        if !changed {
            return Ok(unreadable);
        }
        if let Some(cover) = add {
            audio.add(picture_like(cover.to_vec(), PictureType::CoverFront, None));
        }
        let wanted = audio.hashes();
        audio.save(&mut file, source)?;
        drop(file);
        go_on()?;
        let (before, after) = same_except_pictures(source, copy)?;
        ensure!(
            after == before + usize::from(add.is_some()),
            "A picture was lost"
        );
        go_on()?;
        let (_, written) = Audio::open(copy, false)?.context("The copy cannot be read")?;
        ensure!(
            written.hashes() == wanted,
            "The pictures were not written as they should be"
        );
        Ok(unreadable)
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(copy);
    }
    result
}

fn picture_like(bytes: Vec<u8>, kind: PictureType, description: Option<&str>) -> Picture {
    let format = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Png) => MimeType::Png,
        _ => MimeType::Jpeg,
    };
    let picture = Picture::unchecked(bytes).pic_type(kind).mime_type(format);
    match description {
        Some(text) => picture.description(text.to_owned()).build(),
        None => picture.build(),
    }
}

/// The library reads these formats whole.
const MAX_IN_MEMORY: u64 = 512 * 1024 * 1024;

/// The library's own type for each format: its common one loses tags.
// There is only ever one, for as long as a file is rewritten.
#[allow(clippy::large_enum_variant)]
enum Audio {
    Mp3(MpegFile),
    Mp4(Mp4File),
    Flac(FlacFile),
    Opus(OpusFile),
    Vorbis(VorbisFile),
}

impl Audio {
    fn open(path: &Path, to_write: bool) -> Result<Option<(File, Self)>> {
        let Some(kind) = kind(path)? else {
            return Ok(None);
        };
        let mut file = File::options().read(true).write(to_write).open(path)?;
        if !matches!(kind, Kind::Mp3 | Kind::Flac) {
            ensure!(
                file.metadata()?.len() <= MAX_IN_MEMORY,
                "The file is too large to change its cover"
            );
        }
        // Kept per thread by the library. In Ogg files pictures are a third larger.
        apply_global_options(GlobalOptions::new().allocation_limit(2 * picture::MAX_BYTES));
        let options = ParseOptions::new()
            .read_properties(false)
            .implicit_conversions(false);
        let audio = match kind {
            Kind::Mp3 => Self::Mp3(MpegFile::read_from(&mut file, options)?),
            Kind::Mp4 => Self::Mp4(Mp4File::read_from(&mut file, options)?),
            Kind::Flac => Self::Flac(FlacFile::read_from(&mut file, options)?),
            Kind::Opus => Self::Opus(OpusFile::read_from(&mut file, options)?),
            Kind::Vorbis => Self::Vorbis(VorbisFile::read_from(&mut file, options)?),
        };
        file.rewind()?;
        Ok(Some((file, audio)))
    }

    fn pictures(&self) -> Vec<&Picture> {
        match self {
            Self::Mp3(audio) => audio
                .id3v2()
                .into_iter()
                .flatten()
                .filter_map(|frame| match frame {
                    Frame::Picture(frame) => Some(frame.picture.as_ref()),
                    _ => None,
                })
                .collect(),
            Self::Mp4(audio) => audio
                .ilst()
                .and_then(|tag| tag.pictures())
                .map(|pictures| pictures.collect())
                .unwrap_or_default(),
            Self::Flac(audio) => audio
                .vorbis_comments()
                .map_or(&[][..], |tag| tag.pictures())
                .iter()
                .chain(audio.pictures())
                .map(|(picture, _)| picture)
                .collect(),
            Self::Opus(audio) => listed_in(audio.vorbis_comments()),
            Self::Vorbis(audio) => listed_in(audio.vorbis_comments()),
        }
    }

    /// The pictures' bytes, whatever their order.
    fn hashes(&self) -> Vec<[u8; 32]> {
        let pictures = self.pictures().into_iter();
        let mut hashes: Vec<_> = pictures
            .map(|picture| *blake3::hash(picture.data()).as_bytes())
            .collect();
        hashes.sort_unstable();
        hashes
    }

    fn change(&mut self, mut new: impl FnMut(&Picture) -> Option<Picture>) {
        match self {
            Self::Mp3(audio) => {
                if let Some(tag) = audio.id3v2_mut() {
                    tag.retain_mut(|frame| {
                        if let Frame::Picture(frame) = frame
                            && let Some(picture) = new(&frame.picture)
                        {
                            frame.picture = picture.into();
                        }
                        true
                    });
                }
            }
            Self::Mp4(audio) => {
                let Some(tag) = audio.ilst_mut() else { return };
                let pictures: Vec<_> = tag
                    .pictures()
                    .into_iter()
                    .flatten()
                    .map(|old| new(old).unwrap_or_else(|| old.clone()))
                    .collect();
                tag.remove_pictures();
                for picture in pictures {
                    tag.insert_picture(picture);
                }
            }
            Self::Flac(audio) => {
                if let Some(tag) = audio.vorbis_comments_mut() {
                    change_in(tag, &mut new);
                }
                change_in(audio, &mut new);
            }
            Self::Opus(audio) => change_in(audio.vorbis_comments_mut(), &mut new),
            Self::Vorbis(audio) => change_in(audio.vorbis_comments_mut(), &mut new),
        }
    }

    fn add(&mut self, cover: Picture) {
        fn push(tag: &mut impl OggPictureStorage, cover: Picture) {
            let about = PictureInformation::from_picture(&cover).unwrap_or_default();
            tag.set_picture(usize::MAX, cover, about);
        }
        match self {
            Self::Mp3(audio) => {
                if audio.id3v2().is_none() {
                    audio.set_id3v2(Id3v2Tag::new());
                }
                if let Some(tag) = audio.id3v2_mut() {
                    let frame = AttachedPictureFrame::new(TextEncoding::Latin1, cover);
                    tag.insert(Frame::Picture(frame));
                }
            }
            Self::Mp4(audio) => {
                if audio.ilst().is_none() {
                    audio.set_ilst(Ilst::new());
                }
                if let Some(tag) = audio.ilst_mut() {
                    tag.insert_picture(cover);
                }
            }
            Self::Flac(audio) => push(audio, cover),
            Self::Opus(audio) => push(audio.vorbis_comments_mut(), cover),
            Self::Vorbis(audio) => push(audio.vorbis_comments_mut(), cover),
        }
    }

    /// `original` is the file as it was: `file` holds a copy of it.
    fn save(self, file: &mut File, original: &Path) -> Result<()> {
        let options = WriteOptions::new().preferred_padding(0);
        match self {
            Self::Mp3(audio) => {
                let changed = Self::Mp3(audio);
                let (_, before) =
                    Self::open(original, false)?.context("The audio format is not handled")?;
                let (old, new) = (before.pictures(), changed.pictures());
                ensure!(old.len() <= new.len(), "A picture was lost");
                let (kept, added) = new.split_at(old.len());
                let changes: Vec<_> = (old.iter().zip(kept))
                    .map(|(old, new)| match old.data() == new.data() {
                        true => Change::Keep,
                        false => Change::Replace(new),
                    })
                    .collect();
                id3v2::write(original, file, &changes, added.first().copied())?;
            }
            Self::Mp4(mut audio) => {
                let tag = audio.remove_ilst().context("There is no tag to write")?;
                let tag = with_original_numbers(tag, original)?;
                // In one go, it would fill the room of the old cover with padding.
                Ilst::new().save_to(file, options)?;
                file.rewind()?;
                tag.save_to(file, options)?;
            }
            Self::Flac(mut audio) => {
                // The library cannot write an ID3 tag in a FLAC file. It stays in place.
                audio.remove_id3v2();
                audio.save_to(file, options)?;
            }
            Self::Opus(audio) => audio.save_to(file, options)?,
            Self::Vorbis(audio) => audio.save_to(file, options)?,
        }
        Ok(())
    }
}

fn listed_in(tag: &VorbisComments) -> Vec<&Picture> {
    tag.pictures().iter().map(|(picture, _)| picture).collect()
}

fn change_in(tag: &mut impl OggPictureStorage, new: &mut impl FnMut(&Picture) -> Option<Picture>) {
    for index in 0..tag.pictures().len() {
        if let Some(picture) = new(&tag.pictures()[index].0) {
            let about = PictureInformation::from_picture(&picture).unwrap_or_default();
            tag.set_picture(index, picture, about);
        }
    }
}

/// The library widens numbers: a tempo of two bytes would be written on four.
fn with_original_numbers(tag: Ilst, path: &Path) -> Result<Ilst> {
    let original = mp4ameta::Tag::read_from_path(path)?;
    let mut restored = Ilst::new();
    for atom in tag {
        let ident = match atom.ident() {
            AtomIdent::Fourcc(name) => mp4ameta::DataIdent::Fourcc(mp4ameta::Fourcc(*name)),
            AtomIdent::Freeform { mean, name } => mp4ameta::DataIdent::Freeform {
                mean: mean.to_string().into(),
                name: name.to_string().into(),
            },
        };
        let owned = match atom.ident() {
            AtomIdent::Fourcc(name) => AtomIdent::Fourcc(*name),
            AtomIdent::Freeform { mean, name } => AtomIdent::Freeform {
                mean: mean.to_string().into(),
                name: name.to_string().into(),
            },
        };
        let mut numbers = original.data_of(&ident);
        let data = atom
            .into_data()
            .map(|value| {
                let (code, bytes) = match numbers.next() {
                    Some(mp4ameta::Data::BeSigned(bytes)) => (DataType::BeSignedInteger, bytes),
                    Some(mp4ameta::Data::Reserved(bytes)) => (DataType::Reserved, bytes),
                    Some(mp4ameta::Data::Unknown { code: 22, data }) => {
                        (DataType::BeUnsignedInteger, data)
                    }
                    _ => return value,
                };
                match value {
                    AtomData::SignedInteger(_)
                    | AtomData::UnsignedInteger(_)
                    | AtomData::Bool(_) => AtomData::Unknown {
                        code,
                        data: bytes.clone(),
                    },
                    value => value,
                }
            })
            .collect();
        if let Some(atom) = Atom::from_collection(owned, data) {
            restored.insert(atom);
        }
    }
    Ok(restored)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    fn rewrite(source: &Path, copy: &Path, max: u32, add: Option<&[u8]>) -> Result<usize> {
        super::rewrite(source, copy, max, add, &AtomicBool::new(false))
    }

    pub(crate) const ORDINARY: [&str; 12] = [
        "mp3-v23",
        "mp3-v24",
        "mp3-popm",
        "mp3-gap",
        "mp3-language",
        "mp3-v23-unsync",
        "mp3-v24-unsync",
        "m4a",
        "m4b-chapters",
        "flac",
        "vorbis",
        "opus",
    ];
    pub(crate) fn image(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
        let picture = image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x * 7) as u8, (y * 5) as u8, (x ^ y) as u8])
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::from(picture)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    fn frame(version: u8, id: &str, body: &[u8]) -> Vec<u8> {
        let mut out = id.as_bytes().to_vec();
        let size = body.len() as u32;
        match version {
            2 => out.extend_from_slice(&size.to_be_bytes()[1..]),
            3 => out.extend_from_slice(&size.to_be_bytes()),
            _ => out.extend_from_slice(&synchsafe(size)),
        }
        if version > 2 {
            out.extend_from_slice(&[0, 0]);
        }
        out.extend_from_slice(body);
        out
    }

    fn synchsafe(size: u32) -> [u8; 4] {
        [21, 14, 7, 0].map(|shift| ((size >> shift) & 0x7f) as u8)
    }

    /// Keeps players from taking two bytes of a tag for the beginning of audio.
    fn unsynchronised(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for (at, byte) in bytes.iter().enumerate() {
            out.push(*byte);
            let next = bytes.get(at + 1);
            if *byte == 0xff && next.is_none_or(|next| *next == 0 || *next >= 0xe0) {
                out.push(0);
            }
        }
        out
    }

    fn id3v2(version: u8, kind: &str, cover: &[u8]) -> Vec<u8> {
        let counter = kind != "mp3-popm";
        // Seen in real files.
        let languages = match kind {
            "mp3-language" => [b"\0\0\0", b"\0WC"],
            _ => [b"eng"; 2],
        };
        // ID3v2.3 as most taggers write it: UTF-16. ID3v2.4: UTF-8.
        let text = |prefix: &str, value: &str| {
            let encode = |text: &str| -> Vec<u8> {
                if version == 4 {
                    return text.as_bytes().to_vec();
                }
                let mut out = vec![0xff, 0xfe];
                out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
                out
            };
            let mut body = vec![if version == 4 { 3 } else { 1 }];
            if !prefix.is_empty() {
                body.extend(encode(prefix));
                body.extend(if version == 4 { &[0][..] } else { &[0, 0] });
            }
            body.extend(encode(value));
            body
        };
        let comment = |language: &[u8], text: &[u8]| [b"\0", language, text].concat();
        let mut frames = if version == 2 {
            let mut picture = b"\0PNG\x03front\0".to_vec();
            picture.extend_from_slice(cover);
            vec![
                frame(2, "TT2", &text("", "Été")),
                frame(2, "TP1", &text("", "Artist")),
                frame(2, "PIC", &picture),
            ]
        } else {
            let mut picture = b"\0image/png\0\x03front\0".to_vec();
            picture.extend_from_slice(cover);
            let mut chapter = b"one\0".to_vec();
            chapter.extend(
                [0u32, 250, u32::MAX, u32::MAX]
                    .map(u32::to_be_bytes)
                    .concat(),
            );
            chapter.extend(frame(version, "TIT2", &text("", "Chapter one")));
            let mut rating = b"rater@example.org\0\xc4".to_vec();
            if counter {
                rating.extend([0, 0, 0, 7]);
            }
            vec![
                frame(version, "TIT2", &text("", "Été")),
                frame(version, "TPE1", &text("", "Artist")),
                frame(version, "TRCK", b"\x003/12"),
                frame(version, "TCON", b"\0(17)"),
                frame(
                    version,
                    if version == 4 { "TDRC" } else { "TYER" },
                    b"\x002001",
                ),
                frame(version, "TXXX", &text("replaygain_track_gain", "-7.1 dB")),
                frame(version, "TXXX", &text("custom", "kept")),
                frame(version, "COMM", &comment(languages[0], b"about\0A comment")),
                // FFmpeg ends these with a zero.
                frame(version, "TXXX", b"\0ffmpeg\0ended\0"),
                frame(version, "COMM", &comment(languages[1], b"ffmpeg\0Ended\0")),
                frame(version, "POPM", &rating),
                frame(version, "PRIV", b"example.org\0\x01\x02\xff\x00"),
                frame(version, "CTOC", b"toc\0\x03\x01one\0"),
                frame(version, "CHAP", &chapter),
                frame(version, "XYZW", b"unknown"),
                frame(version, "APIC", &picture),
            ]
        };
        if cover.is_empty() {
            frames.pop();
        }
        let unsync = kind.ends_with("unsync");
        if unsync && version == 4 {
            for whole in &mut frames {
                let (head, body) = whole.split_at(10);
                let mut inner = synchsafe(body.len() as u32).to_vec();
                inner.extend(unsynchronised(body));
                let mut changed = frame(4, std::str::from_utf8(&head[..4]).unwrap(), &inner);
                changed[9] = 3;
                *whole = changed;
            }
        }
        let mut frames = frames.concat();
        if unsync && version == 3 {
            frames = unsynchronised(&frames);
        }
        let mut tag = vec![b'I', b'D', b'3', version, 0, if unsync { 0x80 } else { 0 }];
        tag.extend(synchsafe(frames.len() as u32 + 64));
        tag.extend(frames);
        tag.extend([0; 64]);
        tag
    }

    fn ape() -> Vec<u8> {
        let mut item = 4u32.to_le_bytes().to_vec();
        item.extend([0; 4]);
        item.extend_from_slice(b"Mood\0Calm");
        let ends = |flags: u32| {
            let mut end = b"APETAGEX".to_vec();
            for value in [2000, item.len() as u32 + 32, 1, flags, 0, 0] {
                end.extend(u32::to_le_bytes(value));
            }
            end
        };
        [ends(0xa000_0000), item.clone(), ends(0x8000_0000)].concat()
    }

    fn id3v1() -> Vec<u8> {
        let mut tag = b"TAGTitle".to_vec();
        tag.resize(128, 0);
        tag
    }

    /// An audio file with many kinds of tags and, unless `cover` is empty, a front cover.
    pub(crate) fn tagged(dir: &Path, kind: &str, cover: &[u8]) -> PathBuf {
        let path = dir.join(format!("{kind}.staged"));
        let fixture = |name: &str| {
            let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
            std::fs::copy(from.join(name), &path).unwrap();
        };
        let picture = || {
            Picture::unchecked(cover.to_vec())
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Png)
                .description("front")
                .build()
        };
        match kind {
            _ if kind.starts_with("mp3") => {
                let version = match kind {
                    "mp3-v22" => 2,
                    "mp3-v24" | "mp3-v24-unsync" => 4,
                    _ => 3,
                };
                fixture("generated-seek-mp3.mp3");
                let audio = std::fs::read(&path).unwrap();
                let audio = &audio[tag_length(&path).unwrap() as usize..];
                let tag = id3v2(version, kind, cover);
                // Further than the library looks for the audio.
                let gap = vec![0; if kind == "mp3-gap" { 3000 } else { 0 }];
                std::fs::write(&path, [&tag, &gap, audio, &ape(), &id3v1()].concat()).unwrap();
            }
            "m4a" | "m4b-chapters" => {
                fixture(if kind == "m4a" {
                    "generated-seek-aac.m4a"
                } else {
                    "audiobookshelf/tags/chapters-faststart.m4a"
                });
                use mp4ameta::{Data, Fourcc, FreeformIdent};
                let mut tag = mp4ameta::Tag::read_from_path(&path).unwrap();
                tag.set_title("Été");
                tag.add_artist("One");
                tag.add_artist("Two");
                tag.set_bpm(120);
                tag.set_track(3, 12);
                tag.set_data(Fourcc(*b"rtng"), Data::BeSigned(vec![2]));
                tag.set_data(Fourcc(*b"cpil"), Data::BeSigned(vec![0, 1]));
                tag.set_data(Fourcc(*b"pgap"), Data::Reserved(vec![1]));
                tag.set_data(Fourcc(*b"gnre"), Data::Reserved(vec![0, 18]));
                tag.set_data(
                    FreeformIdent::new_static("com.apple.iTunes", "RATING"),
                    Data::Utf8("80".into()),
                );
                if !cover.is_empty() {
                    tag.set_artwork(mp4ameta::Img::png(cover.to_vec()));
                }
                tag.write_to_path(&path).unwrap();
            }
            "flac" | "vorbis" | "opus" => {
                fixture(match kind {
                    "flac" => "generated-seek-flac.flac",
                    "vorbis" => "generated-vorbis.ogg",
                    _ => "generated-seek-opus.oga",
                });
                use lofty::{flac::FlacFile, ogg::OpusFile, ogg::VorbisFile};
                let mut tags = lofty::ogg::tag::VorbisComments::new();
                for (key, value) in [
                    ("TITLE", "Été"),
                    ("ARTIST", "One"),
                    ("ARTIST", "Two"),
                    ("X-UNKNOWN", "kept = yes"),
                ] {
                    tags.push(key.into(), value.into());
                }
                let mut file = File::options().read(true).write(true).open(&path).unwrap();
                let (parse, write) = (ParseOptions::new(), WriteOptions::new());
                macro_rules! save {
                    ($type:ident, $pictures:expr) => {{
                        let mut audio = $type::read_from(&mut file, parse).unwrap();
                        audio.set_vorbis_comments(tags);
                        if !cover.is_empty() {
                            let info = PictureInformation::from_picture(&picture());
                            $pictures(&mut audio)
                                .insert_picture(picture(), Some(info.unwrap_or_default()))
                                .unwrap();
                        }
                        file.rewind().unwrap();
                        audio.save_to(&mut file, write).unwrap();
                    }};
                }
                match kind {
                    "flac" => save!(FlacFile, |audio| audio),
                    "vorbis" => save!(VorbisFile, VorbisFile::vorbis_comments_mut),
                    _ => save!(OpusFile, OpusFile::vorbis_comments_mut),
                }
            }
            _ => panic!("unknown kind {kind}"),
        }
        path
    }

    /// Type, description and bytes of every picture, read without our code.
    fn pictures(path: &Path) -> Vec<(PictureType, String, Vec<u8>)> {
        apply_global_options(GlobalOptions::new().allocation_limit(64 * 1024 * 1024));
        let mut file = File::open(path).unwrap();
        let parse = ParseOptions::new();
        let owned: Vec<Picture> = match kind(path).unwrap().unwrap() {
            Kind::Mp3 => lofty::mpeg::MpegFile::read_from(&mut file, parse)
                .unwrap()
                .id3v2()
                .unwrap()
                .into_iter()
                .filter_map(|frame| match frame {
                    Frame::Picture(frame) => Some(frame.picture.clone().into_owned()),
                    _ => None,
                })
                .collect(),
            Kind::Mp4 => lofty::mp4::Mp4File::read_from(&mut file, parse)
                .unwrap()
                .ilst()
                .unwrap()
                .pictures()
                .map(|pictures| pictures.cloned().collect())
                .unwrap_or_default(),
            Kind::Flac => {
                let file = lofty::flac::FlacFile::read_from(&mut file, parse).unwrap();
                file.pictures().iter().map(|(p, _)| p.clone()).collect()
            }
            Kind::Vorbis => {
                let file = lofty::ogg::VorbisFile::read_from(&mut file, parse).unwrap();
                let tag = file.vorbis_comments();
                tag.pictures().iter().map(|(p, _)| p.clone()).collect()
            }
            Kind::Opus => {
                let file = lofty::ogg::OpusFile::read_from(&mut file, parse).unwrap();
                let tag = file.vorbis_comments();
                tag.pictures().iter().map(|(p, _)| p.clone()).collect()
            }
        };
        owned
            .into_iter()
            .map(|p| {
                let text = p.description().unwrap_or_default().to_owned();
                (p.pic_type(), text, p.into_data())
            })
            .collect()
    }

    fn large() -> Vec<u8> {
        image(600, 600, image::ImageFormat::Png)
    }

    fn size(bytes: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory(bytes).unwrap();
        (image.width(), image.height())
    }

    #[test]
    fn reduces_covers_in_every_format() {
        let dir = tempfile::tempdir().unwrap();
        for kind in ORDINARY {
            let source = tagged(dir.path(), kind, &large());
            let copy = dir.path().join("copy");
            let found = inspect(&source, 128).unwrap().unwrap();
            assert_eq!((found.total, found.too_big, found.unreadable), (1, 1, 0));
            rewrite(&source, &copy, 128, None).unwrap_or_else(|error| panic!("{kind}: {error:#}"));
            let (before, after) = (pictures(&source), pictures(&copy));
            assert_eq!(after.len(), 1, "{kind}");
            assert_eq!(size(&after[0].2), (128, 128), "{kind}");
            assert_eq!(
                (&after[0].0, &after[0].1),
                (&before[0].0, &before[0].1),
                "{kind}"
            );
            assert!(copy.metadata().unwrap().len() < source.metadata().unwrap().len() - 10_000);
            std::fs::remove_file(copy).unwrap();
        }
    }

    #[test]
    fn keeps_secondary_pictures() {
        let dir = tempfile::tempdir().unwrap();
        let back = image(100, 100, image::ImageFormat::Png);
        for kind in ORDINARY {
            let source = tagged(dir.path(), kind, &large());
            let both = dir.path().join("both");
            // The first picture is added at the largest size, so nothing else moves.
            rewrite(&source, &both, 1024, Some(&back)).unwrap();
            let copy = dir.path().join("copy");
            rewrite(&both, &copy, 128, None).unwrap();
            let after: Vec<_> = pictures(&copy).into_iter().map(|p| p.2).collect();
            assert_eq!(after.len(), 2, "{kind}");
            assert!(after.contains(&back), "{kind}");
            assert!(after.iter().any(|p| size(p) == (128, 128)), "{kind}");
            std::fs::remove_file(copy).unwrap();
            std::fs::remove_file(both).unwrap();
        }
    }

    #[test]
    fn adds_a_cover() {
        let dir = tempfile::tempdir().unwrap();
        let cover = image(128, 128, image::ImageFormat::Jpeg);
        let untagged = dir.path().join("untagged");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        std::fs::copy(fixtures.join("audiobookshelf/tags/untagged.mp3"), &untagged).unwrap();
        let bare_flac = dir.path().join("bare-flac");
        std::fs::copy(fixtures.join("generated-seek-flac.flac"), &bare_flac).unwrap();
        let bare_mp4 = dir.path().join("bare-mp4");
        std::fs::copy(fixtures.join("generated-seek-aac.m4a"), &bare_mp4).unwrap();
        let sources = ORDINARY
            .into_iter()
            .map(|kind| tagged(dir.path(), kind, &[]))
            .chain([untagged, bare_flac, bare_mp4]);
        for source in sources {
            assert_eq!(inspect(&source, 128).unwrap().unwrap().total, 0);
            let copy = dir.path().join("copy");
            rewrite(&source, &copy, 128, Some(&cover))
                .unwrap_or_else(|error| panic!("{source:?}: {error:#}"));
            let after = pictures(&copy);
            assert_eq!(after.len(), 1);
            assert_eq!(after[0].2, cover);
            if kind(&copy).unwrap() != Some(Kind::Mp4) {
                assert_eq!(after[0].0, PictureType::CoverFront);
            }
            std::fs::remove_file(copy).unwrap();
        }
    }

    #[test]
    fn recognizes_by_content() {
        let dir = tempfile::tempdir().unwrap();
        for (from, name) in [("opus", "music.ogg"), ("mp3-v23", "staged")] {
            let path = dir.path().join(name);
            std::fs::rename(tagged(dir.path(), from, &large()), &path).unwrap();
            assert_eq!(inspect(&path, 128).unwrap().unwrap().too_big, 1);
        }
    }

    #[test]
    fn counts_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let small = image(128, 128, image::ImageFormat::Jpeg);
        for kind in ORDINARY {
            let path = tagged(dir.path(), kind, &small);
            let before = std::fs::read(&path).unwrap();
            let found = inspect(&path, 128).unwrap().unwrap();
            assert_eq!((found.total, found.too_big, found.unreadable), (1, 0, 0));
            assert_eq!(std::fs::read(&path).unwrap(), before);
            let found = inspect(&tagged(dir.path(), kind, b"not a picture"), 128);
            let found = found.unwrap().unwrap();
            assert_eq!((found.total, found.too_big, found.unreadable), (1, 0, 1));
        }
        let wave = dir.path().join("wave");
        crate::transcoding::local::tests::wav(&wave, 1);
        assert!(inspect(&wave, 128).unwrap().is_none());
    }

    #[test]
    fn inspecting_neither_decodes_nor_opens_for_writing() {
        let dir = tempfile::tempdir().unwrap();
        let mut broken = large();
        broken.truncate(1024);
        for kind in ORDINARY {
            let path = tagged(dir.path(), kind, &broken);
            let rights = path.metadata().unwrap().permissions();
            let mut read_only = rights.clone();
            read_only.set_readonly(true);
            std::fs::set_permissions(&path, read_only).unwrap();
            let found = inspect(&path, 128).unwrap().unwrap();
            std::fs::set_permissions(&path, rights).unwrap();
            assert_eq!((found.total, found.too_big, found.unreadable), (1, 1, 0));
            // Only then is the picture found to be broken: nothing changes.
            let copy = dir.path().join("copy");
            assert_eq!(rewrite(&path, &copy, 128, None).unwrap(), 1);
            assert!(std::fs::read(&copy).unwrap() == std::fs::read(&path).unwrap());
            std::fs::remove_file(copy).unwrap();
        }
    }

    #[test]
    fn a_picture_the_library_does_not_list_is_not_lost() {
        use mp4ameta::{Data, Fourcc};
        let dir = tempfile::tempdir().unwrap();
        let source = tagged(dir.path(), "m4a", &large());
        let mut tag = mp4ameta::Tag::read_from_path(&source).unwrap();
        let strange = Data::Unknown {
            code: 99,
            data: vec![1, 2, 3],
        };
        tag.add_data(Fourcc(*b"covr"), strange);
        tag.write_to_path(&source).unwrap();
        let copy = dir.path().join("copy");
        // The library then sees no picture at all: nothing is written.
        rewrite(&source, &copy, 128, None).unwrap();
        assert!(std::fs::read(&copy).unwrap() == std::fs::read(&source).unwrap());
        // Writing would lose both.
        let small = image(64, 64, image::ImageFormat::Png);
        let error = rewrite(&source, &copy, 128, Some(&small)).unwrap_err();
        assert_eq!(error.to_string(), "A picture was lost");
        assert!(!copy.exists());
    }

    #[test]
    fn a_changed_tag_or_sample_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (small, other) = (
            image(64, 64, image::ImageFormat::Png),
            tempfile::tempdir().unwrap(),
        );
        for kind in ORDINARY {
            let source = tagged(dir.path(), kind, &large());
            let original = std::fs::read(&source).unwrap();
            let changed = dir.path().join("changed");
            let same = |bytes: &[u8]| {
                std::fs::write(&changed, bytes).unwrap();
                same_except_pictures(&source, &changed)
            };
            same(&original).unwrap();
            let mut audio = original.clone();
            // In the audio, away from the tags at either end.
            let place = match kind {
                "m4a" => audio.windows(4).position(|w| w == b"mdat").unwrap() + 2000,
                "m4b-chapters" => audio.windows(4).position(|w| w == b"mdat").unwrap() + 1500,
                "vorbis" => audio.len() - 300,
                _ => audio.len() - 2000,
            };
            audio[place] ^= 0x55;
            assert!(same(&audio).is_err(), "{kind}: audio");
            let edit = |needle: &[u8]| {
                let mut bytes = original.clone();
                let at = bytes.windows(needle.len()).position(|w| w == needle);
                let at = at.unwrap_or_else(|| panic!("{kind}: {needle:?}")) + needle.len() - 1;
                bytes[at] ^= 1;
                assert!(same(&bytes).is_err(), "{kind}: {needle:?}");
            };
            match kind {
                "mp3-v23" => {
                    edit(b"\xc4\0\0\0\x07");
                    edit(b"one\0\0\0\0\0\0\0\0\xfa");
                    edit(b"unknown");
                    edit(b"Mood\0Calm");
                }
                "mp3-v24" => edit("Été".as_bytes()),
                "m4a" => edit(b"tmpo\0\0\0\x12data\0\0\0\x15\0\0\0\0\0\x78"),
                "m4b-chapters" => edit("Été".as_bytes()),
                "flac" => edit(b"X-UNKNOWN=kept"),
                _ => {}
            }
            rewrite(&source, &changed, 128, None).unwrap();
            same_except_pictures(&source, &changed).unwrap();
            let other = tagged(other.path(), kind, &small);
            same_except_pictures(&source, &other).unwrap();
        }
    }

    #[test]
    fn a_refused_rewrite_leaves_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = tagged(dir.path(), "mp3-v22", &large());
        let before = std::fs::read(&source).unwrap();
        let copy = dir.path().join("copy");
        assert!(rewrite(&source, &copy, 128, None).is_err());
        assert!(!copy.exists());
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }
}
