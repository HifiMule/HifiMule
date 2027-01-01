//! Draws the images of the README, with an invented library and invented covers:
//! `cargo test -p hifimule-cpui --test readme -- --ignored` writes them to `docs/images`.
#![cfg(target_os = "macos")]

mod support;

use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Duration;

use cpui_test::{Harness, Role};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use serde_json::{Value, json};
use support::world::devices::{Devices, GIB, device, profile};
use support::world::player::{Entry, Player, entry};
use support::{Fake, Screens, idle, open, sees_soon, setup, wait};

/// Album, artist, year and tracks.
const ALBUMS: [(&str, &str, u32, u32); 20] = [
    ("Amber Hours", "Nora Vale", 2019, 11),
    ("Blue Meridian", "The Low Tide", 2021, 9),
    ("Cartography", "Idris Moreau", 1974, 8),
    ("Copper & Rain", "Juniper Lane", 2016, 12),
    ("Distant Kitchens", "Saturday Ghosts", 2008, 10),
    ("Eleven Lanterns", "Mika Aoyama", 2022, 11),
    ("Field Notes", "Oskar Lindqvist", 2013, 14),
    ("Glass Orchard", "Palomar Trio", 1966, 6),
    ("Harbour Lights", "The Low Tide", 2018, 10),
    ("Inland Sea", "Mika Aoyama", 2017, 9),
    ("June, Slowly", "Nora Vale", 2023, 10),
    ("Kites Over Lisbon", "Banda do Cais", 1982, 12),
    ("Long Way Down", "Saturday Ghosts", 2011, 11),
    ("Midnight Almanac", "Palomar Trio", 1969, 7),
    ("Night Ferry", "Idris Moreau", 1977, 8),
    ("Open Water", "Oskar Lindqvist", 2020, 13),
    ("Paper Moons", "Juniper Lane", 2014, 12),
    ("Quiet Machines", "Vector Parade", 1999, 10),
    ("Red Clay", "Banda do Cais", 1985, 11),
    ("Small Weather", "Vector Parade", 2003, 9),
];

const ARTISTS: [&str; 12] = [
    "Banda do Cais",
    "Clara Winterbourne",
    "Idris Moreau",
    "Juniper Lane",
    "Mika Aoyama",
    "Nora Vale",
    "Oskar Lindqvist",
    "Palomar Trio",
    "Saturday Ghosts",
    "The Low Tide",
    "Vector Parade",
    "Wren & Harrow",
];

const TRACKS: [&str; 14] = [
    "First Light",
    "Harbour Lights",
    "Salt on the Window",
    "Undertow",
    "The Keeper's Daughter",
    "Nine Miles Out",
    "Slack Water",
    "Signal Fires",
    "Driftwood Waltz",
    "Last Boat Home",
    "Morning, Again",
    "Paper Anchors",
    "Lantern Street",
    "Every Tide",
];

const GENRES: [(&str, u32); 12] = [
    ("Acoustic", 184),
    ("Ambient", 342),
    ("Blues", 127),
    ("Bossa Nova", 96),
    ("Chamber Pop", 158),
    ("Classical", 611),
    ("Dream Pop", 203),
    ("Electronic", 487),
    ("Folk", 365),
    ("Jazz", 724),
    ("Post-Rock", 142),
    ("Soul", 218),
];

/// Three colors each, from the darkest.
const PALETTES: [[[f32; 3]; 3]; 8] = [
    [
        [22.0, 38.0, 66.0],
        [224.0, 122.0, 62.0],
        [246.0, 214.0, 150.0],
    ],
    [
        [12.0, 52.0, 74.0],
        [46.0, 148.0, 168.0],
        [226.0, 240.0, 232.0],
    ],
    [
        [58.0, 26.0, 48.0],
        [206.0, 68.0, 88.0],
        [250.0, 196.0, 168.0],
    ],
    [
        [24.0, 54.0, 44.0],
        [112.0, 158.0, 96.0],
        [240.0, 228.0, 184.0],
    ],
    [
        [36.0, 30.0, 74.0],
        [122.0, 96.0, 196.0],
        [238.0, 200.0, 228.0],
    ],
    [
        [40.0, 34.0, 32.0],
        [196.0, 148.0, 74.0],
        [244.0, 236.0, 220.0],
    ],
    [
        [18.0, 26.0, 38.0],
        [74.0, 110.0, 150.0],
        [232.0, 196.0, 92.0],
    ],
    [
        [74.0, 32.0, 24.0],
        [214.0, 94.0, 52.0],
        [238.0, 222.0, 196.0],
    ],
];

