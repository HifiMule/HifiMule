//! Artwork: a bounded download queue and a cache limited by the memory its pixels take.

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cpui::Bitmap;
use image::{ImageFormat, ImageReader, Limits};

/// Artwork is asked for at this height, as in the current UI.
pub const REQUEST_HEIGHT: u32 = 300;
pub const REQUEST_QUALITY: u32 = 90;
/// A server may ignore the height asked for; anything larger is reduced to at most this.
const MAX_SIDE: u32 = 400;
/// Decoded pixels kept: roughly 180 covers, a few screens.
pub const CACHE_BYTES: usize = 64 << 20;
/// Covers waiting for download. Beyond this the oldest, long scrolled past, are dropped.
const QUEUE_LIMIT: usize = 96;
/// A cover that failed is asked for again after this: its server may have been busy.
const RETRY_AFTER: Duration = Duration::from_secs(30);
const MAX_DECODED_SIDE: u32 = 4096;
const MAX_DECODED_BYTES: u64 = 64 << 20;

pub enum Art<'a> {
    Loading,
    Ready(&'a Bitmap),
    Missing,
}

enum Slot {
    Loading,
    Ready { bitmap: Bitmap, used: u64 },
    Missing { asked: Instant },
}

/// Newest first, so that what is on screen loads before what was scrolled past.
#[derive(Default)]
pub struct Queue {
    waiting: Mutex<(VecDeque<(u64, String)>, bool)>,
    changed: Condvar,
}

pub struct Images {
    slots: HashMap<String, Slot>,
    queue: Arc<Queue>,
    limit: usize,
    bytes: usize,
    clock: u64,
    generation: u64,
    retry_after: Duration,
}

impl Queue {
    /// Adds a cover and returns the one dropped to make room.
    fn push(&self, generation: u64, id: String) -> Option<String> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        waiting.0.push_front((generation, id));
        let dropped = (waiting.0.len() > QUEUE_LIMIT).then(|| waiting.0.pop_back());
        drop(waiting);
        self.changed.notify_one();
        dropped.flatten().map(|(_, id)| id)
    }

    fn clear(&self) {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        waiting.0.clear();
    }

    /// Waits for the next cover; `None` once closed.
    pub fn next(&self) -> Option<(u64, String)> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(next) = waiting.0.pop_front() {
                return Some(next);
            }
            if waiting.1 {
                return None;
            }
            waiting = self
                .changed
                .wait(waiting)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.waiting.lock().unwrap().0.len()
    }

    pub fn close(&self) {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.changed.notify_all();
    }
}

impl Images {
    pub fn new(limit: usize) -> Images {
        Images {
            slots: HashMap::new(),
            queue: Arc::default(),
            limit,
            bytes: 0,
            clock: 0,
            generation: 0,
            retry_after: RETRY_AFTER,
        }
    }

    pub fn queue(&self) -> Arc<Queue> {
        self.queue.clone()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The artwork `id`, asking for it the first time.
    pub fn get(&mut self, id: &str) -> Art<'_> {
        self.clock += 1;
        let ask = match self.slots.get_mut(id) {
            None => {
                self.slots.insert(id.to_owned(), Slot::Loading);
                true
            }
            // The stand-in stays while the cover is asked for again.
            Some(Slot::Missing { asked }) if asked.elapsed() >= self.retry_after => {
                *asked = Instant::now();
                true
            }
            Some(_) => false,
        };
        if ask && let Some(dropped) = self.queue.push(self.generation, id.to_owned()) {
            self.slots.remove(&dropped);
        }
        match self.slots.get_mut(id) {
            Some(Slot::Ready { bitmap, used }) => {
                *used = self.clock;
                Art::Ready(bitmap)
            }
            Some(Slot::Missing { .. }) => Art::Missing,
            Some(Slot::Loading) | None => Art::Loading,
        }
    }

    pub fn insert(&mut self, generation: u64, id: &str, bitmap: Option<Bitmap>) {
        if generation != self.generation {
            return;
        }
        self.clock += 1;
        let slot = match bitmap {
            Some(bitmap) => {
                self.bytes += bitmap.rgba().len();
                let used = self.clock;
                Slot::Ready { bitmap, used }
            }
            None => Slot::Missing {
                asked: Instant::now(),
            },
        };
        if let Some(Slot::Ready { bitmap, .. }) = self.slots.insert(id.to_owned(), slot) {
            self.bytes -= bitmap.rgba().len();
        }
        while self.bytes > self.limit {
            let ready = self.slots.iter().filter_map(|(id, slot)| match slot {
                Slot::Ready { used, .. } => Some((*used, id)),
                _ => None,
            });
            let Some(oldest) = ready.min().map(|(_, id)| id.clone()) else {
                break;
            };
            if let Some(Slot::Ready { bitmap, .. }) = self.slots.remove(&oldest) {
                self.bytes -= bitmap.rgba().len();
            }
        }
    }

    /// Forgets everything, for another server: ids are only unique within one.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.slots.clear();
        self.bytes = 0;
        self.generation += 1;
    }
}

