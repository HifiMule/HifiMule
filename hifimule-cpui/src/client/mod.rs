//! The daemon's JSON-RPC and artwork endpoints, on this computer only.

use std::io::Read;
use std::time::Duration;

use hifimule_lifecycle::{LifecycleState, OwnerDescriptor};
use serde_json::{Value, json};

use crate::shell::startup::StartupCoordinator;

const MAX_IMAGE_BYTES: usize = 16 << 20;
const IMAGE_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    /// `OWNER_CHANGED` and the like for this computer, a number for the daemon's own errors.
    pub code: Value,
    pub message: String,
    pub data: Value,
}

pub struct Client {
    http: reqwest::blocking::Client,
    startup: StartupCoordinator,
}

impl Client {
    pub fn new(startup: StartupCoordinator) -> Result<Client, String> {
        let http = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            // Set per request: some calls legitimately take minutes.
            .timeout(None)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Client { http, startup })
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let local = |code: &str, message: String| RpcError {
            code: code.into(),
            message,
            data: Value::Null,
        };
        let changed = |message: String| local("OWNER_CHANGED", message);
        let (epoch, owner) = self.startup.bound_owner().map_err(changed)?;
        let checking = method == "daemon.health";
        if !checking {
            self.validate(&owner, method, &params)?;
        }
        if !self.startup.current(epoch) {
            return Err(changed("OWNER_CHANGED: observation expired".into()));
        }
        let body = json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 1 });
        let mut request = self
            .http
            .post(format!("http://127.0.0.1:{}", owner.port))
            .bearer_auth(&owner.token)
            .json(&body);
        if checking {
            request = request.timeout(hifimule_lifecycle::HEALTH_TIMEOUT);
        } else if matches!(
            method,
            "get_daemon_state"
                | "sync_get_operation_status"
                | "playback.getSession"
                | "playback.listOutputs"
                | "playback.listLiveReports"
                | "playback.getFeedback"
                | "playback.saveSnapshot"
                | "playback.getSnapshot"
                | "playback.listSnapshots"
                | "playback.listSnapshotEntries"
                | "playback.getSnapshotPlaylistExport"
        ) {
            // Polling must settle, so that the next poll can recover.
            request = request.timeout(POLL_TIMEOUT);
        }
        let response = request
            .send()
            .map_err(|error| changed(format!("RPC connection failed: {error}")))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(local(
                "LOCAL_ACCESS_DENIED",
                "Local daemon access was rejected".into(),
            ));
        }
        let mut data: Value = response
            .json()
            .map_err(|error| local("", format!("RPC response parse failed: {error}")))?;
        if !self.startup.current(epoch) {
            return Err(changed("OWNER_CHANGED: observation expired".into()));
        }
        if checking {
            let state = hifimule_lifecycle::validate_health_response(&data, &owner)
                .map_err(|error| local(error.code().as_str(), error.to_string()))?;
            self.startup.record_health(epoch, &owner, state);
        }
        if let Some(error) = data.get_mut("error").filter(|error| !error.is_null()) {
            return Err(RpcError {
                code: error["code"].take(),
                message: error["message"].as_str().unwrap_or_default().to_owned(),
                data: error["data"].take(),
            });
        }
        if method == "get_daemon_state" {
            self.startup.record_hydrated(epoch, owner);
        }
        Ok(data["result"].take())
    }

    /// Confirms, before every request, that the daemon there is still the one verified at startup.
    fn validate(
        &self,
        owner: &OwnerDescriptor,
        method: &str,
        params: &Value,
    ) -> Result<(), RpcError> {
        let failed = |code: &str, message: &str| RpcError {
            code: code.into(),
            message: format!("{code}: {message}"),
            data: Value::Null,
        };
        let response = self
            .http
            .post(format!("http://127.0.0.1:{}", owner.port))
            .bearer_auth(&owner.token)
            .json(&json!({ "jsonrpc": "2.0", "method": "daemon.health", "params": {}, "id": 1 }))
            .timeout(hifimule_lifecycle::HEALTH_TIMEOUT)
            .send()
            .map_err(|_| failed("OWNER_CHANGED", "local daemon health check failed"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(failed(
                "LOCAL_ACCESS_DENIED",
                "local daemon rejected access",
            ));
        }
        let data: Value = response.json().map_err(|_| {
            failed(
                "OWNER_CHANGED",
                "local daemon health response was malformed",
            )
        })?;
        let retrying_quit = method == "playback.retryCheckpoint";
        match hifimule_lifecycle::validate_health_response(&data, owner) {
            Ok(LifecycleState::Ready) if !retrying_quit => Ok(()),
            Ok(LifecycleState::Stopping) if retrying_quit => {
                if checkpoint_retry_applies(&data, owner, params) {
                    Ok(())
                } else {
                    Err(failed(
                        "OWNER_CHANGED",
                        "checkpoint retry observation expired",
                    ))
                }
            }
            Ok(_) => Err(failed("DAEMON_STOPPED", "local daemon is stopping")),
            Err(error) => Err(failed(
                error.code().as_str(),
                "local health validation failed",
            )),
        }
    }

    pub fn image(&self, id: &str, height: u32, quality: u32) -> Result<Vec<u8>, String> {
        let (epoch, owner) = self.startup.bound_owner()?;
        self.validate(&owner, "image", &Value::Null)
            .map_err(|error| error.message)?;
        let mut url = reqwest::Url::parse(&format!("http://127.0.0.1:{}", owner.port))
            .map_err(|error| error.to_string())?;
        url.path_segments_mut()
            .map_err(|()| "Invalid daemon image URL")?
            .extend(["jellyfin", "image", id]);
        url.query_pairs_mut()
            .append_pair("maxHeight", &height.to_string())
            .append_pair("quality", &quality.to_string());
        let response = self
            .http
            .get(url)
            .bearer_auth(&owner.token)
            .timeout(IMAGE_TIMEOUT)
            .send()
            .map_err(|error| format!("Image fetch failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("Image fetch returned {}", response.status()));
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("Image read failed: {error}"))?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err("Image response exceeds 16 MiB".into());
        }
        if !self.startup.current(epoch) {
            return Err("OWNER_CHANGED: observation expired".into());
        }
        Ok(bytes)
    }
}

