//! What the library shows, from one browse mode to the next, without a window.

use hifimule_cpui::state::library::{Content, Item, Library, Mode, Page, Request, Target, View};
use hifimule_cpui::state::selection::Selection;
use hifimule_cpui::text::Strings;
use serde_json::{Value, json};

fn library(content: Content, modes: &[&str]) -> (Library, Option<Request>) {
    let mut library = Library::default();
    library.reset(content);
    let modes = modes.iter().map(|mode| mode.to_string()).collect();
    let first = library.set_modes(modes);
    (library, first)
}

fn answer(library: &mut Library, request: &Request, result: Value) {
    let page = request.parse(result, &Strings::new("en"));
    assert!(library.apply(request, page), "the answer was dropped");
}

fn album(id: &str) -> Value {
    json!({"id": id, "serverId": "s", "name": id.to_uppercase(), "artistId": "j",
           "artistName": "Joni", "year": 1971, "trackCount": 10, "coverArtId": null})
}

fn artist(id: &str) -> Value {
    json!({"id": id, "name": id.to_uppercase(), "albumCount": 3, "coverArtId": null})
}

fn track(id: &str) -> Value {
    json!({"id": id, "serverId": "s", "title": id.to_uppercase(), "artistId": "j",
           "artistName": "Joni", "albumId": "blue", "albumName": "Blue", "trackNumber": 1,
           "duration": 100, "sizeBytes": 5, "coverArtId": null, "playCount": 2,
           "lastPlayedAt": "2020-03-04T10:00:00Z"})
}

fn albums(count: usize, total: usize) -> Value {
    let albums: Vec<_> = (0..count).map(|i| album(&format!("a{i}"))).collect();
    json!({"albums": albums, "total": total})
}

fn names(library: &Library) -> Vec<&str> {
    library.shown.items.iter().map(|item| &*item.name).collect()
}

#[test]
fn music_opens_on_artists_and_otherwise_on_the_first_mode() {
    let (library, request) = library(Content::Music, &["albums", "artists"]);
    let request = request.unwrap();
    assert_eq!(library.mode, Some(Mode::Artists));
    assert_eq!(request.method(), "browse.listArtists");
    assert_eq!(request.params(), json!({"startIndex": 0, "limit": 50}));
}

#[test]
fn books_open_on_their_first_mode() {
    let (library, request) = library(Content::Books, &["albums", "authors", "series"]);
    assert_eq!(library.mode, Some(Mode::Albums));
    assert_eq!(request.unwrap().method(), "browse.listAlbums");
}

#[test]
fn modes_of_a_newer_daemon_are_left_out() {
    let (library, _) = library(Content::Music, &["moods", "albums"]);
    assert_eq!(library.modes, [Mode::Albums]);
}

#[test]
fn every_list_mode_asks_the_daemon_for_its_own_list() {
    let expected = [
        (Mode::Artists, "browse.listArtists"),
        (Mode::Authors, "browse.listArtists"),
        (Mode::Albums, "browse.listAlbums"),
        (Mode::Playlists, "browse.listPlaylists"),
        (Mode::Series, "browse.listSeries"),
        (Mode::Collections, "browse.listCollections"),
        (Mode::Genres, "browse.listGenres"),
        (Mode::RecentlyAdded, "browse.listRecentlyAdded"),
        (Mode::FrequentlyPlayed, "browse.listFrequentlyPlayed"),
        (Mode::RecentlyPlayed, "browse.listRecentlyPlayed"),
        (Mode::Favorites, "browse.listFavoriteItems"),
    ];
    for (mode, method) in expected {
        let (mut library, _) = library(Content::Music, &["search"]);
        let request = library.open(mode).unwrap();
        assert_eq!(request.method(), method);
        // Lists that come whole take no page.
        let paged = !matches!(
            mode,
            Mode::Playlists | Mode::Series | Mode::Collections | Mode::Favorites
        );
        assert_eq!(request.params()["limit"].is_number(), paged, "{method}");
    }
}

