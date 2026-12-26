//! Serves a made-up library to either desktop UI, from a profile folder of its own:
//!
//! ```text
//! cargo run --release -p hifimule-cpui --example fake_daemon -- /absolute/empty/folder 5000
//! HIFIMULE_APP_DATA_DIR=/absolute/empty/folder cargo run --release -p hifimule-cpui
//! ```
//!
//! The number is of artists and of albums. Add `all` to answer them at once instead of page by page, as
//! if "Load more" had been pressed to the end, `empty` to begin without a
//! server, and `playing` to have something played and something saved. Nothing is
//! read from or written to a real library.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;

use hifimule_lifecycle::{OwnerDescriptor, OwnerGuard, PROTOCOL_VERSION};
use serde_json::{Value, json};

#[path = "../tests/support/cover.rs"]
mod cover;
#[path = "../tests/support/world.rs"]
mod world;

use world::{World, server};

fn main() {
    let mut arguments = std::env::args().skip(1);
    let folder = PathBuf::from(arguments.next().expect("a profile folder"));
    assert!(folder.is_absolute(), "the profile folder must be absolute");
    std::fs::create_dir_all(&folder).unwrap();
    let albums = arguments.next().map_or(5000, |n| n.parse().unwrap());
    let words: Vec<String> = arguments.collect();
    let said = |word: &str| words.iter().any(|said| said == word);
    let library = Arc::new(World {
        albums,
        artists: albums,
        at_once: said("all"),
        ..World::default()
    });
    if said("empty") {
        library.servers.lock().unwrap().clear();
        *library.selected.lock().unwrap() = None;
    } else {
        let more = [server("2", "books"), server("3", "podcasts")];
        library.servers.lock().unwrap().extend(more);
    }
    if said("playing") {
        let mut player = world::player::Player::playing(120, 3);
        player.save("Evening", &world::player::uuid(90));
        *library.player.lock().unwrap() = player;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut owner = OwnerGuard::acquire(&folder).unwrap();
    let port = listener.local_addr().unwrap().port();
    let descriptor = owner.publish_ready(port).unwrap();
    println!("{albums} albums on port {port}");
    for stream in listener.incoming().flatten() {
        let (descriptor, library) = (descriptor.clone(), library.clone());
        std::thread::spawn(move || {
            let _ = serve(stream, &descriptor, &library);
        });
    }
}

fn serve(stream: TcpStream, owner: &OwnerDescriptor, library: &World) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
        let (mut length, mut allowed) = (0, false);
        loop {
            let mut header = String::new();
            reader.read_line(&mut header)?;
            let Some((name, value)) = header.trim_end().split_once(": ") else {
                break;
            };
            if name.eq_ignore_ascii_case("content-length") {
                length = value.parse().unwrap_or(0);
            } else if name.eq_ignore_ascii_case("authorization") {
                allowed = value.strip_prefix("Bearer ") == Some(&owner.token);
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let (status, kind, answer) = if !allowed {
            ("401 Unauthorized", "text/plain", Vec::new())
        } else if let Some(id) = path.strip_prefix("/jellyfin/image/") {
            let id = id.split('?').next().unwrap_or(id);
            println!("image {id}");
            ("200 OK", "image/jpeg", cover::cover(id))
        } else {
            let request: Value = serde_json::from_slice(&body).unwrap_or_default();
            let method = request["method"].as_str().unwrap_or_default();
            if !matches!(method, "daemon.health" | "playback.getSession") {
                println!("{method}");
            }
            let answer = match answer(method, &request["params"], owner, library) {
                Some(result) => json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }),
                None => json!({ "jsonrpc": "2.0", "id": request["id"],
                    "error": { "code": -32601, "message": format!("no {method} here") } }),
            };
            (
                "200 OK",
                "application/json",
                answer.to_string().into_bytes(),
            )
        };
        let stream = reader.get_mut();
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            answer.len()
        )?;
        stream.write_all(&answer)?;
    }
}

fn answer(method: &str, params: &Value, owner: &OwnerDescriptor, library: &World) -> Option<Value> {
    if method == "daemon.health" {
        return Some(json!({ "data": {
            "protocolVersion": PROTOCOL_VERSION, "instanceId": owner.instance_id, "status": "ok",
        } }));
    }
    library.answer(method, params)
}
