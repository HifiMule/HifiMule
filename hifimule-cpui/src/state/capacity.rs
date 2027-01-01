//! Whether what is chosen fits on the device, and how much of it is a safety reserve.

use serde::Deserialize;

use super::basket::{BasketItem, format_size};

/// The room on a device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Storage {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

/// What earlier syncs left on the device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Synced {
    pub selected_bytes: u64,
    pub autofill_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Fits,
    Tight,
    Over,
}

/// How the device would be filled. The parts are fractions of it, and never more than all of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capacity {
    /// Below zero when the selection does not fit.
    pub remaining: i128,
    /// What auto-fill recorded, for display: a sync can take it back.
    pub autofill_bytes: u64,
    pub zone: Zone,
    pub used: f64,
    pub selected: f64,
    pub autofill: f64,
}

impl Capacity {
    /// The whole selection replaces the files put there before; those of others stay. `None` for
    /// a device that tells no size.
    pub fn of(storage: &Storage, synced: Synced, selected: u64) -> Option<Capacity> {
        if storage.total_bytes == 0 {
            return None;
        }
        let total = storage.total_bytes as f64;
        let managed = i128::from(synced.selected_bytes) + i128::from(synced.autofill_bytes);
        let remaining = i128::from(storage.free_bytes) + managed - i128::from(selected);
        let others = (i128::from(storage.used_bytes) - managed).max(0);
        let used = (others as f64 / total).min(1.0);
        let taken = (selected as f64 / total).min(1.0 - used);
        let free = (1.0 - used - taken).max(0.0);
        Some(Capacity {
            remaining,
            autofill_bytes: synced.autofill_bytes,
            zone: if remaining < 0 {
                Zone::Over
            } else if (remaining as f64) < total * 0.1 {
                Zone::Tight
            } else {
                Zone::Fits
            },
            used,
            selected: taken,
            autofill: (synced.autofill_bytes as f64 / total).min(free),
        })
    }

    /// The most that auto-fill can add.
    pub fn room(&self) -> u64 {
        u64::try_from(self.remaining.max(0)).unwrap_or(u64::MAX)
    }
}

/// The size of a selection, with what is expected and what is reserved where that is known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    /// Expected and reserved; they add up to `bytes`.
    pub split: Option<(u64, u64)>,
}

/// Bytes a second for a kilobit a second.
const KBPS: f64 = 125.0;
const TICKS: f64 = 10_000_000.0;

impl Size {
    /// The parts are kept only if they add up.
    pub fn new(bytes: u64, expected: Option<u64>, reserve: Option<u64>) -> Size {
        let split = expected.zip(reserve);
        let split = split.filter(|(expected, reserve)| expected.saturating_add(*reserve) == bytes);
        Size { bytes, split }
    }

    /// A coarse size, until the daemon has looked at each file: what the files have now, or less
    /// where their length says that converting them makes them smaller. As much is reserved as the
    /// daemon does: a hundredth and 64 KiB a track. Files of unknown size count for nothing. Their
    /// length alone does not tell it, as `kbps` is only the most that the device allows.
    pub fn planned<'a>(items: impl IntoIterator<Item = &'a BasketItem>, kbps: Option<u64>) -> Size {
        let (mut expected, mut reserve) = (0_u64, 0_u64);
        for item in items {
            let tracks = u64::from(item.child_count.max(1));
            let kept = ["Book", "BookPart", "PodcastEpisode", "PodcastShow"];
            if item.size_bytes == 0 {
                continue;
            }
            match kbps.filter(|_| !kept.contains(&&*item.kind)) {
                None => expected = expected.saturating_add(item.size_bytes),
                Some(kbps) => {
                    let payload = if item.size_ticks > 0 {
                        let seconds = item.size_ticks as f64 / TICKS;
                        let converted = (seconds * kbps as f64 * KBPS).ceil() as u64;
                        converted.min(item.size_bytes)
                    } else {
                        item.size_bytes
                    };
                    expected = expected.saturating_add(payload);
                    let extra = payload.div_ceil(100).saturating_add(65_536 * tracks);
                    reserve = reserve.saturating_add(extra);
                }
            }
        }
        Size {
            bytes: expected.saturating_add(reserve),
            split: Some((expected, reserve)),
        }
    }

    pub fn plus(self, other: Size) -> Size {
        let split = self.split.zip(other.split);
        Size {
            bytes: self.bytes.saturating_add(other.bytes),
            split: split.map(|(a, b)| (a.0.saturating_add(b.0), a.1.saturating_add(b.1))),
        }
    }

    pub fn reserve(&self) -> Option<u64> {
        self.split
            .map(|(_, reserve)| reserve)
            .filter(|reserve| *reserve > 0)
    }
}

