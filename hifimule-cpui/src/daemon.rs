//! What the interface needs from the world outside it, so that tests can stand in for it.

use std::path::PathBuf;

use hifimule_lifecycle::LifecycleStatus;
use serde_json::Value;

use crate::client::{Client, RpcError};
use crate::shell::log::ui_log;
use crate::shell::startup::StartupCoordinator;

/// Every method but `status`, `retry` and `close` may block: call them from a worker thread.
pub trait Daemon: Send + Sync + 'static {
    fn status(&self) -> LifecycleStatus;
    /// Finds or starts the daemon, then calls `changed`.
    fn start(&self, changed: Box<dyn FnOnce() + Send>);
    /// True if a retry needs a new process, because this one never became the only UI.
    fn retry_needs_restart(&self) -> bool;
    fn close(&self);
    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError>;
    fn image(&self, id: &str) -> Result<Vec<u8>, String>;
    fn report_ready(&self);
    fn acknowledge_activation(&self, request: &str);
}

pub struct LocalDaemon {
    startup: StartupCoordinator,
    client: Client,
    /// Absent when this process could not take ownership of the UI.
    app_data: Option<PathBuf>,
}

impl LocalDaemon {
    pub fn new(
        startup: StartupCoordinator,
        app_data: Option<PathBuf>,
    ) -> Result<LocalDaemon, String> {
        let client = Client::new(startup.clone())?;
        Ok(LocalDaemon {
            startup,
            client,
            app_data,
        })
    }
}

impl Daemon for LocalDaemon {
    fn status(&self) -> LifecycleStatus {
        self.startup.status()
    }

    fn start(&self, changed: Box<dyn FnOnce() + Send>) {
        self.startup.restart(changed);
    }

    fn retry_needs_restart(&self) -> bool {
        self.app_data.is_none()
    }

    fn close(&self) {
        self.startup.close();
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        // The parameters can carry passwords: log the method alone.
        self.client
            .call(method, params)
            .inspect_err(|error| ui_log(&format!("{method} failed: {}", error.message)))
    }

    fn image(&self, id: &str) -> Result<Vec<u8>, String> {
        let (height, quality) = (
            crate::images::REQUEST_HEIGHT,
            crate::images::REQUEST_QUALITY,
        );
        self.client.image(id, height, quality)
    }

    fn report_ready(&self) {
        if let Err(error) = self.startup.report_ready() {
            ui_log(&format!("Could not report the UI ready: {error}"));
        }
    }

    fn acknowledge_activation(&self, request: &str) {
        let Some(app_data) = &self.app_data else {
            return;
        };
        if let Err(error) = hifimule_lifecycle::acknowledge_ui_activation(app_data, request) {
            ui_log(&format!("Could not acknowledge UI activation: {error}"));
        }
    }
}
