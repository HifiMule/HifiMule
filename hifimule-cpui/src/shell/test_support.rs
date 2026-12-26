//! A daemon double on a real loopback socket, for the client's tests.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::startup::StartupCoordinator;

pub struct Request {
    pub path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<String> {
        let found = self.headers.iter().find(|(key, _)| key == name);
        found.map(|(_, value)| value.clone())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

pub struct Reply(String, Vec<u8>);

impl Reply {
    pub fn json(value: Value) -> Reply {
        Reply("200 OK".into(), value.to_string().into_bytes())
    }

    pub fn bytes(bytes: Vec<u8>) -> Reply {
        Reply("200 OK".into(), bytes)
    }

    pub fn status(status: u16) -> Reply {
        Reply(format!("{status} Status"), Vec::new())
    }

    pub fn redirect(to: &str) -> Reply {
        Reply(format!("302 Found\r\nLocation: {to}"), Vec::new())
    }
}

pub struct Server {
    port: u16,
    instance: Arc<Mutex<String>>,
    health: Arc<AtomicUsize>,
}

impl Server {
    pub fn start(answer: impl Fn(Request) -> Reply + Send + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let instance = Arc::new(Mutex::new("owner".to_owned()));
        let health = Arc::new(AtomicUsize::new(0));
        let (named, checks) = (instance.clone(), health.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut reader = BufReader::new(stream.unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let path = line.split(' ').nth(1).unwrap().to_owned();
                let mut headers = Vec::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let Some((name, value)) = line.trim_end().split_once(": ") else {
                        break;
                    };
                    headers.push((name.to_ascii_lowercase(), value.to_owned()));
                }
                let mut request = Request {
                    path,
                    headers,
                    body: Vec::new(),
                };
                let length = request.header("content-length");
                request.body = vec![0; length.map_or(0, |n| n.parse().unwrap())];
                reader.read_exact(&mut request.body).unwrap();
                let is_health =
                    !request.body.is_empty() && request.json()["method"] == "daemon.health";
                let Reply(status, body) = if is_health {
                    checks.fetch_add(1, Ordering::Relaxed);
                    Reply::json(json!({"result": {"data": {
                        "protocolVersion": hifimule_lifecycle::PROTOCOL_VERSION,
                        "instanceId": *named.lock().unwrap(),
                        "status": "ok",
                    }}}))
                } else {
                    answer(request)
                };
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        Server {
            port,
            instance,
            health,
        }
    }

    pub fn impersonate(&self, instance: &str) {
        *self.instance.lock().unwrap() = instance.to_owned();
    }

    pub fn health_checks(&self) -> usize {
        self.health.load(Ordering::Relaxed)
    }
}

pub fn coordinator_for(server: &Server) -> StartupCoordinator {
    let coordinator = StartupCoordinator::new(None, None);
    coordinator.observe(hifimule_lifecycle::OwnerDescriptor {
        schema_version: 1,
        protocol_version: hifimule_lifecycle::PROTOCOL_VERSION,
        instance_id: "owner".into(),
        pid: 123,
        port: server.port,
        token: "a".repeat(64),
        launch_generation: "0".into(),
    });
    coordinator
}