/// Decodes JPEG, PNG or WebP and keeps the centre square, as `background-size: cover` does.
///
/// The bytes come from a media server that may be hostile: the decoder stops at the limits, where
/// CPUI's own PNG reader inflates whatever the file holds.
pub fn decode_square(bytes: &[u8]) -> Option<Bitmap> {
    let format = image::guess_format(bytes).ok()?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODED_SIDE);
    limits.max_image_height = Some(MAX_DECODED_SIDE);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let decoded = reader.decode().ok()?.into_rgba8();
    let (width, height) = decoded.dimensions();
    let side = width.min(height);
    if side == 0 {
        return None;
    }
    if width == height && side <= MAX_SIDE {
        return Bitmap::from_rgba(width, height, decoded.into_raw());
    }
    // Each kept pixel is the average of a step × step block of the centre square.
    let step = side.div_ceil(MAX_SIDE);
    let out = side / step;
    let (left, top) = ((width - out * step) / 2, (height - out * step) / 2);
    let source = decoded.as_raw();
    let mut pixels = Vec::with_capacity((out * out * 4) as usize);
    for y in 0..out {
        for x in 0..out {
            let mut sum = [0_u32; 4];
            for row in 0..step {
                let line = (top + y * step + row) as usize * width as usize;
                let from = (line + (left + x * step) as usize) * 4;
                for pixel in source[from..from + step as usize * 4].as_chunks::<4>().0 {
                    for (total, channel) in sum.iter_mut().zip(pixel) {
                        *total += u32::from(*channel);
                    }
                }
            }
            pixels.extend(sum.map(|total| (total / (step * step)) as u8));
        }
    }
    Bitmap::from_rgba(out, out, pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap(side: u32) -> Bitmap {
        Bitmap::from_rgba(side, side, vec![9_u8; (side * side * 4) as usize]).unwrap()
    }

    fn ready(images: &mut Images, id: &str) -> bool {
        matches!(images.get(id), Art::Ready(_))
    }

    #[test]
    fn a_cover_is_requested_once_and_newest_first() {
        let mut images = Images::new(1 << 20);
        for id in ["a", "b", "a"] {
            assert!(matches!(images.get(id), Art::Loading));
        }
        let queue = images.queue();
        queue.close();
        assert_eq!(queue.next().unwrap().1, "b");
        assert_eq!(queue.next().unwrap().1, "a");
        assert!(queue.next().is_none());
    }

    #[test]
    fn scrolling_far_drops_the_oldest_requests_which_can_be_asked_again() {
        let mut images = Images::new(1 << 20);
        for i in 0..QUEUE_LIMIT + 1 {
            images.get(&i.to_string());
        }
        images.get("0");
        let queue = images.queue();
        queue.close();
        let waiting: Vec<_> = std::iter::from_fn(|| queue.next())
            .map(|(_, id)| id)
            .collect();
        assert_eq!(waiting.len(), QUEUE_LIMIT);
        assert_eq!(waiting[0], "0");
    }

    #[test]
    fn memory_stays_within_the_limit_and_the_least_recently_shown_goes_first() {
        let cover = 10 * 10 * 4;
        let mut images = Images::new(2 * cover);
        for id in ["a", "b"] {
            images.get(id);
            images.insert(0, id, Some(bitmap(10)));
        }
        assert!(ready(&mut images, "a"));
        images.get("c");
        images.insert(0, "c", Some(bitmap(10)));
        assert_eq!(images.bytes(), 2 * cover);
        assert!(ready(&mut images, "a") && ready(&mut images, "c"));
        assert!(!ready(&mut images, "b"));
    }

    #[test]
    fn a_failed_cover_is_not_requested_every_frame() {
        let mut images = Images::new(1 << 20);
        images.get("a");
        images.insert(0, "a", None);
        images.queue().next();
        assert!(matches!(images.get("a"), Art::Missing));
        assert_eq!(images.queue().len(), 0);

        // The server may have been restarting: later, it is asked for once more.
        images.retry_after = Duration::ZERO;
        assert!(matches!(images.get("a"), Art::Missing));
        assert_eq!(images.queue().len(), 1);
        images.queue().next();
        images.insert(0, "a", Some(bitmap(10)));
        assert!(ready(&mut images, "a"));
    }

    #[test]
    fn covers_of_the_previous_server_are_dropped() {
        let mut images = Images::new(1 << 20);
        images.get("a");
        images.clear();
        images.get("a");
        images.insert(0, "a", Some(bitmap(10)));
        assert!(matches!(images.get("a"), Art::Loading));
        assert_eq!(images.bytes(), 0);
        images.insert(1, "a", Some(bitmap(10)));
        assert!(ready(&mut images, "a"));
    }

    fn png(width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        let image = image::RgbaImage::from_raw(width, height, rgba).unwrap();
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        png.into_inner()
    }

    #[test]
    fn a_wide_image_keeps_its_centre_square() {
        let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
        let row = [red, green, green, red].concat();
        let square = decode_square(&png(4, 2, row.repeat(2))).unwrap();
        assert_eq!(square.size(), (2, 2));
        assert_eq!(square.rgba(), green.repeat(4));
    }

    #[test]
    fn an_oversized_image_is_reduced() {
        let side = MAX_SIDE * 2 + 10;
        let grey = [80, 80, 80, 255].repeat((side * side) as usize);
        let small = decode_square(&png(side, side, grey)).unwrap();
        assert!(small.size().0 <= MAX_SIDE && small.size().0 == small.size().1);
        assert_eq!(small.rgba()[..4], [80, 80, 80, 255]);
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(decode_square(b"").is_none());
        assert!(decode_square(b"<svg/>").is_none());
        assert!(decode_square(b"\xff\xd8\xff broken").is_none());
    }
}