/// Which of the three colors a design has at a place from -1 to 1. Pictures of nothing that
/// exists, so that they can be shown anywhere.
fn design(kind: usize, turn: f32, x: f32, y: f32) -> usize {
    let far = x.hypot(y);
    let around = y.atan2(x) + turn;
    let first = |is: [bool; 2]| match is {
        [true, _] => 2,
        [_, true] => 1,
        _ => 0,
    };
    match kind {
        // A sun over waves.
        0 => {
            let wave = |level: f32, pace: f32| y > level + 0.06 * (x * pace + turn).sin();
            if wave(0.55, 7.0) {
                0
            } else if wave(0.2, 5.0) {
                1
            } else {
                first([(x - 0.2).hypot(y + 0.2) < 0.42, false])
            }
        }
        // Rings.
        1 => first([far < 0.16, (far * 5.5 + turn).sin() > 0.1 && far < 0.92]),
        // Hills under a moon.
        2 => {
            let hill = |height: f32, pace: f32, off: f32| {
                y > height - 0.24 * (x * pace + off + turn).cos()
            };
            if hill(0.62, 2.2, 1.0) {
                0
            } else if hill(0.25, 3.1, 0.0) {
                1
            } else {
                first([(x + 0.35).hypot(y + 0.45) < 0.2, false]).max(usize::from(y > 2.0))
            }
        }
        // Rays.
        3 => first([far < 0.3, (around * 9.0).sin() > 0.0]),
        // Slanted stripes.
        4 => {
            let along = (x * turn.cos() + y * turn.sin()) * 4.0;
            first([along.rem_euclid(3.0) < 0.5, along.rem_euclid(3.0) < 1.6])
        }
        // Quarter circles on tiles.
        5 => {
            let tile = |v: f32| ((v + 1.0) * 1.5).rem_euclid(1.0);
            let place = ((x + 1.0) * 1.5).floor() + ((y + 1.0) * 1.5).floor();
            let odd = place.rem_euclid(2.0) > 0.5;
            let (u, v) = (if odd { 1.0 - tile(x) } else { tile(x) }, tile(y));
            first([u.hypot(v) < 0.45, u.hypot(v) < 0.95])
        }
        // A flower.
        6 => first([far < 0.14, far < 0.42 + 0.34 * (around * 3.0).cos().abs()]),
        // Two discs.
        _ => {
            let (left, right) = ((x + 0.28).hypot(y), (x - 0.28).hypot(y));
            first([left < 0.52 && right < 0.52, left < 0.52 || right < 0.52])
        }
    }
}

fn picture(id: &str) -> Vec<u8> {
    const SIDE: u32 = 400;
    let number: usize = id.trim_start_matches(char::is_alphabetic).parse().unwrap();
    let shift = match id.as_bytes()[0] {
        b'p' => 3,
        b'g' => 5,
        _ => 0,
    };
    let kind = (number * 3 + shift) % 8;
    let palette = PALETTES[(number * 5 + number / 8 + shift) % 8];
    let turn = (number as f32 * 0.7) % TAU;
    let image = image::RgbImage::from_fn(SIDE, SIDE, |x, y| {
        let mut sum = [0.0; 3];
        for (dx, dy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
            let at = |v: u32, d: f32| (v as f32 + d) / SIDE as f32 * 2.0 - 1.0;
            let color = palette[design(kind, turn, at(x, dx), at(y, dy))];
            (0..3).for_each(|i| sum[i] += color[i] / 4.0);
        }
        // A little light from above.
        let light = 1.06 - 0.16 * y as f32 / SIDE as f32;
        image::Rgb(sum.map(|shade| (shade * light).clamp(0.0, 255.0) as u8))
    });
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image.write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
    jpeg.into_inner()
}