#[test]
fn modes_with_a_screen_of_their_own_ask_nothing_here() {
    for mode in [
        Mode::Search,
        Mode::Tracks,
        Mode::Podcasts,
        Mode::RecentEpisodes,
    ] {
        let (mut library, _) = library(Content::Music, &["albums"]);
        assert_eq!(library.open(mode), None);
        assert!(!library.loading);
    }
}

#[test]
fn an_artist_leads_to_albums_then_tracks_and_back() {
    let (mut library, request) = library(Content::Music, &["artists"]);
    answer(
        &mut library,
        &request.unwrap(),
        json!({"artists": [artist("joni")], "total": 1}),
    );
    let joni = library.shown.items[0].clone();
    assert_eq!((joni.kind, joni.count), ("MusicArtist", 3));

    let request = library.enter(&joni).unwrap();
    assert_eq!(
        (request.method(), request.params()),
        ("browse.getArtist", json!({"artistId": "joni"}))
    );
    answer(
        &mut library,
        &request,
        json!({"artist": artist("joni"), "albums": [album("blue")]}),
    );
    let blue = library.shown.items[0].clone();
    assert_eq!(blue.subtitle.as_deref(), Some("Joni"));
    assert_eq!(library.remaining(), 0);

    let request = library.enter(&blue).unwrap();
    assert_eq!(
        (request.method(), request.params()),
        ("browse.getAlbum", json!({"albumId": "blue"}))
    );
    answer(
        &mut library,
        &request,
        json!({"album": album("blue"), "tracks": [track("river")]}),
    );
    let river = library.shown.items[0].clone();
    assert_eq!(
        (river.kind, river.subtitle.as_deref()),
        ("Audio", Some("Joni"))
    );
    assert_eq!(library.enter(&river), None, "a track has nothing inside");

    let crumbs: Vec<_> = library.path.iter().map(|crumb| &*crumb.name).collect();
    assert_eq!(crumbs, ["JONI", "BLUE"]);
    // Lists already seen come back at once.
    assert_eq!(library.crumb(0), None);
    assert_eq!(names(&library), ["BLUE"]);
    assert_eq!(library.home(), None);
    assert_eq!(names(&library), ["JONI"]);
    assert!(library.path.is_empty());
}

#[test]
fn a_playlists_tracks_are_always_asked_again() {
    let (mut library, _) = library(Content::Music, &["albums"]);
    let request = library.open(Mode::Playlists).unwrap();
    let playlists = json!({"playlists": [
        {"id": "p", "serverId": "s", "name": "Road", "trackCount": 4, "durationSeconds": 9}
    ]});
    answer(&mut library, &request, playlists);
    let road = library.shown.items[0].clone();
    assert_eq!(
        (road.kind, road.count, road.cover.as_deref()),
        ("Playlist", 4, Some("p"))
    );
    for _ in 0..2 {
        let request = library.enter(&road).unwrap();
        assert_eq!(
            (request.method(), request.params()),
            ("browse.getPlaylist", json!({"playlistId": "p"}))
        );
        answer(
            &mut library,
            &request,
            json!({"playlist": {}, "tracks": [track("river")]}),
        );
        assert_eq!(
            library.shown.items[0].subtitle.as_deref(),
            Some("Joni — Blue")
        );
        assert_eq!(library.home(), None);
    }
    library.forget_playlists();
    library.open(Mode::Albums);
    assert!(
        library.open(Mode::Playlists).is_some(),
        "a new playlist must appear"
    );
}

