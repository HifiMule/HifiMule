//! Podcast shows, their episodes, and what their descriptions may hold.

use hifimule_cpui::client::RpcError;
use hifimule_cpui::state::description::{Span, describe};
use hifimule_cpui::state::podcasts::{Answer, Podcasts, Request, trouble};
use hifimule_cpui::text::Strings;
use serde_json::{Value, json};

fn show(id: usize) -> Value {
    json!({"type": "show", "id": format!("s{id}"), "title": format!("Show {id}"),
           "description": "<p>About</p>", "coverArtId": null, "episodeCount": 3})
}

fn episode(id: usize) -> Value {
    json!({"type": "episode", "id": format!("e{id}"), "showId": "s1", "showTitle": "Show 1",
           "title": format!("Episode {id}"), "description": null, "durationSeconds": 100,
           "publishedAt": "2024-05-06T00:00:00Z", "coverArtId": null})
}

fn many(range: std::ops::Range<usize>, entry: fn(usize) -> Value) -> Vec<Value> {
    range.map(entry).collect()
}

fn answer(podcasts: &mut Podcasts, request: &Request, result: Value) {
    let answer: Answer = request.parse(result).unwrap();
    assert!(podcasts.apply(request, Ok(answer)));
}

#[test]
fn shows_come_in_pages() {
    let mut podcasts = Podcasts::default();
    let request = podcasts.open_shows();
    assert_eq!(request.method(), "browse.listPodcastShows");
    assert_eq!(request.params(), json!({"startIndex": 0, "limit": 50}));
    answer(
        &mut podcasts,
        &request,
        json!({"shows": many(0..50, show), "total": 60}),
    );
    let request = podcasts.more_shows().unwrap();
    assert_eq!(request.params()["startIndex"], 50);
    answer(
        &mut podcasts,
        &request,
        json!({"shows": many(50..60, show), "total": 60}),
    );
    assert_eq!(podcasts.shows.len(), 60);
    assert!(podcasts.more_shows().is_none());
}

#[test]
fn a_search_finds_shows_and_episodes() {
    let mut podcasts = Podcasts::default();
    podcasts.draft = "  mule ".into();
    let request = podcasts.search();
    assert_eq!(
        (request.method(), request.params()),
        ("browse.search", json!({"query": "mule"}))
    );
    let found = json!({"shows": [show(1)], "episodes": [episode(2)], "possiblyTruncated": true});
    answer(&mut podcasts, &request, found);
    assert_eq!((podcasts.shows.len(), podcasts.episodes.len()), (1, 1));
    assert!(podcasts.truncated && podcasts.more_shows().is_none());
    podcasts.draft.clear();
    assert_eq!(podcasts.search().method(), "browse.listPodcastShows");
}

#[test]
fn a_show_lists_its_episodes_fifty_at_a_time() {
    let mut podcasts = Podcasts::default();
    let request = podcasts.open_show("s1");
    assert_eq!(request.method(), "browse.getPodcastShow");
    assert_eq!(
        request.params(),
        json!({"showId": "s1", "startIndex": 0, "limit": 5000})
    );
    let detail = json!({"show": show(1), "episodes": many(0..120, episode), "total": 120, "possiblyTruncated": false});
    answer(&mut podcasts, &request, detail);
    let open = podcasts.show.as_mut().unwrap();
    assert_eq!(
        (open.show.title.as_str(), open.shown().len()),
        ("Show 1", 50)
    );
    open.more();
    open.more();
    assert_eq!((open.shown().len(), open.has_more()), (120, false));
    assert_eq!(podcasts.open_shows().method(), "browse.listPodcastShows");
    assert!(podcasts.show.is_none());
}

#[test]
fn recent_episodes_are_not_repeated() {
    let mut podcasts = Podcasts::default();
    let request = podcasts.open_recent();
    assert_eq!(request.method(), "browse.listRecentPodcastEpisodes");
    let page = |range, count: usize| json!({"episodes": many(range, episode), "total": 80, "sourceCount": count});
    answer(&mut podcasts, &request, page(0..50, 50));
    let request = podcasts.more_recent().unwrap();
    assert_eq!(request.params(), json!({"startIndex": 50, "limit": 50}));
    // An episode published meanwhile moved the others down by one.
    answer(&mut podcasts, &request, page(49..60, 11));
    assert_eq!(podcasts.recent.episodes.len(), 60);
    // The server has no more, whatever total it named.
    podcasts.recent.offset = 50;
    let request = podcasts.more_recent().unwrap();
    answer(&mut podcasts, &request, page(0..0, 0));
    assert!(podcasts.more_recent().is_none());
}

#[test]
fn an_answer_for_a_page_no_longer_shown_is_dropped() {
    let mut podcasts = Podcasts::default();
    let shows = podcasts.open_shows();
    let recent = podcasts.open_recent();
    let page = shows.parse(json!({"shows": [], "total": 0})).unwrap();
    assert!(!podcasts.apply(&shows, Ok(page.clone())));
    podcasts.reset();
    assert!(!podcasts.apply(&recent, Ok(page)));
}

