//! Servers, signing in to them, and quitting.

mod support;

use hifimule_cpui::client::RpcError;
use hifimule_cpui::state::login::{
    Login, Outcome, Provider, Purpose, Step, connect, sends_cleartext,
};
use hifimule_cpui::state::servers::Server;
use hifimule_cpui::state::shutdown::Shutdown;
use hifimule_cpui::text::{Strings, describe_error};
use serde_json::{Value, json};
use support::Fake;
use support::world::World;

fn server(fields: Value) -> Server {
    let mut server = json!({"id": "1", "serverId": "s", "url": "https://music.example.com:8096/x",
        "serverType": "jellyfin", "username": "ann", "name": null, "icon": null, "selected": true});
    for (name, value) in fields.as_object().unwrap() {
        server[name] = value.clone();
    }
    serde_json::from_value(server).unwrap()
}

#[test]
fn a_server_goes_by_its_name_else_by_its_kind() {
    let text = Strings::new("en");
    let plain = server(json!({}));
    assert_eq!(plain.label(&text), "Jellyfin");
    assert_eq!(plain.icon(), "collection-play");
    assert_eq!(
        plain.detail(&text),
        "Jellyfin - ann - music.example.com:8096"
    );
    let named = server(json!({"name": "Home", "icon": "disc", "serverType": "openSubsonic"}));
    assert_eq!(
        (named.label(&text).as_str(), named.icon()),
        ("Home", "disc")
    );
    let podcasts = server(json!({"serverType": "audiobookshelf", "libraryRole": "podcast"}));
    assert_eq!(podcasts.icon(), "broadcast-pin");
}

#[test]
fn a_password_sent_in_the_clear_is_warned_about() {
    for url in [
        "http://music.example.com",
        "http://192.168.1.4:4533",
        "HTTP://nas",
        "http://127.example.com",
    ] {
        assert!(sends_cleartext(url), "{url}");
    }
    for url in [
        "https://music.example.com",
        "http://localhost:4533",
        "http://127.0.0.1",
        "http://[::1]:80",
        "nas",
        "",
    ] {
        assert!(!sends_cleartext(url), "{url}");
    }
}

fn filled() -> Login {
    let mut login = Login::new(Purpose::Add);
    login.url = " https://music.example.com ".into();
    login.username = "ann".into();
    login.password = "secret".into();
    login
}

#[test]
fn the_detected_kind_names_the_server_until_it_is_named() {
    let mut login = filled();
    let probe = login.url_changed().unwrap();
    assert!(login.detected(probe, Some("jellyfin".into()), &Strings::new("en")));
    assert_eq!(
        (login.name.as_str(), login.icon.as_str()),
        ("Jellyfin", "collection-play")
    );
    login.name = "Attic".into();
    login.icon = "disc".into();
    login.icon_edited = true;
    let probe = login.url_changed().unwrap();
    login.detected(probe, Some("subsonic".into()), &Strings::new("en"));
    assert_eq!(
        (login.name.as_str(), login.icon.as_str()),
        ("Attic", "disc")
    );
}

#[test]
fn a_late_answer_about_another_address_is_dropped() {
    let mut login = filled();
    let first = login.url_changed().unwrap();
    let second = login.url_changed().unwrap();
    assert!(!login.detected(first, Some("jellyfin".into()), &Strings::new("en")));
    login.provider = Provider::Subsonic;
    login.provider_changed(&Strings::new("en"));
    assert!(!login.detected(second, Some("jellyfin".into()), &Strings::new("en")));
    assert_eq!(login.name, "Subsonic");
    assert_eq!(login.url_changed(), None, "the kind is chosen");
}

#[test]
fn an_incomplete_form_is_not_sent() {
    let mut login = filled();
    login.password.clear();
    assert!(login.submit().is_none());
    login.password = "secret".into();
    assert!(login.submit().is_some());
    assert!(login.busy && login.submit().is_none(), "once at a time");
}

#[test]
fn music_servers_connect_in_one_step() {
    let daemon = Fake::default();
    let mut login = filled();
    login.name = "Home".into();
    login.icon = "server".into();
    let outcome = connect(&daemon, login.submit().unwrap(), &Strings::new("en"));
    assert_eq!(outcome, Outcome::Connected(Some("new".into())));
    let calls = daemon.calls.lock().unwrap();
    assert_eq!(
        calls[0],
        (
            "server.probe".into(),
            json!({"url": "https://music.example.com"})
        )
    );
    let expected = json!({"url": "https://music.example.com", "serverType": "auto", "username": "ann",
                          "password": "secret", "name": "Home", "icon": "server"});
    assert_eq!(calls[1], ("server.connect".into(), expected));
}

#[test]
fn a_detected_audiobookshelf_offers_its_libraries() {
    let daemon = Fake {
        world: World {
            server_type: "audiobookshelf",
            ..World::default()
        },
        ..Fake::default()
    };
    let mut login = filled();
    let outcome = connect(&daemon, login.submit().unwrap(), &Strings::new("en"));
    login.answer(outcome.clone());
    let Step::Choose {
        setup,
        libraries,
        choice,
    } = &mut login.step
    else {
        panic!("{outcome:?}");
    };
    // The one without a usable name is left out.
    let names: Vec<_> = libraries.iter().map(|library| &*library.name).collect();
    assert_eq!(
        (setup.as_str(), names.as_slice()),
        ("setup", &["Novels", "Talks"][..])
    );
    assert_eq!(*choice, "");
    assert!(login.commit(&Strings::new("en")).is_none());
    assert!(login.error.is_some(), "a library must be chosen");
    let Step::Choose { choice, .. } = &mut login.step else {
        unreachable!()
    };
    *choice = "talks".into();
    let submission = login.commit(&Strings::new("en")).unwrap();
    let outcome = connect(&daemon, submission, &Strings::new("en"));
    assert_eq!(outcome, Outcome::Connected(Some("new".into())));
    let calls = daemon.calls.lock().unwrap();
    let expected = json!({"setupId": "setup", "choiceId": "talks"});
    assert_eq!(
        *calls.last().unwrap(),
        ("server.audiobookshelf.commit".into(), expected)
    );
}

