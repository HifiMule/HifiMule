//! Covers held in audio files: how large they may be, and how they are made smaller.

/// The sizes offered for covers and folder thumbnails, in pixels.
pub const SIZES: [u32; 4] = [128, 256, 512, 1024];
pub const DEFAULT_WHEN_CONVERTING: u32 = 128;
pub const DEFAULT_THUMBNAIL: u32 = 512;

pub(crate) mod embedded;
mod id3v2;
pub(crate) mod picture;
mod verify;