#[test]
fn a_genres_tracks_come_in_pages() {
    let (mut library, _) = library(Content::Music, &["albums"]);
    let request = library.open(Mode::Genres).unwrap();
    let genres = json!({"genres": [{"id": "g", "name": "Folk", "trackCount": 70, "coverArtId": null}], "total": 1});
    answer(&mut library, &request, genres);
    let folk = library.shown.items[0].clone();
    assert_eq!(
        (folk.kind, folk.subtitle.as_deref()),
        ("MusicGenre", Some("70 tracks"))
    );
    let request = library.enter(&folk).unwrap();
    assert_eq!(
        request.params(),
        json!({"genreId": "g", "startIndex": 0, "limit": 50})
    );
    let tracks: Vec<_> = (0..50).map(|i| track(&i.to_string())).collect();
    answer(
        &mut library,
        &request,
        json!({"tracks": tracks, "total": 70}),
    );
    let more = library.load_more().unwrap();
    assert_eq!(
        more.params(),
        json!({"genreId": "g", "startIndex": 50, "limit": 50})
    );
}

#[test]
fn plays_and_dates_are_told_where_they_order_the_list() {
    let (mut library, _) = library(Content::Music, &["albums"]);
    let request = library.open(Mode::FrequentlyPlayed).unwrap();
    answer(
        &mut library,
        &request,
        json!({"tracks": [track("a")], "total": 1}),
    );
    assert_eq!(
        library.shown.items[0].subtitle.as_deref(),
        Some("Joni — Blue · 2 plays")
    );
    let request = library.open(Mode::RecentlyPlayed).unwrap();
    answer(
        &mut library,
        &request,
        json!({"tracks": [track("a")], "total": 1}),
    );
    assert_eq!(
        library.shown.items[0].subtitle.as_deref(),
        Some("Joni — Blue · Mar 4, 2020")
    );
}

fn favorites() -> Value {
    json!({
        "artists": [artist("zappa")],
        "albums": [
            {"id": "hejira", "serverId": "s", "name": "Hejira", "artistId": "joni", "artistName": "Joni",
             "year": 1976, "trackCount": 9, "coverArtId": null},
            {"id": "hot", "serverId": "s", "name": "Hot Rats", "artistId": "zappa", "artistName": "Zappa",
             "year": 1969, "trackCount": 6, "coverArtId": null}
        ],
        "tracks": [
            {"id": "river", "serverId": "s", "title": "River", "artistId": "joni", "artistName": "Joni",
             "albumId": "blue", "albumName": "Blue", "trackNumber": 8, "duration": 10, "sizeBytes": 7,
             "coverArtId": null}
        ]
    })
}

#[test]
fn favorites_are_grouped_by_artist_and_only_favorites_are_inside() {
    let (mut library, _) = library(Content::Music, &["albums"]);
    let request = library.open(Mode::Favorites).unwrap();
    answer(&mut library, &request, favorites());
    assert_eq!(names(&library), ["Joni", "ZAPPA"]);
    let joni = library.shown.items[0].clone();
    assert_eq!(
        (joni.basket_id(), joni.basket_kind()),
        ("favorites:artist:joni", "FavoriteArtist")
    );
    assert_eq!((joni.count, joni.size), (2, 7));
    assert!(!joni.selectable());

    assert_eq!(library.enter(&joni), None, "what is needed is known");
    assert_eq!(names(&library), ["Blue", "Hejira"]);
    let blue = library.shown.items[0].clone();
    assert_eq!(
        (blue.basket_id(), blue.basket_kind()),
        ("favorites:album:blue", "FavoriteAlbum")
    );
    let hejira = library.shown.items[1].clone();
    assert_eq!(
        (hejira.basket_id(), hejira.basket_kind()),
        ("hejira", "MusicAlbum")
    );
    assert_eq!(library.enter(&blue), None);
    assert_eq!(names(&library), ["River"]);
    library.crumb(0);
    // All of a favorite album is favorite, so its tracks are asked for.
    assert_eq!(library.enter(&hejira).unwrap().method(), "browse.getAlbum");
}