/// A reserve is often less than a megabyte.
pub fn format_reserve(bytes: u64) -> String {
    if bytes > 0 && bytes < 1 << 20 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format_size(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn storage(total: u64, free: u64) -> Storage {
        Storage {
            total_bytes: total,
            free_bytes: free,
            used_bytes: total - free,
        }
    }

    fn synced(selected: u64, autofill: u64) -> Synced {
        Synced {
            selected_bytes: selected,
            autofill_bytes: autofill,
        }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_selection_takes_the_place_of_what_was_synced_before() {
        let storage = storage(20 * GIB, GIB);
        let capacity =
            Capacity::of(&storage, synced(2 * GIB, 7 * GIB), 4 * GIB).expect("a capacity");
        assert_eq!(capacity.remaining, i128::from(6 * GIB));
        assert_eq!(capacity.zone, Zone::Fits);
        assert_eq!(capacity.room(), 6 * GIB);
        assert!(near(capacity.used, 0.5) && near(capacity.selected, 0.2));
        // What auto-fill holds is drawn no wider than what is left.
        assert!(near(capacity.autofill, 0.3));
    }

    #[test]
    fn auto_fill_is_drawn_beside_the_selection() {
        let capacity = Capacity::of(
            &storage(20 * GIB, 9 * GIB),
            synced(2 * GIB, 7 * GIB),
            4 * GIB,
        )
        .unwrap();
        assert!(near(capacity.used, 0.1) && near(capacity.selected, 0.2));
        assert!(near(capacity.autofill, 0.35));
    }

    #[test]
    fn little_room_is_tight_and_none_is_over() {
        let of = |selected| {
            Capacity::of(&storage(20 * GIB, GIB), synced(2 * GIB, 7 * GIB), selected).unwrap()
        };
        assert_eq!(of(9 * GIB).zone, Zone::Tight);
        let over = of(11 * GIB);
        assert_eq!((over.zone, over.room()), (Zone::Over, 0));
        assert_eq!(over.remaining, -i128::from(GIB));
        assert!(over.used + over.selected + over.autofill <= 1.0);
    }

    #[test]
    fn a_device_that_tells_no_size_has_no_bar() {
        assert_eq!(Capacity::of(&storage(0, 0), Synced::default(), 5), None);
    }

    #[test]
    fn a_split_that_does_not_add_up_is_not_shown() {
        assert_eq!(Size::new(10, Some(7), Some(3)).split, Some((7, 3)));
        assert_eq!(Size::new(10, Some(7), Some(4)).split, None);
        assert_eq!(Size::new(10, Some(7), None).split, None);
        let all = Size::new(u64::MAX, Some(u64::MAX), Some(5));
        assert_eq!(all.split, Some((u64::MAX, 5)));
    }

    fn item(kind: &str, tracks: u32, ticks: i64, bytes: u64) -> BasketItem {
        BasketItem {
            kind: kind.into(),
            child_count: tracks,
            size_ticks: ticks,
            size_bytes: bytes,
            ..BasketItem::default()
        }
    }

    #[test]
    fn without_conversion_files_keep_their_size() {
        let items = [item("MusicAlbum", 2, 0, 500), item("Playlist", 1, 0, 24)];
        let size = Size::planned(&items, None);
        assert_eq!(size, Size::new(524, Some(524), Some(0)));
        assert_eq!(size.reserve(), None);
    }

    #[test]
    fn converted_music_is_sized_by_its_length() {
        // Ten seconds at 256 kbps.
        let size = Size::planned(&[item("MusicAlbum", 1, 100_000_000, 900_000)], Some(256));
        assert_eq!(size.split, Some((320_000, 3_200 + 65_536)));
        // Spoken word is never converted.
        let size = Size::planned(&[item("Book", 3, 100_000_000, 9)], Some(256));
        assert_eq!(size.bytes, 9);
    }

    #[test]
    fn a_size_that_is_unknown_is_not_made_up() {
        // Neither from the number of tracks nor from their length.
        for ticks in [0, 100_000_000] {
            let size = Size::planned(&[item("Playlist", 97, ticks, 0)], Some(256));
            assert_eq!(size.bytes, 0);
        }
        // Converting does not make files larger.
        for ticks in [0, 100_000_000] {
            let size = Size::planned(&[item("MusicAlbum", 2, ticks, 1_000)], Some(9216));
            assert_eq!(size.split, Some((1_000, 10 + 2 * 65_536)));
        }
    }

    #[test]
    fn sizes_beyond_reason_do_not_overflow() {
        let items = [
            item("MusicAlbum", u32::MAX, 0, u64::MAX),
            item("Playlist", u32::MAX, i64::MAX, u64::MAX),
        ];
        assert_eq!(Size::planned(&items, None).bytes, u64::MAX);
        assert_eq!(Size::planned(&items, Some(u64::MAX)).bytes, u64::MAX);
    }

    #[test]
    fn a_small_reserve_is_told_in_kilobytes() {
        assert_eq!(format_reserve(1), "1 KB");
        assert_eq!(format_reserve(65_537), "65 KB");
        assert_eq!(format_reserve(3 << 20), "3 MB");
    }
}