#[test]
fn a_failed_commit_returns_to_the_form() {
    let mut login = filled();
    login.step = Step::Choose {
        setup: "setup".into(),
        libraries: Vec::new(),
        choice: String::new(),
    };
    login.busy = true;
    login.answer(Outcome::Failed("expired".into()));
    assert!(matches!(login.step, Step::Form));
    assert_eq!(
        (login.busy, login.error.as_deref()),
        (false, Some("expired"))
    );
    assert_eq!(login.pending_setup(), None);
}

#[test]
fn signing_in_again_to_audiobookshelf_takes_only_the_password() {
    let daemon = Fake::default();
    let mut login = Login::new(Purpose::Renew {
        id: "7".into(),
        server_type: "audiobookshelf".into(),
    });
    assert!(login.password_only());
    login.password = "secret".into();
    let outcome = connect(&daemon, login.submit().unwrap(), &Strings::new("en"));
    assert_eq!(outcome, Outcome::Connected(None));
    let calls = daemon.calls.lock().unwrap();
    assert_eq!(
        calls[0],
        (
            "server.reauthenticate".into(),
            json!({"id": "7", "password": "secret"})
        )
    );
}

#[test]
fn signing_in_again_elsewhere_keeps_the_name() {
    let daemon = Fake::default();
    let mut login = filled();
    login.purpose = Purpose::Renew {
        id: "7".into(),
        server_type: "jellyfin".into(),
    };
    connect(&daemon, login.submit().unwrap(), &Strings::new("en"));
    let calls = daemon.calls.lock().unwrap();
    assert!(calls.last().unwrap().1["name"].is_null());
}

#[test]
fn secrets_are_not_shown_in_debug_output() {
    let mut login = filled();
    let submission = login.submit().unwrap();
    assert!(!format!("{login:?}{submission:?}").contains("secret"));
}

#[test]
fn errors_of_the_daemon_are_said_in_the_interfaces_language() {
    let text = Strings::new("fr");
    let error = |message: &str, data: Value| RpcError {
        code: json!(-1),
        message: message.into(),
        data,
    };
    let keyed = error("x", json!({"i18nKey": "error.audiobookshelf.forbidden"}));
    assert_eq!(
        describe_error(&keyed, &text),
        text.get("error.audiobookshelf.forbidden")
    );
    let unknown = "provider capability is unsupported: Unknown server type at this URL";
    assert_eq!(
        describe_error(&error(unknown, Value::Null), &text),
        text.get("error.unknown_server_type")
    );
    assert_eq!(
        describe_error(&error("disk full", Value::Null), &text),
        "disk full"
    );
    assert_eq!(
        describe_error(&error(" ", Value::Null), &text),
        text.get("error.unknown_rpc")
    );
}

fn health(phase: &str, checkpoint: Value, code: Value) -> Value {
    json!({"status": "stopping", "instanceId": "i", "errorCode": code, "shutdown": {
        "shutdownId": "q", "phase": phase, "elapsedMs": 1, "deadlineExceeded": false,
        "activeOperationCount": 2, "pendingMutationCount": 3, "sessionCheckpoint": checkpoint}})
}

#[test]
fn quitting_says_what_it_waits_for() {
    let text = Strings::new("en");
    let mut quit = Shutdown::observe(&health("draining", Value::Null, Value::Null)).unwrap();
    assert!(quit.message(&text).starts_with("Waiting for 2 sync"));
    assert_eq!(quit.retry(), None);
    quit.update(&health("draining", json!("failed"), Value::Null));
    let (method, params) = quit.retry().unwrap();
    assert_eq!(method, "playback.retryCheckpoint");
    assert_eq!(
        params,
        json!({"schemaVersion": 1, "instanceId": "i", "shutdownId": "q"})
    );
    assert!(!quit.can_continue());
    quit.lost();
    assert_eq!(
        quit.message(&text),
        text.get("lifecycle.shutdown_unreachable")
    );
}

#[test]
fn a_quit_that_never_began_can_be_dropped() {
    let mut failed = health("fenceFailed", Value::Null, json!("QUIT_PERSISTENCE_FAILED"));
    failed["status"] = json!("ready");
    let quit = Shutdown::observe(&failed).unwrap();
    assert!(quit.can_continue());
    assert_eq!(quit.retry().unwrap().0, "daemon.retryQuit");
    assert_eq!(
        quit.message(&Strings::new("en")),
        "Quit could not be started safely. Retry Quit."
    );
}

#[test]
fn another_daemons_quit_is_ignored() {
    let mut quit = Shutdown::observe(&health("draining", Value::Null, Value::Null)).unwrap();
    let mut other = health("draining", json!("failed"), Value::Null);
    other["instanceId"] = json!("another");
    quit.update(&other);
    assert_eq!(quit.retry(), None);
    let mut later = health("draining", json!("failed"), Value::Null);
    later["shutdown"]["shutdownId"] = json!("other");
    quit.update(&later);
    assert_eq!(quit.retry(), None);
    assert!(Shutdown::observe(&json!({"status": "ready", "shutdown": null})).is_none());
}