#[test]
fn a_favorite_artist_shows_everything() {
    let (mut library, _) = library(Content::Music, &["albums"]);
    let request = library.open(Mode::Favorites).unwrap();
    answer(&mut library, &request, favorites());
    let zappa = library.shown.items[1].clone();
    assert_eq!(
        (zappa.basket_id(), zappa.basket_kind()),
        ("zappa", "MusicArtist")
    );
    let request = library.enter(&zappa).unwrap();
    assert_eq!(request.method(), "browse.getArtist");
    answer(
        &mut library,
        &request,
        json!({"albums": [album("apostrophe")]}),
    );
    let album = library.shown.items[0].clone();
    assert_eq!(album.basket_kind(), "MusicAlbum");
    assert_eq!(library.enter(&album).unwrap().method(), "browse.getAlbum");
}

#[test]
fn letters_filter_and_a_second_press_clears() {
    let (mut library, _) = library(Content::Music, &["albums"]);
    let request = library.open(Mode::Albums);
    assert_eq!(request, None, "already open");
    let mut library = {
        library.reset(Content::Music);
        library
    };
    let first = library.set_modes(vec!["albums".into()]).unwrap();
    answer(&mut library, &first, albums(50, 120));
    assert!(library.shows_quick_nav());
    let request = library.filter('Z').unwrap();
    assert_eq!(
        request.params(),
        json!({"letter": "Z", "startIndex": 0, "limit": 200})
    );
    answer(&mut library, &request, albums(2, 2));
    assert!(
        library.shows_quick_nav(),
        "the bar stays beside a short letter"
    );
    assert_eq!(library.filter('Z'), None, "the whole list is known");
    assert_eq!((library.letter, library.shown.items.len()), (None, 50));
}

#[test]
fn books_have_no_letter_bar_but_a_search() {
    let (mut library, request) = library(Content::Books, &["albums"]);
    answer(&mut library, &request.unwrap(), albums(50, 120));
    assert!(!library.shows_quick_nav());
    let request = library.search("emma").unwrap();
    assert_eq!(
        (request.method(), request.params()),
        ("browse.search", json!({"query": "emma"}))
    );
    answer(
        &mut library,
        &request,
        json!({"albums": [album("emma")], "possiblyTruncated": true}),
    );
    assert_eq!(library.shown.items[0].kind, "Book");
    assert!(library.shown.truncated);
    assert_eq!(library.remaining(), 0);
    assert_eq!(library.search(" "), None, "an empty search clears");
    assert_eq!(library.shown.items.len(), 50);
}

#[test]
fn a_book_tells_its_people_parts_and_chapters() {
    let (mut library, request) = library(Content::Books, &["albums"]);
    let book = json!({"id": "emma", "serverId": "s", "name": "Emma", "artistId": "ja", "artistName": "Jane Austen",
        "year": null, "trackCount": 2, "coverArtId": null, "presentationCredits": [
            {"name": "Jane Austen", "role": "author"}, {"name": "Prunella Scales", "role": "narrator"}]});
    answer(
        &mut library,
        &request.unwrap(),
        json!({"albums": [book], "total": 1}),
    );
    let emma = library.shown.items[0].clone();
    assert_eq!(
        emma.subtitle.as_deref(),
        Some("By Jane Austen · Narrated by Prunella Scales")
    );
    let request = library.enter(&emma).unwrap();
    let mut unknown = track("p2");
    (
        unknown["duration"],
        unknown["sizeBytes"],
        unknown["trackNumber"],
    ) = (json!(0), Value::Null, Value::Null);
    answer(
        &mut library,
        &request,
        json!({"tracks": [track("p1"), unknown],
        "chapters": [{"startSeconds": 0.0, "endSeconds": 61.5}, {"startSeconds": 61.5, "endSeconds": 3700.0}]}),
    );
    assert_eq!(library.shown.chapters, [(0.0, 61.5), (61.5, 3700.0)]);
    let parts = &library.shown.items;
    assert_eq!(parts[1].kind, "BookPart");
    let unknown = "Compatibility unknown until sync preview";
    assert_eq!(
        parts[0].subtitle.as_deref(),
        Some(&*format!("Part 1 · {unknown}"))
    );
    assert_eq!(
        parts[1].subtitle.as_deref(),
        Some(&*format!("Part 2 · {unknown}"))
    );
    assert_eq!((parts[0].size, parts[1].size), (5, 3600 * 16_000));
}