fn album(i: usize) -> Value {
    let (name, artist, year, tracks) = ALBUMS[i];
    json!({
        "id": format!("album{i}"), "serverId": "portable-1", "name": name, "artistId": "a",
        "artistName": artist, "year": year, "trackCount": tracks,
        "coverArtId": format!("cover{i}"),
    })
}

fn artist(i: usize) -> Value {
    let albums = ALBUMS.iter().filter(|album| album.1 == ARTISTS[i]);
    json!({ "id": format!("artist{i}"), "name": ARTISTS[i], "albumCount": albums.count().max(1),
            "coverArtId": format!("p{i}") })
}

fn track(i: usize) -> Value {
    json!({
        "id": format!("track{i}"), "serverId": "portable-1", "title": TRACKS[i],
        "artistId": "artist9", "artistName": "The Low Tide", "albumId": "album8",
        "albumName": "Harbour Lights", "trackNumber": i + 1,
        "duration": 187.0 + (i * 37 % 120) as f64, "sizeBytes": 24_117_248, "coverArtId": "cover8",
    })
}

fn all(count: usize, entry: fn(usize) -> Value) -> Vec<Value> {
    (0..count).map(entry).collect()
}

fn song(i: usize) -> Entry {
    Entry {
        title: TRACKS[i].into(),
        artist: "The Low Tide".into(),
        ..entry(i)
    }
}

/// A library, a player with something in it, and two devices.
fn stage(change: impl FnOnce(&mut Devices, &mut Player)) -> Fake {
    let fake = Fake {
        pictures: Some(picture),
        ..Fake::with_servers(&["music"])
    };
    fake.world.servers.lock().unwrap()[0]["name"] = "Living room".into();
    let lists = [
        ("browse.listAlbums", "albums", all(ALBUMS.len(), album)),
        ("browse.listArtists", "artists", all(ARTISTS.len(), artist)),
        ("browse.listTracks", "tracks", all(TRACKS.len(), track)),
        (
            "browse.listGenres",
            "genres",
            (GENRES.iter().enumerate())
                .map(|(i, (name, tracks))| {
                    json!({ "id": format!("genre{i}"), "name": name, "trackCount": tracks,
                            "coverArtId": format!("g{i}") })
                })
                .collect(),
        ),
    ];
    for (method, name, items) in lists {
        fake.answer_with(method, Ok(json!({ name: items, "total": items.len() })));
    }
    {
        let mut devices = fake.world.devices.lock().unwrap();
        let mut player = device("player", "iPod Rockbox");
        player["icon"] = "music-note-list".into();
        player["transcodingProfileId"] = "rockbox-mp3-320".into();
        player["playlistPath"] = "Playlists".into();
        let mut watch = device("watch", "Running watch");
        watch["icon"] = "watch".into();
        devices.connected = vec![player, watch];
        (devices.total, devices.free) = (128 * GIB, 71 * GIB);
        // Those that HifiMule comes with.
        let built_in = include_str!("../../hifimule-daemon/assets/device-profiles.json");
        let built_in: Value = serde_json::from_str(built_in).unwrap();
        let built_in = built_in["profiles"].as_array().unwrap().iter();
        let known = built_in.map(|known| {
            let text = |name: &str| known[name].as_str().unwrap();
            let mut told = profile(text("id"), text("name"), "system");
            told["description"] = text("description").into();
            told
        });
        devices.profiles = known.collect();
        let item = |i: usize| {
            let (name, artist, _, tracks) = ALBUMS[i];
            json!({ "id": format!("album{i}"), "name": name, "type": "MusicAlbum",
                    "serverId": "portable-1", "artist": artist, "childCount": tracks,
                    "sizeTicks": 0, "sizeBytes": 0, "coverArtId": format!("cover{i}") })
        };
        let basket = vec![item(8), item(5), item(13)];
        devices.baskets.insert("player".into(), (basket, 0));
        let mut player = fake.world.player.lock().unwrap();
        *player = Player {
            queue: (0..TRACKS.len()).map(song).collect(),
            position: 83_000,
            duration: Some(261_000),
            ..Player::playing(1, 1)
        };
        change(&mut devices, &mut player);
    }
    fake
}

/// Every request is answered and every picture drawn.
fn settle(harness: &mut Harness<Screens>) {
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(250));
        harness.app.0.receive();
        harness.frame();
    }
}