/// A stopping daemon accepts one call: saving the session again, for the very Quit observed.
fn checkpoint_retry_applies(health: &Value, owner: &OwnerDescriptor, params: &Value) -> bool {
    let shutdown = &health["result"]["data"]["shutdown"];
    params["schemaVersion"] == 1
        && params["instanceId"].as_str() == Some(owner.instance_id.as_str())
        && params["shutdownId"].as_str().is_some()
        && params["shutdownId"] == shutdown["shutdownId"]
        && matches!(
            shutdown["sessionCheckpoint"].as_str(),
            Some("failed" | "pending")
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::test_support::{Reply, Server, coordinator_for};

    fn code(error: &RpcError) -> &str {
        error.code.as_str().unwrap_or("")
    }

    #[test]
    fn a_call_checks_the_owner_then_returns_the_result() {
        let server = Server::start(|request| {
            assert_eq!(
                request.header("authorization"),
                Some(format!("Bearer {}", "a".repeat(64)))
            );
            assert_eq!(request.json()["method"], "browse.listModes");
            Reply::json(json!({"result": {"modes": ["albums"]}}))
        });
        let client = Client::new(coordinator_for(&server)).unwrap();
        let result = client.call("browse.listModes", json!({})).unwrap();
        assert_eq!(result["modes"][0], "albums");
        assert_eq!(server.health_checks(), 1);
    }

    #[test]
    fn a_daemon_error_keeps_its_code_message_and_data() {
        let server = Server::start(|_| {
            Reply::json(json!({"error": {"code": -8, "message": "expired", "data": {"id": "s"}}}))
        });
        let client = Client::new(coordinator_for(&server)).unwrap();
        let error = client.call("server.list", json!({})).unwrap_err();
        assert_eq!(error.code, json!(-8));
        assert_eq!(
            (error.message.as_str(), &error.data["id"]),
            ("expired", &json!("s"))
        );
    }

    #[test]
    fn a_replacement_daemon_is_never_adopted() {
        let server = Server::start(|_| panic!("must not reach another daemon"));
        server.impersonate("someone-else");
        let client = Client::new(coordinator_for(&server)).unwrap();
        let error = client.call("server.list", json!({})).unwrap_err();
        assert_eq!(code(&error), "OWNER_CHANGED");
        assert!(client.image("cover", 300, 90).is_err());
    }

    #[test]
    fn a_result_that_arrives_after_a_retry_is_refused() {
        let startup = std::sync::Arc::new(std::sync::Mutex::new(None::<StartupCoordinator>));
        let restarted = startup.clone();
        let server = Server::start(move |_| {
            restarted.lock().unwrap().as_ref().unwrap().begin_attempt();
            Reply::json(json!({"result": {}}))
        });
        let coordinator = coordinator_for(&server);
        *startup.lock().unwrap() = Some(coordinator.clone());
        let client = Client::new(coordinator).unwrap();
        let error = client.call("server.list", json!({})).unwrap_err();
        assert_eq!(code(&error), "OWNER_CHANGED");
    }

    #[test]
    fn rejected_access_and_redirects_are_errors() {
        let server = Server::start(|_| Reply::status(401));
        let client = Client::new(coordinator_for(&server)).unwrap();
        let error = client.call("server.list", json!({})).unwrap_err();
        assert_eq!(code(&error), "LOCAL_ACCESS_DENIED");

        let server = Server::start(|_| Reply::redirect("http://127.0.0.1:9/elsewhere"));
        let client = Client::new(coordinator_for(&server)).unwrap();
        assert!(client.call("server.list", json!({})).is_err());
        assert!(client.image("cover", 300, 90).is_err());
    }

    #[test]
    fn artwork_ids_are_escaped_and_sizes_are_limited() {
        let server = Server::start(|request| match request.path.as_str() {
            "/jellyfin/image/a%2Fb%3Fc?maxHeight=300&quality=90" => Reply::bytes(vec![7; 100]),
            "/jellyfin/image/big?maxHeight=300&quality=90" => {
                Reply::bytes(vec![7; MAX_IMAGE_BYTES + 1])
            }
            other => panic!("unexpected {other}"),
        });
        let client = Client::new(coordinator_for(&server)).unwrap();
        assert_eq!(client.image("a/b?c", 300, 90).unwrap().len(), 100);
        assert!(client.image("big", 300, 90).is_err());
    }

    #[test]
    fn checkpoint_retry_requires_the_observed_owner_and_shutdown() {
        let owner = OwnerDescriptor {
            schema_version: 1,
            protocol_version: hifimule_lifecycle::PROTOCOL_VERSION,
            instance_id: "owner".into(),
            pid: 123,
            port: 12345,
            token: "secret".into(),
            launch_generation: "0".into(),
        };
        let health = |checkpoint: &str| {
            json!({"result": {"data": {"shutdown": {
                "shutdownId": "quit", "sessionCheckpoint": checkpoint
            }}}})
        };
        let params = json!({"schemaVersion": 1, "instanceId": "owner", "shutdownId": "quit"});
        for (checkpoint, applies) in [
            ("failed", true),
            ("pending", true),
            ("notRequired", false),
            ("succeeded", false),
        ] {
            let health = health(checkpoint);
            assert_eq!(checkpoint_retry_applies(&health, &owner, &params), applies);
        }
        for (key, value) in [
            ("instanceId", json!("old-owner")),
            ("shutdownId", json!("old-quit")),
            ("schemaVersion", json!(2)),
        ] {
            let mut stale = params.clone();
            stale[key] = value;
            assert!(!checkpoint_retry_applies(&health("failed"), &owner, &stale));
        }
    }
}