#[test]
fn authors_and_series_of_books_say_what_they_are() {
    let (mut library, request) = library(Content::Books, &["authors"]);
    let authors = json!({"artists": [{"id": "a", "name": "A", "albumCount": 1, "songCount": 8, "coverArtId": null}], "total": 1});
    answer(&mut library, &request.unwrap(), authors);
    let author = &library.shown.items[0];
    assert_eq!((author.basket_kind(), author.count), ("BookAuthor", 8));
    assert!(author.selectable() && !author.goes_in_playlists());
    let request = library.open(Mode::Series).unwrap();
    let list =
        |id| json!({"playlists": [{"id": id, "name": "X", "trackCount": 1, "durationSeconds": 1}]});
    answer(&mut library, &request, list("abs-series-1"));
    assert_eq!(
        library.shown.items[0].subtitle.as_deref(),
        Some("Series · Read only")
    );
    let request = library.open(Mode::Collections).unwrap();
    answer(&mut library, &request, list("abs-collection-1"));
    assert_eq!(
        library.shown.items[0].subtitle.as_deref(),
        Some("Collection · Read only")
    );
}

#[test]
fn a_search_shows_three_groups_and_is_kept_while_looking_inside() {
    let (mut library, _) = library(Content::Music, &["search", "albums"]);
    library.open(Mode::Search);
    let request = library.search("blue").unwrap();
    let found = json!({"artists": [artist("joni")], "albums": [album("blue"), album("bluer")],
        "tracks": [track("blues")], "possiblyTruncated": true});
    answer(&mut library, &request, found);
    let sections = &library.shown.sections;
    assert_eq!(
        sections[..],
        [(Mode::Artists, 1), (Mode::Albums, 2), (Mode::Tracks, 1)]
    );
    let joni = library.shown.items[0].clone();
    let request = library.enter(&joni).unwrap();
    answer(&mut library, &request, json!({"albums": [album("blue")]}));
    assert_eq!(library.home(), None);
    assert_eq!(library.shown.items.len(), 4);
    library.open(Mode::Albums);
    assert_eq!(library.open(Mode::Search), None);
    assert_eq!((library.shown.items.len(), &*library.query), (4, "blue"));
}

#[test]
fn pages_append_until_the_total_and_an_empty_one_ends_the_list() {
    let (mut library, first) = library(Content::Music, &["albums"]);
    assert!(library.load_more().is_none(), "one page at a time");
    answer(&mut library, &first.unwrap(), albums(50, 120));
    assert_eq!(library.remaining(), 70);
    let second = library.load_more().unwrap();
    assert_eq!(second.params(), json!({"startIndex": 50, "limit": 50}));
    answer(&mut library, &second, albums(50, 120));
    library.view = View::List;
    let third = library.load_more().unwrap();
    assert_eq!(
        third.params(),
        json!({"startIndex": 100, "limit": 200}),
        "a list loads as it scrolls"
    );
    answer(&mut library, &third, albums(0, 120));
    assert_eq!(library.remaining(), 0);
}

#[test]
fn an_answer_for_a_list_no_longer_shown_is_dropped() {
    let (mut library, first) = library(Content::Music, &["albums", "genres"]);
    let first = first.unwrap();
    let genres = library.open(Mode::Genres).unwrap();
    let page = Page::default();
    assert!(!library.apply(&first, Ok(page.clone())));
    assert!(library.loading);
    library.reset(Content::Music);
    assert!(!library.apply(&genres, Ok(page)));
}

