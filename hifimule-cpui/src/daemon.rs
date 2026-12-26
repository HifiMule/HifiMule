//! What the interface needs from the world outside it, so that tests can stand in for it.

use std::path::{Path, PathBuf};

use hifimule_lifecycle::LifecycleStatus;
use serde_json::Value;

use crate::client::{Client, RpcError};
use crate::shell::log::ui_log;
use crate::shell::startup::StartupCoordinator;
use crate::shell::tray_support::{TraySupport, probe};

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
    /// The window is there. Returns what it was opened for, if that is more than itself.
    fn report_ready(&self) -> Option<&'static str>;
    /// What was last kept of a basket on this computer.
    fn kept_basket(&self) -> Option<Value>;
    fn keep_basket(&self, basket: &Value);
    /// The window shows that the daemon is quitting.
    fn report_shutdown(&self, shutdown: &str);
    fn acknowledge_activation(&self, request: &str);
    fn tray_support(&self) -> TraySupport;
    /// Opens a web page in the browser; false if that fails.
    fn open_link(&self, address: &str) -> bool;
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

/// Where the basket is kept, beside what the daemon keeps there.
const BASKET: &str = "ui-basket.json";

fn read_basket(folder: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(folder.join(BASKET)).ok()?).ok()
}

/// All of it or nothing: what was there before stays until the new one is complete.
fn write_basket(folder: &Path, basket: &Value) -> std::io::Result<()> {
    let new = folder.join(format!("{BASKET}.new"));
    std::fs::write(&new, basket.to_string())?;
    std::fs::rename(&new, folder.join(BASKET))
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

    fn report_ready(&self) -> Option<&'static str> {
        self.startup.report_ready().unwrap_or_else(|error| {
            ui_log(&format!("Could not report the UI ready: {error}"));
            None
        })
    }

    fn kept_basket(&self) -> Option<Value> {
        read_basket(self.app_data.as_ref()?)
    }

    fn keep_basket(&self, basket: &Value) {
        let Some(app_data) = &self.app_data else {
            return;
        };
        if let Err(error) = write_basket(app_data, basket) {
            ui_log(&format!("Could not keep the basket: {error}"));
        }
    }

    fn report_shutdown(&self, shutdown: &str) {
        if let Err(error) = self.startup.report_shutdown(shutdown) {
            ui_log(&format!("Could not report the shutdown shown: {error}"));
        }
    }

    fn tray_support(&self) -> TraySupport {
        probe()
    }

    fn open_link(&self, address: &str) -> bool {
        // Descriptions come from anywhere: nothing but a web page may be opened.
        let page = reqwest::Url::parse(address);
        let Some(page) = page
            .ok()
            .filter(|page| matches!(page.scheme(), "http" | "https"))
        else {
            return false;
        };
        let mut command = if cfg!(target_os = "macos") {
            std::process::Command::new("/usr/bin/open")
        } else if cfg!(windows) {
            // Not `cmd /c start`, which would read `&` in an address as another command.
            let mut command = std::process::Command::new("rundll32");
            command.arg("url.dll,FileProtocolHandler");
            command
        } else {
            std::process::Command::new("xdg-open")
        };
        command.arg(page.as_str());
        command.status().is_ok_and(|status| status.success())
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_basket_is_kept_in_a_file() {
        let folder = std::env::temp_dir().join(format!("hifimule-basket-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(read_basket(&folder), None);
        for basket in [json!({"basketItems": [1]}), json!({"basketItems": []})] {
            write_basket(&folder, &basket).unwrap();
            assert_eq!(read_basket(&folder), Some(basket));
        }
        std::fs::write(folder.join(BASKET), "{ half").unwrap();
        assert_eq!(read_basket(&folder), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