fn press(harness: &mut Harness<Screens>, name: &str) {
    harness.click(Role::Button, name);
    idle(harness);
}

/// Twice as sharp as the window is large, as on most screens of today.
fn draw(name: &str, fake: Fake, steps: impl FnOnce(&mut Harness<Screens>)) {
    let mut harness = open(&Arc::new(fake), setup(1280, 860).scale(2.0));
    steps(&mut harness);
    harness.leave();
    settle(&mut harness);
    let drawn = harness.snapshot();
    let pixels = drawn.pixels.iter().flat_map(|pixel| {
        let [_, red, green, blue] = pixel.to_be_bytes();
        [red, green, blue]
    });
    let image = image::RgbImage::from_raw(drawn.width, drawn.height, pixels.collect()).unwrap();
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/images");
    let file = std::fs::File::create(format!("{folder}/{name}.png")).unwrap();
    let (small, filter) = (CompressionType::Best, FilterType::Adaptive);
    let encoder = PngEncoder::new_with_quality(std::io::BufWriter::new(file), small, filter);
    image.write_with_encoder(encoder).unwrap();
}

fn sign_in(name: &str, kind: &'static str, address: &str) {
    let mut fake = stage(|_, _| {});
    fake.world.server_type = kind;
    draw(name, fake, |harness| {
        press(harness, "Living room");
        press(harness, "Add server");
        harness.click(Role::TextInput, "Server URL");
        harness.type_text(address);
        settle(harness);
        harness.advance(Duration::from_secs(1));
        settle(harness);
    });
}

#[test]
#[ignore = "writes the images of the README"]
fn jellyfin() {
    sign_in(
        "login-jellyfin-detected",
        "jellyfin",
        "http://jellyfin.local:8096",
    );
}

#[test]
#[ignore = "writes the images of the README"]
fn subsonic() {
    sign_in(
        "login-opensubsonic-detected",
        "openSubsonic",
        "http://navidrome.local:4533",
    );
}

#[test]
#[ignore = "writes the images of the README"]
fn artists() {
    let fake = stage(|devices, _| devices.baskets.clear());
    draw("library-artists-and-basket", fake, |_| {});
}

#[test]
#[ignore = "writes the images of the README"]
fn genres() {
    draw("library-genres-view", stage(|_, _| {}), |harness| {
        press(harness, "Genres");
        press(harness, "List view");
    });
}

#[test]
#[ignore = "writes the images of the README"]
fn device_settings() {
    draw("device-settings-modal", stage(|_, _| {}), |harness| {
        press(harness, "Device settings");
        wait(harness, "the form", |app| {
            app.setup().is_some_and(|setup| setup.form.is_some())
        });
    });
}

#[test]
#[ignore = "writes the images of the README"]
fn syncing() {
    let fake = stage(|devices, _| {
        devices.progress(json!({
            "currentFile": "Music/The Low Tide/Harbour Lights/05 The Keeper's Daughter.flac",
            "filesCompleted": 14, "filesTotal": 28, "averageReadingSpeedMbS": 41.3,
            "averageWritingSpeedMbS": 12.8,
        }));
    });
    draw("sync-running-state", fake, |harness| {
        press(harness, "Genres");
        sees_soon(harness, "14/28");
    });
}

#[test]
#[ignore = "writes the images of the README"]
fn albums() {
    draw("start-playing-album", stage(|_, _| {}), |harness| {
        press(harness, "Albums");
    });
}

#[test]
#[ignore = "writes the images of the README"]
fn preview() {
    let fake = stage(|_, player| {
        player.preview = Some(song(4));
        (player.position, player.duration) = (12_000, Some(40_000));
    });
    draw("preview-while-playing", fake, |harness| {
        press(harness, "Tracks");
        sees_soon(harness, "Preview · Playing");
    });
}

#[test]
#[ignore = "writes the images of the README"]
fn upcoming() {
    draw("upcoming-plays", stage(|_, _| {}), |harness| {
        sees_soon(harness, TRACKS[1]);
        harness.click(Role::Button, "Show Playing");
        sees_soon(harness, "queued");
        settle(harness);
        harness.scroll_at((400.0, 620.0), 0.0, 440.0);
        harness.advance(Duration::from_secs(1));
    });
}