#[test]
fn a_failed_page_keeps_what_is_shown_and_can_be_retried() {
    let (mut library, first) = library(Content::Music, &["albums"]);
    answer(&mut library, &first.unwrap(), albums(50, 70));
    let second = library.load_more().unwrap();
    library.apply(&second, Err("offline".into()));
    assert_eq!(library.error.as_deref(), Some("offline"));
    assert_eq!(library.shown.items.len(), 50);
    let again = library.retry().unwrap();
    assert_eq!(again.params(), second.params());
    assert!(library.error.is_none() && library.loading);
}

#[test]
fn a_list_that_failed_is_asked_again_on_the_way_back() {
    let (mut library, first) = library(Content::Music, &["albums", "genres"]);
    library.apply(&first.unwrap(), Err("offline".into()));
    library.open(Mode::Genres);
    assert!(library.open(Mode::Albums).is_some());
}

#[test]
fn a_list_returns_to_where_it_was_scrolled() {
    let (mut library, first) = library(Content::Music, &["albums"]);
    answer(&mut library, &first.unwrap(), albums(50, 50));
    assert_eq!(library.take_scroll(), None);
    library.keep_scroll((7, 12.0));
    let inside = library.shown.items[30].clone();
    let request = library.enter(&inside).unwrap();
    answer(&mut library, &request, json!({"tracks": []}));
    assert_eq!(library.take_scroll(), None);
    library.keep_scroll((0, 0.0));
    library.home();
    assert_eq!(library.take_scroll(), Some((7, 12.0)));
    assert_eq!(library.take_scroll(), None, "once");
}

#[test]
fn a_malformed_answer_is_an_error() {
    let (_, request) = library(Content::Music, &["albums"]);
    assert!(
        request
            .unwrap()
            .parse(json!({"artists": []}), &Strings::new("en"))
            .is_err()
    );
}

fn item(id: &str, kind: &'static str) -> Item {
    Item {
        id: id.into(),
        kind,
        ..Item::default()
    }
}

#[test]
fn a_range_skips_what_cannot_be_chosen() {
    let items = [
        item("a", "MusicAlbum"),
        item("b", "Playlist"),
        item("c", "Audio"),
        item("d", "Audio"),
    ];
    let mut selection = Selection::default();
    assert!(!selection.extend(2, &items), "nothing to start from");
    selection.toggle(2, &items);
    assert!(selection.extend(0, &items));
    assert_eq!(selection.len(), 2);
    assert!(selection.has("a") && selection.has("c") && !selection.has("b"));
    selection.toggle(1, &items);
    assert_eq!(selection.len(), 2, "a playlist has no checkbox");
    selection.toggle(0, &items);
    let chosen: Vec<_> = selection.of(&items).map(|item| &*item.id).collect();
    assert_eq!(chosen, ["c"]);
    selection.clear();
    assert!(selection.is_empty() && !selection.extend(3, &items));
}

#[test]
fn going_elsewhere_forgets_the_selection() {
    let (mut library, first) = library(Content::Music, &["albums", "genres"]);
    answer(&mut library, &first.unwrap(), albums(50, 50));
    let items = library.shown.items.clone();
    library.selection.toggle(0, &items);
    library.open(Mode::Genres);
    assert!(library.selection.is_empty());
}

#[test]
fn the_place_is_told_by_its_target() {
    let (mut library, first) = library(Content::Music, &["albums"]);
    answer(&mut library, &first.unwrap(), albums(1, 1));
    let blue = library.shown.items[0].clone();
    library.enter(&blue);
    assert_eq!(library.path[0].target, Target::Album("a0".into()));
}

#[test]
fn a_list_of_books_asks_for_pages_the_daemon_accepts() {
    // For books it refuses a start that is not a multiple of the size.
    let (mut library, first) = library(Content::Books, &["albums"]);
    library.view = View::List;
    answer(&mut library, &first.unwrap(), albums(50, 120));
    let second = library.load_more().unwrap();
    assert_eq!(second.params(), json!({"startIndex": 50, "limit": 50}));
}