#[test]
fn an_episode_says_its_show_and_date_and_a_guess_of_its_size() {
    let mut podcasts = Podcasts::default();
    let request = podcasts.open_recent();
    let mut unknown = episode(2);
    unknown["durationSeconds"] = Value::Null;
    let page = json!({"episodes": [episode(1), unknown], "total": 2, "sourceCount": 2});
    answer(&mut podcasts, &request, page);
    let item = podcasts.recent.episodes[0].item(&Strings::ENGLISH);
    assert_eq!((item.kind, item.size), ("PodcastEpisode", 1_600_000));
    assert!(item.subtitle.unwrap().starts_with("Show 1 · "));
    assert_eq!(
        podcasts.recent.episodes[1].item(&Strings::ENGLISH).size,
        3600 * 16_000
    );
}

#[test]
fn failures_are_told_apart() {
    let error = |code: Value, data: Value| RpcError {
        code,
        message: "x".into(),
        data,
    };
    let forbidden = error(json!(-5), json!({"errorCode": "PROVIDER_FORBIDDEN"}));
    assert_eq!(trouble(&forbidden), "library.podcast.permission");
    let stale = error(json!(-5), json!({"errorCode": "STALE_CONFIGURATION"}));
    assert_eq!(trouble(&stale), "library.podcast.stale");
    assert_eq!(
        trouble(&error(json!(-4), Value::Null)),
        "library.podcast.stale"
    );
    assert_eq!(
        trouble(&error(json!(-1), Value::Null)),
        "library.podcast.unavailable"
    );
}

fn plain(source: &str) -> Vec<String> {
    let blocks = describe(source);
    let text = |spans: &Vec<Span>| spans.iter().map(|span| &*span.text).collect();
    blocks.iter().map(|block| text(&block.spans)).collect()
}

#[test]
fn words_between_angle_brackets_are_kept_in_plain_text() {
    assert_eq!(
        plain("1 < 2 & <me@example.com>\nnext"),
        ["1 < 2 & <me@example.com>", "next"]
    );
}

#[test]
fn a_description_keeps_simple_markup_and_drops_the_rest() {
    let source = "<div><p>One <b>bold</b> &amp; <i>it&#8217;s</i></p><script>alert('<p>x</p>')</script>\
                  <style>p{}</style><ul><li>first</li><li>second</li></ul><ol><li>a</li></ol>tail</div>";
    assert_eq!(
        plain(source),
        ["One bold & it’s", "• first", "• second", "1. a", "tail"]
    );
    let blocks = describe(source);
    assert!(
        blocks[0]
            .spans
            .iter()
            .any(|span| span.bold && span.text == "bold")
    );
    assert!(
        blocks[0]
            .spans
            .iter()
            .any(|span| span.italic && span.text == "it’s")
    );
}

#[test]
fn only_web_links_can_be_followed() {
    let link = |source: &str| describe(source)[0].spans[0].link.clone();
    let web = r#"<a href="https://example.com/a?b=1&amp;c=2">here</a>"#;
    assert_eq!(link(web).as_deref(), Some("https://example.com/a?b=1&c=2"));
    assert_eq!(link("<a href='javascript:alert(1)'>here</a>"), None);
    assert_eq!(link("<a href='file:///etc/passwd'>here</a>"), None);
    assert_eq!(
        link("<a href=' https://example.com/'>here</a>").as_deref(),
        Some("https://example.com/")
    );
}

#[test]
fn broken_markup_does_not_break_the_reader() {
    for source in [
        "<p",
        "<p>&",
        "<p>&#xffffffff;",
        "<script>never closed",
        "</li></ul><p>é</p",
        "<a href=\"x",
    ] {
        describe(source);
    }
    let deep = "<b>".repeat(100_000);
    describe(&deep);
}

#[test]
fn unknown_markup_is_dropped_but_not_what_follows_it() {
    assert_eq!(plain("<p>Hi</p><o:p></o:p><p>rest</p>"), ["Hi", "rest"]);
    assert_eq!(
        plain("<p>a<my-tag>b</my-tag> <me@example.com>c</p>"),
        ["ab c"]
    );
    assert_eq!(
        plain("<p>a<!-- <b>hidden</b> --> b</p></ x><p>c</p>"),
        ["a b", "c"]
    );
    assert_eq!(plain("<p don't>a</p><p>b</p>"), ["a", "b"]);
}

#[test]
fn hostile_markup_is_read_quickly() {
    let started = std::time::Instant::now();
    for piece in [
        "<a ",
        "<x <y ",
        "<a \"",
        "<!--",
        "<script></x ",
        "<p></x ",
        "<a href='",
        "</",
        "&",
    ] {
        let source = piece.repeat(300_000 / piece.len());
        describe(&source);
        describe(&format!("{source}>"));
        describe(&format!("<p>{source}"));
        describe(&format!("<script>{source}"));
    }
    let closings = "</scriptx ".repeat(30_000);
    describe(&format!("<p><script>{closings}>"));
    let spent = started.elapsed();
    assert!(spent.as_secs() < 5, "{spent:?}");
}
