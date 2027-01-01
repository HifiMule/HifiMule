//! The Tracks mode: artists and albums above, their tracks below.

use hifimule_cpui::state::library::{Item, Page};
use hifimule_cpui::state::tracks::{Part, Request, Tracks};
use serde_json::{Value, json};

fn page(prefix: &str, start: usize, count: usize, total: usize) -> Page {
    let items = (start..start + count).map(|i| Item {
        id: format!("{prefix}{i}"),
        name: format!("{prefix} {i}"),
        kind: "Audio",
        ..Item::default()
    });
    let mut page = Page::default();
    page.items = items.collect();
    page.total = total;
    page
}

fn calls(requests: &[Request]) -> Vec<(&'static str, Value)> {
    requests.iter().map(|r| (r.method(), r.params())).collect()
}

fn opened() -> Tracks {
    let mut tracks = Tracks::default();
    let requests = tracks.open();
    assert_eq!(
        calls(&requests),
        [
            ("browse.listArtists", json!({"startIndex": 0, "limit": 200})),
            ("browse.listAlbums", json!({"startIndex": 0, "limit": 50})),
            ("browse.listTracks", json!({"startIndex": 0, "limit": 200})),
        ]
    );
    let pages = [
        page("artist", 0, 200, 300),
        page("album", 0, 50, 90),
        page("track", 0, 200, 900),
    ];
    for (request, page) in requests.iter().zip(pages) {
        assert!(tracks.apply(request, Ok(page)));
    }
    tracks
}

#[test]
fn it_opens_once_and_keeps_its_place() {
    let mut tracks = opened();
    tracks.pick_artist(Some("artist1".into()));
    assert!(tracks.open().is_empty(), "coming back asks nothing");
    assert_eq!(tracks.artist.as_deref(), Some("artist1"));
}

#[test]
fn an_artist_narrows_albums_and_tracks() {
    let mut tracks = opened();
    tracks.pick_album(Some("album1".into()));
    let requests = tracks.pick_artist(Some("artist1".into()));
    assert_eq!(
        calls(&requests),
        [
            ("browse.getArtist", json!({"artistId": "artist1"})),
            (
                "browse.listTracks",
                json!({"artistId": "artist1", "startIndex": 0, "limit": 200})
            ),
        ]
    );
    assert_eq!(tracks.album, None);
    tracks.apply(&requests[0], Ok(page("album", 0, 40, 40)));
    assert!(!tracks.shows_letters(Part::Albums), "an artist has few");
    let requests = tracks.pick_album(Some("album2".into()));
    let both = json!({"artistId": "artist1", "albumId": "album2", "startIndex": 0, "limit": 200});
    assert_eq!(calls(&requests), [("browse.listTracks", both)]);
    let requests = tracks.pick_artist(None);
    assert_eq!(requests[0].method(), "browse.listAlbums");
}

#[test]
fn picking_the_same_again_asks_nothing() {
    let mut tracks = opened();
    assert!(tracks.pick_artist(None).is_empty());
    assert!(tracks.pick_album(None).is_empty());
}

#[test]
fn letters_toggle_and_stay_beside_a_short_list() {
    let mut tracks = opened();
    assert!(tracks.shows_letters(Part::Artists) && tracks.shows_letters(Part::Albums));
    let request = tracks.filter(Part::Artists, 'Q').unwrap();
    assert_eq!(
        request.params(),
        json!({"letter": "Q", "startIndex": 0, "limit": 200})
    );
    tracks.apply(&request, Ok(page("artist", 0, 1, 1)));
    assert!(tracks.shows_letters(Part::Artists));
    let request = tracks.filter(Part::Artists, 'Q').unwrap();
    assert_eq!(request.params(), json!({"startIndex": 0, "limit": 200}));
}

#[test]
fn pages_follow_by_what_the_server_sent_not_by_what_was_new() {
    let mut tracks = opened();
    let request = tracks.more(Part::Tracks).unwrap();
    assert_eq!(request.params()["startIndex"], 200);
    assert!(tracks.more(Part::Tracks).is_none(), "one page at a time");
    // The server repeats the last hundred.
    assert!(tracks.apply(&request, Ok(page("track", 100, 200, 900))));
    assert_eq!(tracks.tracks.items.len(), 300);
    let request = tracks.more(Part::Tracks).unwrap();
    assert_eq!(request.params()["startIndex"], 400);
    tracks.apply(&request, Ok(page("track", 400, 20, 900)));
    assert!(
        tracks.more(Part::Tracks).is_none(),
        "a short page is the last"
    );
}

#[test]
fn a_late_answer_for_another_choice_is_dropped() {
    let mut tracks = opened();
    let late = tracks.more(Part::Tracks).unwrap();
    let requests = tracks.pick_artist(Some("artist1".into()));
    assert!(!tracks.apply(&late, Ok(page("track", 200, 200, 900))));
    assert!(tracks.apply(&requests[1], Ok(page("track", 0, 1, 1))));
    tracks.reset();
    assert!(!tracks.apply(&requests[0], Ok(page("album", 0, 1, 1))));
}

#[test]
fn a_failed_page_waits_to_be_asked_again() {
    let mut tracks = opened();
    let request = tracks.more(Part::Tracks).unwrap();
    tracks.apply(&request, Err("offline".into()));
    assert!(tracks.tracks.failed);
    assert!(
        tracks.more(Part::Tracks).is_none(),
        "scrolling must not hammer the server"
    );
    assert_eq!(
        tracks.retry(Part::Tracks).unwrap().params()["startIndex"],
        200
    );
}

#[test]
fn a_new_list_of_tracks_forgets_the_selection() {
    let mut tracks = opened();
    let items = tracks.tracks.items.clone();
    tracks.selection.toggle(3, &items);
    tracks.pick_album(Some("album1".into()));
    assert!(tracks.selection.is_empty());
}
