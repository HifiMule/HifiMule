//! Makes a picture smaller, whatever its type says it is.

use anyhow::{Result, ensure};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use std::io::Cursor;
use std::sync::Mutex;

pub const MAX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 50_000_000;

/// A decoded picture can take 200 MB: one at a time, whatever the number of syncs.
pub(crate) static DECODING: Mutex<()> = Mutex::new(());

/// None: it already fits. Judged by content, not by declared type.
pub fn reduce(bytes: &[u8], max: u32) -> Result<Option<Vec<u8>>> {
    let (width, height) = dimensions(bytes)?;
    if width <= max && height <= max {
        return Ok(None);
    }
    jpeg(bytes, max).map(Some)
}

/// Always a JPEG, at most `max` on each side. Never enlarges.
pub fn jpeg(bytes: &[u8], max: u32) -> Result<Vec<u8>> {
    let rgb = rgb(bytes, max)?;
    let mut output = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, 85).encode_image(&rgb)?;
    Ok(output)
}

/// The pixels, at most `max` on each side, on white. Never enlarges.
pub fn rgb(bytes: &[u8], max: u32) -> Result<image::RgbImage> {
    dimensions(bytes)?;
    let _one = DECODING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (decoded, orientation) = decode(bytes)?;
    let mut small = if decoded.width() > max || decoded.height() > max {
        decoded.thumbnail(max, max)
    } else {
        decoded
    };
    // The new picture does not say how it is to be turned.
    small.apply_orientation(orientation);
    let rgba = small.to_rgba8();
    Ok(image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y);
        let alpha = u32::from(p[3]);
        image::Rgb(
            [0, 1, 2].map(|i| ((u32::from(p[i]) * alpha + 255 * (255 - alpha) + 127) / 255) as u8),
        )
    }))
}

fn reader(bytes: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    ensure!(
        matches!(
            reader.format(),
            Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP)
        ),
        "The picture is not a JPEG, PNG or WebP"
    );
    Ok(reader)
}

fn decode(bytes: &[u8]) -> Result<(DynamicImage, Orientation)> {
    const MAX_DECODED: u64 = 256 * 1024 * 1024;
    let mut reader = reader(bytes)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODED);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    ensure!(
        decoder.total_bytes() <= MAX_DECODED,
        "The picture exceeds 256 MiB once decoded"
    );
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    Ok((DynamicImage::from_decoder(decoder)?, orientation))
}

/// Width and height, without decoding. Err if the picture is over the limits.
pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    ensure!(bytes.len() <= MAX_BYTES, "The picture exceeds 32 MiB");
    let (width, height) = reader(bytes)?.into_dimensions()?;
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "The picture exceeds 50 million pixels"
    );
    Ok((width, height))
}

/// The body of an answer, refused as soon as it exceeds the limit.
pub async fn read_limited(mut response: reqwest::Response) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "Artwork server returned an error"
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= MAX_BYTES as u64),
        "Artwork exceeds 32 MiB"
    );
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("Artwork response interrupted"))?
    {
        ensure!(
            data.len().saturating_add(chunk.len()) <= MAX_BYTES,
            "Artwork exceeds 32 MiB"
        );
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::super::embedded::tests::image as picture;
    use super::*;
    use image::ImageFormat::{Jpeg, Png, WebP};

    fn size(bytes: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory(bytes).unwrap();
        (image.width(), image.height())
    }

    #[test]
    fn reduces_and_keeps_proportions() {
        for (from, to) in [((1000, 400), (128, 51)), ((400, 1000), (51, 128))] {
            let bytes = picture(from.0, from.1, Png);
            assert_eq!(size(&reduce(&bytes, 128).unwrap().unwrap()), to);
        }
    }

    #[test]
    fn a_picture_stored_on_its_side_is_turned() {
        // White above, black below, to be turned by a quarter.
        let flat = image::RgbImage::from_fn(300, 200, |_, y| {
            image::Rgb([if y < 100 { 255 } else { 0 }; 3])
        });
        let mut bytes = Cursor::new(Vec::new());
        flat.write_to(&mut bytes, Jpeg).unwrap();
        let mut bytes = bytes.into_inner();
        let exif = b"\xff\xe1\0\x22Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        bytes.splice(2..2, exif.iter().copied());
        let small = image::load_from_memory(&reduce(&bytes, 128).unwrap().unwrap()).unwrap();
        assert_eq!((small.width(), small.height()), (85, 128));
        let small = small.to_rgb8();
        assert!(small.get_pixel(80, 64)[0] > 200 && small.get_pixel(5, 64)[0] < 50);
    }

    #[test]
    fn leaves_what_fits() {
        assert_eq!(reduce(&picture(128, 128, Jpeg), 128).unwrap(), None);
        let noise = image::RgbaImage::from_fn(100, 100, |x, y| {
            image::Rgba([(x * 97 + y * 31) as u8, (x * y) as u8, (y * 53) as u8, 255])
        });
        let mut heavy = std::io::Cursor::new(Vec::new());
        noise.write_to(&mut heavy, Png).unwrap();
        assert_eq!(reduce(heavy.get_ref(), 128).unwrap(), None);
        assert_eq!(size(&jpeg(heavy.get_ref(), 512).unwrap()), (100, 100));
    }

    #[test]
    fn reads_by_content() {
        for format in [Png, Jpeg, WebP] {
            let small = reduce(&picture(300, 300, format), 128).unwrap().unwrap();
            assert!(small.starts_with(&[0xff, 0xd8]), "{format:?}");
            assert!(
                !small.windows(2).any(|marker| marker == [0xff, 0xc2]),
                "{format:?}: progressive"
            );
            assert_eq!(size(&small), (128, 128));
        }
    }

    #[test]
    fn transparency_becomes_white() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(300, 300, image::Rgba([9, 9, 9, 0]))
            .write_to(&mut png, Png)
            .unwrap();
        let small = image::load_from_memory(&jpeg(png.get_ref(), 128).unwrap()).unwrap();
        assert!(
            small
                .to_rgb8()
                .pixels()
                .all(|p| p.0.iter().all(|c| *c >= 250))
        );
    }

    #[test]
    fn refuses_what_is_too_big_or_broken() {
        let error = |bytes: &[u8]| reduce(bytes, 128).unwrap_err().to_string();
        assert!(error(&vec![0; MAX_BYTES + 1]).contains("32 MiB"));
        let mut claim = picture(8, 8, Png);
        claim[16..20].copy_from_slice(&50_001u32.to_be_bytes());
        claim[20..24].copy_from_slice(&1_000u32.to_be_bytes());
        let crc = !claim[12..29].iter().fold(!0u32, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
                (crc >> 1) ^ if crc & 1 == 1 { 0xedb8_8320 } else { 0 }
            })
        });
        claim[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(
            error(&claim).contains("million pixels"),
            "{}",
            error(&claim)
        );
        assert!(reduce(&picture(300, 300, Jpeg)[..400], 128).is_err());
        assert!(reduce(b"GIF89a\x2c\x01\x2c\x01\0\0\0;", 128).is_err());
    }
}
