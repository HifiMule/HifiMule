mod tray_support;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use tauri::{Emitter, Manager, RunEvent};

use hifimule_lifecycle::{LifecycleErrorCode as Code, LifecycleState, LifecycleStatus};
use std::sync::Arc;
use std::time::Instant;

struct StartupState {
    epoch: u64,
    closed: bool,
    ticket: Option<String>,
    status: LifecycleStatus,
    observed: Option<hifimule_lifecycle::OwnerDescriptor>,
    hydrated: Option<(u64, hifimule_lifecycle::OwnerDescriptor)>,
    route_ready: bool,
    launch_activation: Option<String>,
}

#[derive(Clone)]
struct StartupCoordinator(Arc<Mutex<StartupState>>);

struct UiOwnershipStartupFailure;

fn status(state: LifecycleState, error_code: Option<Code>) -> LifecycleStatus {
    LifecycleStatus {
        state,
        error_code,
        instance_id: None,
        pid: None,
    }
}

#[tauri::command]
fn get_sidecar_status(coordinator: tauri::State<'_, StartupCoordinator>) -> LifecycleStatus {
    coordinator
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .status
        .clone()
}

impl StartupCoordinator {
    fn current(&self, epoch: u64) -> bool {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !state.closed && state.epoch == epoch
    }

    fn begin_attempt(&self) -> Option<(u64, Option<String>)> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        state.epoch += 1;
        state.hydrated = None;
        state.route_ready = false;
        state.observed = None;
        state.status = status(LifecycleState::Starting, None);
        Some((state.epoch, state.ticket.take()))
    }

    fn restart(&self) {
        let Some((epoch, old_ticket)) = self.begin_attempt() else {
            return;
        };
        let coordinator = self.clone();
        std::thread::spawn(move || {
            if let (Some(ticket), Ok(path)) =
                (old_ticket, hifimule_lifecycle::resolve_app_data_dir())
            {
                let _ = hifimule_lifecycle::cancel_launch_ticket(&path, &ticket);
            }
            let outcome = coordinate_daemon(&coordinator, epoch);
            let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.epoch == epoch && !state.closed {
                state.status = match outcome {
                    Ok(owner) => LifecycleStatus {
                        state: LifecycleState::Ready,
                        instance_id: Some(owner.instance_id),
                        pid: Some(owner.pid),
                        error_code: None,
                    },
                    Err(code) => status(
                        if code == Code::DaemonStopped {
                            LifecycleState::Stopped
                        } else {
                            LifecycleState::Failed
                        },
                        Some(code),
                    ),
                };
                state.ticket = None;
            }
        });
    }

    fn close(&self) {
        let ticket = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.epoch += 1;
            state.ticket.take()
        };
        if let (Some(ticket), Ok(path)) = (ticket, hifimule_lifecycle::resolve_app_data_dir()) {
            let _ = hifimule_lifecycle::cancel_launch_ticket(&path, &ticket);
        }
    }
}

#[tauri::command]
fn retry_daemon_startup(app: tauri::AppHandle, coordinator: tauri::State<'_, StartupCoordinator>) {
    if app.try_state::<UiOwnershipStartupFailure>().is_some() {
        // Re-elect ownership after the user fixes the runtime path/access.
        // No daemon coordination was started in this failed process.
        app.restart();
    }
    coordinator.restart();
}

#[tauri::command]
fn reload_main_window(app: tauri::AppHandle) -> Result<(), String> {
    app.get_webview_window("main")
        .ok_or("Main window is unavailable")?
        .eval("window.location.reload()")
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn close_ui(
    app: tauri::AppHandle,
    coordinator: tauri::State<'_, StartupCoordinator>,
) -> Result<(), String> {
    let coordinator = coordinator.inner().clone();
    tauri::async_runtime::spawn_blocking(move || coordinator.close())
        .await
        .map_err(|e| e.to_string())?;
    app.exit(0);
    Ok(())
}

/// An installed smoke run may request a non-secret acknowledgment after the actual
/// main webview has hydrated through rpc_proxy and finished rendering its route.
#[tauri::command]
fn report_ui_ready(
    coordinator: tauri::State<'_, StartupCoordinator>,
) -> Result<Option<String>, String> {
    let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
    let (epoch, owner) = state.hydrated.as_ref().ok_or("UI has not hydrated")?;
    if *epoch != state.epoch || state.closed || state.status.state != LifecycleState::Ready {
        return Err("UI startup attempt was abandoned".into());
    }
    let args: Vec<_> = std::env::args().collect();
    if let Some(pair) = args.windows(2).find(|pair| pair[0] == "--smoke-id") {
        let path = hifimule_lifecycle::resolve_app_data_dir().map_err(|e| e.to_string())?;
        hifimule_lifecycle::publish_ui_ready(&path, &pair[1], owner).map_err(|e| e.to_string())?;
    }
    // JS calls this only after mounting the route and floating bar.
    state.route_ready = true;
    let path = hifimule_lifecycle::resolve_app_data_dir().map_err(|e| e.to_string())?;
    hifimule_lifecycle::take_ui_activation_destination(&path, &mut state.launch_activation)
        .map(|destination| destination.map(str::to_owned))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn report_shutdown_rendered(
    shutdown_id: String,
    coordinator: tauri::State<'_, StartupCoordinator>,
) -> Result<(), String> {
    let args: Vec<_> = std::env::args().collect();
    let Some(pair) = args.windows(2).find(|pair| pair[0] == "--smoke-id") else {
        return Ok(());
    };
    let path = hifimule_lifecycle::resolve_app_data_dir().map_err(|e| e.to_string())?;
    let (epoch, owner) = bound_owner(&coordinator)?;
    if hifimule_lifecycle::check_owner_health(&owner, hifimule_lifecycle::HEALTH_TIMEOUT)
        .map_err(|e| e.to_string())?
        != LifecycleState::Stopping
    {
        return Err("Daemon is not stopping".into());
    }
    if !coordinator.current(epoch) {
        return Err("Observation expired".into());
    }
    hifimule_lifecycle::publish_shutdown_rendered(&path, &pair[1], &owner, &shutdown_id)
        .map_err(|e| e.to_string())
}

fn resolve_daemon_binary_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        #[cfg(windows)]
        let matches = name.starts_with("hifimule-daemon") && name.ends_with(".exe");
        #[cfg(not(windows))]
        let matches = name == "hifimule-daemon" || name.starts_with("hifimule-daemon-");
        if matches && entry.path().is_file() {
            return Some(entry.path());
        }
    }
    None
}

async fn validate_owner_async(
    client: &reqwest::Client,
    descriptor: &hifimule_lifecycle::OwnerDescriptor,
    method: &str,
    params: &serde_json::Value,
) -> Result<(), String> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "daemon.health",
        "params": {},
        "id": 1
    });
    let response = client
        .post(format!("http://127.0.0.1:{}", descriptor.port))
        .bearer_auth(&descriptor.token)
        .json(&body)
        .timeout(hifimule_lifecycle::HEALTH_TIMEOUT)
        .send()
        .await
        .map_err(|_| "OWNER_CHANGED: local daemon health check failed".to_string())?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err("LOCAL_ACCESS_DENIED: local daemon rejected access".to_string());
    }
    let data = response
        .json::<serde_json::Value>()
        .await
        .map_err(|_| "OWNER_CHANGED: local daemon health response was malformed".to_string())?;
    match hifimule_lifecycle::validate_health_response(&data, descriptor) {
        Ok(LifecycleState::Ready) if method != "playback.retryCheckpoint" => Ok(()),
        Ok(LifecycleState::Stopping) if method == "playback.retryCheckpoint" => {
            validate_checkpoint_retry_scope(&data, descriptor, params)
        }
        Ok(_) => Err("DAEMON_STOPPED: local daemon is stopping".into()),
        Err(error) => Err(format!(
            "{}: local health validation failed",
            error.code().as_str()
        )),
    }
}

fn validate_checkpoint_retry_scope(
    health: &serde_json::Value,
    owner: &hifimule_lifecycle::OwnerDescriptor,
    params: &serde_json::Value,
) -> Result<(), String> {
    let shutdown = &health["result"]["data"]["shutdown"];
    if params["schemaVersion"] != 1
        || params["instanceId"].as_str() != Some(owner.instance_id.as_str())
        || params["shutdownId"].as_str().is_none()
        || params["shutdownId"] != shutdown["shutdownId"]
        || !matches!(
            shutdown["sessionCheckpoint"].as_str(),
            Some("failed" | "pending")
        )
    {
        return Err("OWNER_CHANGED: checkpoint retry observation expired".into());
    }
    Ok(())
}

fn spawn_detached_daemon(expected_generation: u64, attempt_id: &str) -> Result<(), String> {
    let path = resolve_daemon_binary_path()
        .ok_or_else(|| "SPAWN_FAILED: daemon binary was not found".to_string())?;
    #[cfg(target_os = "macos")]
    return spawn_macos_daemon_agent(&path, expected_generation, attempt_id);

    #[cfg(not(target_os = "macos"))]
    {
        let mut command = std::process::Command::new(path);
        let generation_arg = expected_generation.to_string();
        command
            .args([
                "--launch-generation",
                &generation_arg,
                "--launch-attempt",
                attempt_id,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("SPAWN_FAILED: {error}"))
    }
}

#[cfg(target_os = "macos")]
const ON_DEMAND_DAEMON_LABEL_PREFIX: &str = "hifimule.github.io.daemon.on-demand";

#[cfg(target_os = "macos")]
fn on_demand_daemon_label(profile: &str) -> String {
    // Stable FNV-1a suffix keeps independent test/user profiles from sharing
    // a launchd service and accidentally booting out each other's daemon.
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in profile.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{ON_DEMAND_DAEMON_LABEL_PREFIX}.{hash:016x}")
}

#[cfg(target_os = "macos")]
fn plist_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(target_os = "macos")]
fn spawn_macos_daemon_agent(
    daemon_path: &std::path::Path,
    expected_generation: u64,
    attempt_id: &str,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    // launchd starts the daemon independently of the UI's process-responsibility
    // chain. On macOS 15+, a detached child of an exited UI can otherwise lose
    // Local Network access even while the UI app is allowed in System Settings.
    let app_data = hifimule_lifecycle::resolve_app_data_dir()
        .map_err(|error| format!("SPAWN_FAILED: {error}"))?;
    let runtime = app_data.join("runtime");
    let plist_path = runtime.join("daemon-on-demand.plist");
    let daemon_path = daemon_path
        .to_str()
        .ok_or("SPAWN_FAILED: daemon path is not UTF-8")?;
    let app_data_str = app_data
        .to_str()
        .ok_or("SPAWN_FAILED: profile path is not UTF-8")?;
    let label = on_demand_daemon_label(app_data_str);
    let uid = std::process::Command::new("id")
        .arg("-u")
        .output()
        .map_err(|error| format!("SPAWN_FAILED: cannot determine user id: {error}"))?;
    if !uid.status.success() {
        return Err("SPAWN_FAILED: cannot determine user id".into());
    }
    let uid = String::from_utf8(uid.stdout).map_err(|_| "SPAWN_FAILED: invalid user id output")?;
    let uid = uid
        .trim()
        .parse::<u32>()
        .map_err(|_| "SPAWN_FAILED: invalid user id")?;
    let domain = format!("gui/{uid}");
    let service = format!("{domain}/{label}");

    // The owner lock was just checked and found free. Remove any completed
    // one-shot job from an earlier daemon run before reusing its fixed label.
    let _ = std::process::Command::new("launchctl")
        .args(["bootout", &service])
        .output();

    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{label}</string>\n\
         <key>AssociatedBundleIdentifiers</key><string>hifimule.github.io</string>\n\
         <key>EnvironmentVariables</key><dict>\n\
         <key>HIFIMULE_APP_DATA_DIR</key><string>{}</string>\n\
         </dict>\n\
         <key>ProgramArguments</key><array>\n\
         <string>{}</string>\n\
         <string>--launch-generation</string><string>{expected_generation}</string>\n\
         <string>--launch-attempt</string><string>{}</string>\n\
         </array>\n\
         <key>RunAtLoad</key><true/>\n\
         <key>KeepAlive</key><false/>\n\
         <key>StandardOutPath</key><string>/dev/null</string>\n\
         <key>StandardErrorPath</key><string>/dev/null</string>\n\
         </dict></plist>\n",
        plist_escape(app_data_str),
        plist_escape(daemon_path),
        plist_escape(attempt_id),
    );
    std::fs::write(&plist_path, plist)
        .map_err(|error| format!("SPAWN_FAILED: cannot write daemon agent: {error}"))?;
    std::fs::set_permissions(&plist_path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("SPAWN_FAILED: cannot secure daemon agent: {error}"))?;
    let output = std::process::Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&plist_path)
        .output()
        .map_err(|error| format!("SPAWN_FAILED: cannot start daemon agent: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "SPAWN_FAILED: daemon agent failed to start: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn coordinate_daemon(
    coordinator: &StartupCoordinator,
    epoch: u64,
) -> Result<hifimule_lifecycle::OwnerDescriptor, Code> {
    let deadline = Instant::now() + hifimule_lifecycle::STARTUP_DEADLINE;
    let app_data = hifimule_lifecycle::resolve_app_data_dir().map_err(|e| e.code())?;
    coordinate_daemon_at(
        &app_data,
        coordinator,
        epoch,
        deadline,
        spawn_detached_daemon,
    )
}

fn coordinate_daemon_at(
    app_data: &std::path::Path,
    coordinator: &StartupCoordinator,
    epoch: u64,
    deadline: Instant,
    mut spawn: impl FnMut(u64, &str) -> Result<(), String>,
) -> Result<hifimule_lifecycle::OwnerDescriptor, Code> {
    let generation = hifimule_lifecycle::read_generation(app_data).map_err(|e| e.code())?;
    let mut observed_owner = false;
    let mut ticket: Option<String> = None;
    let result = (|| {
        loop {
            if !coordinator.current(epoch) {
                return Err(Code::DaemonStopped);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Code::StartupTimeout);
            }
            if hifimule_lifecycle::read_generation(app_data).map_err(|e| e.code())? != generation {
                return Err(Code::DaemonStopped);
            }
            if let Some(id) = ticket.as_deref()
                && let Some(code) =
                    hifimule_lifecycle::read_launch_failure(app_data, id).map_err(|e| e.code())?
            {
                return Err(code);
            }
            let mut incompatible_discovery = false;
            match hifimule_lifecycle::read_descriptor(app_data) {
                Ok(descriptor) => {
                    match hifimule_lifecycle::check_owner_health(&descriptor, remaining) {
                        Ok(LifecycleState::Ready) => {
                            if !coordinator.current(epoch) {
                                return Err(Code::DaemonStopped);
                            }
                            let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
                            if state.epoch != epoch || state.closed {
                                return Err(Code::DaemonStopped);
                            }
                            state.observed = Some(descriptor.clone());
                            return Ok(descriptor);
                        }
                        Ok(_) => {
                            let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
                            if state.epoch == epoch && !state.closed {
                                state.observed = Some(descriptor);
                            }
                            return Err(Code::DaemonStopped);
                        }
                        Err(error) if !error.is_retryable() => {
                            return Err(error.code());
                        }
                        Err(_) => {}
                    }
                }
                Err(error) if error.code() == Code::UnsafeRuntimePath => return Err(error.code()),
                Err(error) if error.code() == Code::ProtocolMismatch => {
                    if observed_owner {
                        return Err(Code::ProtocolMismatch);
                    }
                    incompatible_discovery = true;
                }
                Err(_) => {}
            }
            if ticket.is_none() && !observed_owner {
                match hifimule_lifecycle::OwnerGuard::acquire(app_data) {
                    Ok(owner) => {
                        owner
                            .verify_expected_generation(generation)
                            .map_err(|e| e.code())?;
                        drop(owner);
                        let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
                        if state.closed || state.epoch != epoch {
                            return Err(Code::DaemonStopped);
                        }
                        if Instant::now() >= deadline {
                            return Err(Code::StartupTimeout);
                        }
                        let id = hifimule_lifecycle::create_launch_ticket_until(
                            app_data, generation, deadline,
                        )
                        .map_err(|e| e.code())?;
                        state.ticket = Some(id.clone());
                        ticket = Some(id.clone());
                        spawn(generation, &id).map_err(|_| Code::SpawnFailed)?;
                    }
                    Err(error) if error.code() == Code::OwnerChanged => {
                        if incompatible_discovery {
                            return Err(Code::ProtocolMismatch);
                        }
                        observed_owner = true;
                    }
                    Err(error) => return Err(error.code()),
                }
            }
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(hifimule_lifecycle::POLL_INTERVAL),
            );
        }
    })();
    if let Some(id) = ticket {
        let _ = hifimule_lifecycle::cancel_launch_ticket_until(app_data, &id, deadline);
        hifimule_lifecycle::clear_launch_failure(app_data, &id);
    }
    result
}

#[cfg(target_os = "macos")]
const LAUNCHD_PLIST_TEMPLATE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.hifimule.daemon</string>
    <key>AssociatedBundleIdentifiers</key>
    <string>hifimule.github.io</string>
    <key>ProgramArguments</key>
    <array>
        <string>{DAEMON_PATH}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>StandardOutPath</key>
    <string>/tmp/hifimule-daemon-stdout.log</string>
    <key>StandardErrorPath</key>
    <string>/tmp/hifimule-daemon-stderr.log</string>
</dict>
</plist>"#;

#[cfg(target_os = "macos")]
fn launchd_plist_path() -> Option<std::path::PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(std::path::Path::new(&home).join("Library/LaunchAgents/com.hifimule.daemon.plist"))
}

#[cfg(target_os = "macos")]
fn install_launchd_plist() -> Result<(), String> {
    let daemon_path = resolve_daemon_binary_path()
        .ok_or_else(|| "Cannot resolve daemon binary path for plist".to_string())?;
    let daemon_path_str = daemon_path
        .to_str()
        .ok_or_else(|| "Daemon path is not valid UTF-8".to_string())?;
    let daemon_path_escaped = daemon_path_str
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist_content = LAUNCHD_PLIST_TEMPLATE.replace("{DAEMON_PATH}", &daemon_path_escaped);
    let plist_path = launchd_plist_path()
        .ok_or_else(|| "Cannot resolve LaunchAgents path (HOME not set?)".to_string())?;
    let launch_agents = plist_path
        .parent()
        .ok_or_else(|| "Cannot get LaunchAgents parent dir".to_string())?;
    std::fs::create_dir_all(launch_agents)
        .map_err(|e| format!("Cannot create LaunchAgents dir: {}", e))?;
    std::fs::write(&plist_path, plist_content).map_err(|e| format!("Cannot write plist: {}", e))?;
    let plist_str = plist_path
        .to_str()
        .ok_or_else(|| "Plist path is not valid UTF-8".to_string())?;
    let output = std::process::Command::new("launchctl")
        .args(["load", plist_str])
        .output()
        .map_err(|e| format!("launchctl load failed to execute: {}", e))?;
    if !output.status.success() {
        return Err(format!(
            "launchctl load exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn unload_and_remove_launchd_plist() -> Result<(), String> {
    let plist_path =
        launchd_plist_path().ok_or_else(|| "Cannot resolve LaunchAgents path".to_string())?;
    if plist_path.exists() {
        let plist_str = plist_path
            .to_str()
            .ok_or_else(|| "Plist path is not valid UTF-8".to_string())?;
        match std::process::Command::new("launchctl")
            .args(["unload", plist_str])
            .output()
        {
            Err(e) => ui_log(&format!(
                "launchctl unload warning (failed to execute): {}",
                e
            )),
            Ok(output) if !output.status.success() => ui_log(&format!(
                "launchctl unload warning (may already be unloaded): {}",
                String::from_utf8_lossy(&output.stderr)
            )),
            Ok(_) => {}
        }
        std::fs::remove_file(&plist_path).map_err(|e| format!("Cannot remove plist: {}", e))?;
    }
    Ok(())
}

/// Proxies a Jellyfin image from the daemon, returning it as a base64 data URL.
/// Images loaded via CSS `background-image: url(...)` can't use invoke, so the frontend
/// must call this and set the result as inline style.
#[tauri::command]
async fn image_proxy(
    webview: tauri::WebviewWindow,
    id: String,
    max_height: Option<u32>,
    quality: Option<u32>,
) -> Result<String, String> {
    if webview.label() != "main" {
        return Err("LOCAL_ACCESS_DENIED: image proxy is unavailable to this webview".into());
    }
    let app_data = hifimule_lifecycle::resolve_app_data_dir().map_err(|error| error.to_string())?;
    let descriptor =
        hifimule_lifecycle::read_descriptor(&app_data).map_err(|error| error.to_string())?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("LOCAL_ACCESS_DENIED: {error}"))?;
    validate_owner_async(&client, &descriptor, "image", &serde_json::Value::Null).await?;
    let mut url = reqwest::Url::parse(&format!("http://127.0.0.1:{}", descriptor.port))
        .map_err(|error| error.to_string())?;
    url.path_segments_mut()
        .map_err(|_| "Invalid daemon image URL")?
        .extend(["jellyfin", "image", id.as_str()]);
    if let Some(height) = max_height {
        url.query_pairs_mut().append_pair("maxHeight", &height.to_string());
    }
    if let Some(quality) = quality {
        url.query_pairs_mut().append_pair("quality", &quality.to_string());
    }

    let mut response = client
        .get(url)
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .map_err(|e| format!("Image fetch failed: {}", e))?;

    if !response.status().is_success() {
        return Err(format!("Image fetch returned {}", response.status()));
    }

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_string();

    const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
    if response.content_length().is_some_and(|size| size > MAX_IMAGE_BYTES as u64) {
        return Err("Image response exceeds 16 MiB".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| format!("Image read failed: {e}"))? {
        if chunk.len() > MAX_IMAGE_BYTES - bytes.len() {
            return Err("Image response exceeds 16 MiB".into());
        }
        bytes.extend_from_slice(&chunk);
    }

    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{};base64,{}", content_type, b64))
}

fn bound_owner(
    coordinator: &StartupCoordinator,
) -> Result<(u64, hifimule_lifecycle::OwnerDescriptor), String> {
    let state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
    if state.closed {
        return Err("OWNER_CHANGED: observation closed".into());
    }
    state
        .observed
        .clone()
        .map(|owner| (state.epoch, owner))
        .ok_or_else(|| "OWNER_CHANGED: no verified owner".into())
}

// Keep this list aligned with the explicit rpcCall call sites in the main UI.
const MAIN_WINDOW_RPC_METHODS: &[&str] = &[
    "autoFill.setPipeline",
    "basket.autoFill",
    "basket.estimate",
    "browse.getAlbum",
    "browse.getArtist",
    "browse.getGenre",
    "browse.getPlaylist",
    "browse.getPodcastShow",
    "browse.listAlbums",
    "browse.listArtists",
    "browse.listCollections",
    "browse.listFavoriteItems",
    "browse.listFavorites",
    "browse.listFrequentlyPlayed",
    "browse.listGenres",
    "browse.listModes",
    "browse.listPlaylists",
    "browse.listPodcastShows",
    "browse.listRecentPodcastEpisodes",
    "browse.listRecentlyAdded",
    "browse.listRecentlyPlayed",
    "browse.listSeries",
    "browse.listTracks",
    "browse.search",
    "daemon.health",
    "daemon.retryQuit",
    "destination.select",
    "device.confirm_passthrough_profile",
    "device.music_scan_cancel",
    "device.music_scan_start",
    "device.music_scan_status",
    "device.update_manifest",
    "device_get_storage_info",
    "device_initialize",
    "device_list_root_folders",
    "device_profiles.clone",
    "device_profiles.constraints",
    "device_profiles.create",
    "device_profiles.get",
    "device_profiles.list",
    "device_profiles.update",
    "device_set_auto_sync_on_connect",
    "get_credentials",
    "get_daemon_state",
    "jellyfin_get_item_counts",
    "jellyfin_get_item_sizes",
    "manifest_clear_dirty",
    "manifest_get_basket",
    "manifest_get_discrepancies",
    "manifest_prune",
    "manifest_relink",
    "manifest_save_basket",
    "playback.applySession",
    "playback.cancelSelectionStart",
    "playback.commitSnapshotBasketExport",
    "playback.control",
    "playback.describeOccurrences",
    "playback.getFeedback",
    "playback.getSelectionConfig",
    "playback.getSession",
    "playback.getSnapshot",
    "playback.getSnapshotPlaylistExport",
    "playback.listLiveReports",
    "playback.listOccurrences",
    "playback.listOutputs",
    "playback.listSnapshotBasketExports",
    "playback.listSnapshotEntries",
    "playback.listSnapshotPlaylistExports",
    "playback.listSnapshots",
    "playback.planSnapshotBasketExport",
    "playback.planSnapshotPlaylistExport",
    "playback.playAlbum",
    "playback.playEpisode",
    "playback.playPlaylist",
    "playback.previewTrack",
    "playback.reconcileSnapshotPlaylistExport",
    "playback.recoverSnapshotBasketExport",
    "playback.retryCheckpoint",
    "playback.retrySnapshotPlaylistExport",
    "playback.saveSelectionConfig",
    "playback.saveSnapshot",
    "playback.seek",
    "playback.selectOutput",
    "playback.selectionOptions",
    "playback.setFeedback",
    "playback.startSelection",
    "playback.startSnapshotPlaylistExport",
    "playlist.addItems",
    "playlist.addTracks",
    "playlist.create",
    "playlist.delete",
    "playlist.removeTracks",
    "playlist.rename",
    "playlist.reorder",
    "server.audiobookshelf.cancelSetup",
    "server.audiobookshelf.commit",
    "server.audiobookshelf.discover",
    "server.connect",
    "server.list",
    "server.logout",
    "server.probe",
    "server.reauthenticate",
    "server.remove",
    "server.select",
    "server.update",
    "sync_cancel",
    "sync_execute",
    "sync_get_operation_status",
    "sync_plan_details",
    "sync_plan_discard",
    "sync_prepare",
];

/// Proxies JSON-RPC calls from the frontend to the daemon.
/// This bypasses browser security restrictions (mixed content, CORS) that block
/// fetch() from https://tauri.localhost to http://localhost:19140 in release mode.
#[tauri::command]
async fn rpc_proxy(
    webview: tauri::WebviewWindow,
    method: String,
    params: serde_json::Value,
    coordinator: tauri::State<'_, StartupCoordinator>,
) -> Result<serde_json::Value, serde_json::Value> {
    if webview.label() != "main" || !MAIN_WINDOW_RPC_METHODS.contains(&method.as_str()) {
        return Err(serde_json::json!({
            "code": "LOCAL_ACCESS_DENIED",
            "message": "RPC method is unavailable to this webview"
        }));
    }
    // Every request stays attached to the owner verified by this startup attempt.
    // Discovery may now describe a replacement daemon; never adopt it here.
    let (epoch, descriptor) = bound_owner(&coordinator)
        .map_err(|message| serde_json::json!({ "code": "OWNER_CHANGED", "message": message }))?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| serde_json::json!({ "code": "LOCAL_ACCESS_DENIED", "message": error.to_string() }))?;
    if method != "daemon.health" {
        validate_owner_async(&client, &descriptor, &method, &params)
            .await
            .map_err(|message| {
                let code = message
                    .split_once(':')
                    .map(|(code, _)| code)
                    .unwrap_or("OWNER_CHANGED");
                serde_json::json!({ "code": code, "message": message })
            })?;
    }
    if !coordinator.current(epoch) {
        return Err(
            serde_json::json!({ "code": "OWNER_CHANGED", "message": "OWNER_CHANGED: observation expired" }),
        );
    }
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
        "id": 1
    });

    let mut request = client
        .post(format!("http://127.0.0.1:{}", descriptor.port))
        .bearer_auth(&descriptor.token)
        .json(&body);
    if method == "daemon.health" {
        request = request.timeout(hifimule_lifecycle::HEALTH_TIMEOUT);
    } else if method == "get_daemon_state" || method == "sync_get_operation_status" {
        // Polling requests must settle so single-flight retries can recover.
        request = request.timeout(std::time::Duration::from_secs(15));
    }
    let response = request
        .send()
        .await
        .map_err(|e| serde_json::json!({ "code": "OWNER_CHANGED", "message": format!("RPC connection failed: {}", e) }))?;

    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(serde_json::json!({
            "code": "LOCAL_ACCESS_DENIED",
            "message": "Local daemon access was rejected"
        }));
    }
    let data: serde_json::Value = response.json().await.map_err(
        |e| serde_json::json!({ "message": format!("RPC response parse failed: {}", e) }),
    )?;

    if !coordinator.current(epoch) {
        return Err(
            serde_json::json!({ "code": "OWNER_CHANGED", "message": "OWNER_CHANGED: observation expired" }),
        );
    }
    if method == "daemon.health" {
        let health_state = hifimule_lifecycle::validate_health_response(&data, &descriptor).map_err(|error|
            serde_json::json!({ "code": error.code().as_str(), "message": format!("{}: health identity validation failed", error.code().as_str()) }))?;
        let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.epoch != epoch || state.closed {
            return Err(
                serde_json::json!({ "code": "OWNER_CHANGED", "message": "OWNER_CHANGED: observation expired" }),
            );
        }
        state.status = LifecycleStatus {
            state: health_state,
            instance_id: Some(descriptor.instance_id.clone()),
            pid: Some(descriptor.pid),
            error_code: None,
        };
    }

    if let Some(error) = data.get("error").filter(|e| !e.is_null()) {
        // Forward the full JSON-RPC error envelope (code + message + data) so the
        // UI can react to specific codes (e.g. ERR_UNAUTHORIZED → scoped re-auth).
        return Err(error.clone());
    }

    if method == "get_daemon_state" {
        let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.epoch == epoch && !state.closed {
            state.hydrated = Some((epoch, descriptor));
        }
    }
    Ok(data
        .get("result")
        .cloned()
        .unwrap_or(serde_json::Value::Null))
}

#[tauri::command]
async fn settings_set_launch_on_startup(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if enabled {
            install_launchd_plist()
        } else {
            unload_and_remove_launchd_plist()
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
const LOG_MAX_BYTES: u64 = 1_048_576; // 1 MB

fn log_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Simple file-based log for release mode where stdout/stderr are unavailable.
/// Truncates at 1 MB.
fn ui_log(msg: &str) {
    // Always try println (works in debug mode)
    println!("{}", msg);

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let timestamp = log_timestamp();

    #[cfg(target_os = "windows")]
    if let Ok(appdata) = std::env::var("APPDATA") {
        let log_dir = std::path::Path::new(&appdata).join("HifiMule");
        let _ = std::fs::create_dir_all(&log_dir);
        let log_path = log_dir.join("ui.log");
        if let Ok(meta) = std::fs::metadata(&log_path) {
            if meta.len() > LOG_MAX_BYTES {
                let _ = std::fs::write(&log_path, "--- log truncated ---\n");
            }
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = writeln!(f, "[{}] {}", timestamp, msg);
        }
    }

    #[cfg(target_os = "macos")]
    if let Ok(home) = std::env::var("HOME") {
        let log_dir = std::path::Path::new(&home).join("Library/Application Support/HifiMule");
        let _ = std::fs::create_dir_all(&log_dir);
        let log_path = log_dir.join("ui.log");
        if let Ok(meta) = std::fs::metadata(&log_path)
            && meta.len() > LOG_MAX_BYTES
        {
            let _ = std::fs::write(&log_path, "--- log truncated ---\n");
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = writeln!(f, "[{}] {}", timestamp, msg);
        }
    }
}

#[cfg(target_os = "linux")]
fn initialize_xlib_threads() {
    #[link(name = "X11")]
    unsafe extern "C" {
        fn XInitThreads() -> std::ffi::c_int;
    }

    // Tao's X11 input thread and GTK/WebKit can call Xlib concurrently.
    // XInitThreads must precede every other Xlib call, including GTK startup.
    // SAFETY: run() calls this on the entry thread before creating the runtime
    // or any windows; the function takes no pointers and returns a status code.
    assert_ne!(
        unsafe { XInitThreads() },
        0,
        "Unable to initialize Xlib thread support"
    );
}

fn window_to_activate(
    main_visible: Option<bool>,
    main_minimized: Option<bool>,
    splash_visible: Option<bool>,
    main_hydrated: bool,
) -> Option<&'static str> {
    if main_visible == Some(true) || main_minimized == Some(true) {
        Some("main")
    } else if splash_visible == Some(true) || (splash_visible.is_some() && !main_hydrated) {
        Some("splashscreen")
    } else if main_hydrated && main_visible.is_some() {
        Some("main")
    } else {
        None
    }
}

/// False only when neither window is ready. The watcher then retries the same
/// request; failed OS focus requests are logged but not retried indefinitely.
fn activate_existing_ui(app: &tauri::AppHandle) -> bool {
    let main = app.get_webview_window("main");
    let splash = app.get_webview_window("splashscreen");
    let main_visible = main
        .as_ref()
        .map(|window| window.is_visible().unwrap_or(false));
    let main_minimized = main
        .as_ref()
        .map(|window| window.is_minimized().unwrap_or(false));
    let splash_visible = splash
        .as_ref()
        .map(|window| window.is_visible().unwrap_or(false));
    let main_hydrated = app
        .try_state::<StartupCoordinator>()
        .is_some_and(|coordinator| {
            coordinator
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .hydrated
                .is_some()
        });
    let Some(label) =
        window_to_activate(main_visible, main_minimized, splash_visible, main_hydrated)
    else {
        return false;
    };
    let window = if label == "main" { main } else { splash };
    let Some(window) = window else { return false };
    if let Err(error) = window.show() {
        ui_log(&format!("Could not show {label} window: {error}"));
    }
    if let Err(error) = window.unminimize() {
        ui_log(&format!("Could not restore {label} window: {error}"));
    }
    if let Err(error) = window.set_focus() {
        ui_log(&format!("Could not focus {label} window: {error}"));
    }
    true
}

fn watch_ui_activation(
    app: tauri::AppHandle,
    app_data: std::path::PathBuf,
    stopping: Arc<AtomicBool>,
    initial_handled: Option<String>,
) {
    let mut handled = initial_handled;
    let mut last_error: Option<String> = None;
    while !stopping.load(Ordering::Relaxed) {
        match hifimule_lifecycle::read_ui_activation_detail(&app_data) {
            Ok(Some(request)) if handled.as_deref() != Some(&request.request_id) => {
                if hifimule_lifecycle::read_ui_activation_ack(&app_data)
                    .ok()
                    .flatten()
                    .as_deref()
                    == Some(request.request_id.as_str())
                {
                    handled = Some(request.request_id);
                    continue;
                }
                if request.open_playback_settings || request.open_audio_output || request.open_device_profiles {
                    let ready = app
                        .try_state::<StartupCoordinator>()
                        .is_some_and(|coordinator| {
                            let state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
                            state.route_ready
                                && !state.closed
                                && state.status.state == LifecycleState::Ready
                        });
                    if !ready {
                        std::thread::sleep(hifimule_lifecycle::POLL_INTERVAL);
                        continue;
                    }
                }
                last_error = None;
                let (reply_tx, reply_rx) = mpsc::channel();
                let foreground_app = app.clone();
                let open_settings = request.open_playback_settings;
                let open_output = request.open_audio_output;
                let open_profiles = request.open_device_profiles;
                match app.run_on_main_thread(move || {
                    let activated = activate_existing_ui(&foreground_app);
                    if activated && open_profiles {
                        let _ = foreground_app.emit("hifimule-open-device-profiles", ());
                    } else if activated && open_settings {
                        let _ = foreground_app.emit("hifimule-open-playback-settings", ());
                    } else if activated && open_output {
                        let _ = foreground_app.emit("hifimule-open-audio-output", ());
                    }
                    let _ = reply_tx.send(activated);
                }) {
                    Ok(()) => {
                        if reply_rx.recv_timeout(std::time::Duration::from_secs(1)) == Ok(true) {
                            if let Err(error) = hifimule_lifecycle::acknowledge_ui_activation(
                                &app_data,
                                &request.request_id,
                            ) {
                                ui_log(&format!("Could not acknowledge UI activation: {error}"));
                            }
                            handled = Some(request.request_id);
                        }
                    }
                    Err(error) => ui_log(&format!("Could not schedule UI activation: {error}")),
                }
            }
            Ok(_) => last_error = None,
            Err(error) => {
                let message = format!("Could not read UI activation request: {error}");
                if last_error.as_deref() != Some(&message) {
                    ui_log(&message);
                    last_error = Some(message);
                }
            }
        }
        std::thread::sleep(hifimule_lifecycle::POLL_INTERVAL);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "linux")]
    initialize_xlib_threads();

    ui_log(&format!(
        "HifiMule UI starting (release={})",
        !cfg!(debug_assertions)
    ));

    let launch_request = match hifimule_lifecycle::parse_ui_activation_request_args(
        std::env::args_os().skip(1),
    ) {
        Ok(request) => request,
        Err(error) => {
            ui_log(&format!("Cannot read UI launch activation request: {error}"));
            return;
        }
    };

    // Arbitrate before constructing windows or coordinating the daemon. A
    // startup access failure still builds the splash, where the existing
    // lifecycle failure UI can explain it and offer Retry/Close.
    let mut ui_guard = None;
    let mut watcher_config = None;
    let mut startup_error = None;
    match hifimule_lifecycle::resolve_app_data_dir() {
        Err(error) => {
            ui_log(&format!("Cannot resolve UI profile: {error}"));
            startup_error = Some(error.code());
        }
        Ok(app_data) => {
            // Read before taking the lock: a request posted after this point
            // must be delivered, while a previous run's request is ignored.
            let baseline = match hifimule_lifecycle::read_ui_activation_request(&app_data) {
                Ok(request) => request,
                Err(error) => {
                    ui_log(&format!("Cannot read prior UI activation request: {error}"));
                    None
                }
            };
            match hifimule_lifecycle::UiInstanceGuard::acquire(&app_data) {
                Ok(Some(guard)) => {
                    ui_guard = Some(guard);
                    watcher_config = Some((app_data, baseline));
                }
                Ok(None) => {
                    let request_id = match hifimule_lifecycle::request_ui_activation_for_launch(
                        &app_data,
                        launch_request.as_deref(),
                    ) {
                        Ok(request_id) => request_id,
                        Err(error) => {
                            ui_log(&format!("Could not request UI activation: {error}"));
                            return;
                        }
                    };
                    match hifimule_lifecycle::wait_for_ui_handoff(
                        &app_data,
                        &request_id,
                        std::time::Duration::from_secs(5),
                    ) {
                        Ok(Some(guard)) => {
                            ui_guard = Some(guard);
                            watcher_config = Some((app_data, baseline));
                        }
                        Ok(None) => return,
                        Err(error) => {
                            ui_log(&format!("Could not complete UI handoff: {error}"));
                            return;
                        }
                    }
                }
                Err(error) => {
                    ui_log(&format!("Cannot acquire UI ownership: {error}"));
                    startup_error = Some(error.code());
                }
            }
        }
    }

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            tray_support::get_tray_support,
            get_sidecar_status,
            retry_daemon_startup,
            reload_main_window,
            close_ui,
            report_ui_ready,
            report_shutdown_rendered,
            rpc_proxy,
            image_proxy,
            settings_set_launch_on_startup
        ])
        .setup(move |app| {
            #[cfg(target_os = "linux")]
            configure_window_controls();

            let coordinator = StartupCoordinator(Arc::new(Mutex::new(StartupState {
                epoch: 0,
                closed: false,
                ticket: None,
                observed: None,
                hydrated: None,
                route_ready: false,
                launch_activation: launch_request,
                status: status(
                    if startup_error.is_some() {
                        LifecycleState::Failed
                    } else {
                        LifecycleState::Starting
                    },
                    startup_error,
                ),
            })));
            app.manage(coordinator.clone());
            if startup_error.is_none() {
                coordinator.restart();
            } else {
                app.manage(UiOwnershipStartupFailure);
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    let stopping = Arc::new(AtomicBool::new(false));
    let watcher_stopping = stopping.clone();
    let watcher = watcher_config.map(|(app_data, baseline)| {
        let app = builder.handle().clone();
        std::thread::spawn(move || watch_ui_activation(app, app_data, watcher_stopping, baseline))
    });
    builder.run(|app_handle, event| {
        if let RunEvent::Exit = event
            && let Some(coordinator) = app_handle.try_state::<StartupCoordinator>()
        {
            coordinator.close();
        }
    });
    stopping.store(true, Ordering::Relaxed);
    if let Some(watcher) = watcher {
        let _ = watcher.join();
    }
    drop(ui_guard);
}

#[cfg(target_os = "linux")]
fn configure_window_controls() {
    use gtk::prelude::GtkSettingsExt;

    // GTK settings belong to this process; desktop preferences are untouched.
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_decoration_layout(Some("menu:minimize,maximize,close"));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod window_controls_tests {
    use gtk::prelude::*;

    fn button_count(widget: &gtk::Widget) -> usize {
        let mut count = usize::from(widget.is::<gtk::Button>());
        if let Some(container) = widget.downcast_ref::<gtk::Container>() {
            container.forall(|child| count += button_count(child));
        }
        count
    }

    #[test]
    #[ignore = "requires a native GTK display; run explicitly with --ignored --test-threads=1"]
    fn close_only_desktop_layout_restores_three_native_controls() {
        gtk::init().expect("native GTK display required");
        let settings = gtk::Settings::default().expect("GTK settings");
        let previous = settings.gtk_decoration_layout();
        settings.set_gtk_decoration_layout(Some("appmenu:close"));
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        let header = gtk::HeaderBar::new();
        header.set_show_close_button(true);
        window.set_titlebar(Some(&header));
        window.show_all();
        assert_eq!(button_count(header.upcast_ref()), 1);

        super::configure_window_controls();
        assert_eq!(button_count(header.upcast_ref()), 3);

        window.close();
        settings.set_gtk_decoration_layout(previous.as_deref());
    }
}

#[cfg(test)]
mod log_timestamp_tests {
    use super::log_timestamp;

    #[test]
    fn log_timestamp_is_readable_and_sortable() {
        let timestamp = log_timestamp();
        assert_eq!(timestamp.len(), 19);
        assert_eq!(&timestamp[4..5], "-");
        assert_eq!(&timestamp[7..8], "-");
        assert_eq!(&timestamp[10..11], " ");
        assert_eq!(&timestamp[13..14], ":");
        assert_eq!(&timestamp[16..17], ":");
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn checkpoint_retry_requires_the_observed_owner_shutdown_and_completed_or_pending_attempt() {
        let owner = hifimule_lifecycle::OwnerDescriptor {
            schema_version: 1,
            protocol_version: hifimule_lifecycle::PROTOCOL_VERSION,
            instance_id: "owner".into(),
            pid: 123,
            port: 12345,
            token: "secret".into(),
            launch_generation: "0".into(),
        };
        let mut health = serde_json::json!({"result":{"data":{"shutdown":{"shutdownId":"quit","sessionCheckpoint":"failed"}}}});
        let params =
            serde_json::json!({"schemaVersion":1,"instanceId":"owner","shutdownId":"quit"});
        assert!(validate_checkpoint_retry_scope(&health, &owner, &params).is_ok());
        for (key, value) in [
            ("instanceId", serde_json::json!("old-owner")),
            ("shutdownId", serde_json::json!("old-quit")),
            ("schemaVersion", serde_json::json!(2)),
        ] {
            let mut stale = params.clone();
            stale[key] = value;
            assert!(validate_checkpoint_retry_scope(&health, &owner, &stale).is_err());
        }
        for state in ["notRequired", "succeeded"] {
            health["result"]["data"]["shutdown"]["sessionCheckpoint"] = serde_json::json!(state);
            assert!(validate_checkpoint_retry_scope(&health, &owner, &params).is_err());
        }
        health["result"]["data"]["shutdown"]["sessionCheckpoint"] = serde_json::json!("pending");
        assert!(validate_checkpoint_retry_scope(&health, &owner, &params).is_ok());
    }

    fn coordinator() -> StartupCoordinator {
        StartupCoordinator(Arc::new(Mutex::new(StartupState {
            epoch: 1,
            closed: false,
            ticket: None,
            observed: None,
            hydrated: None,
            route_ready: false,
            launch_activation: None,
            status: status(LifecycleState::Starting, None),
        })))
    }

    #[test]
    fn observation_remains_bound_and_is_invalidated_by_retry_or_close() {
        let coordinator = coordinator();
        let owner = hifimule_lifecycle::OwnerDescriptor {
            schema_version: 1,
            protocol_version: hifimule_lifecycle::PROTOCOL_VERSION,
            instance_id: "original-owner".into(),
            pid: 123,
            port: 32123,
            token: "private-token".into(),
            launch_generation: "0".into(),
        };
        coordinator.0.lock().unwrap().observed = Some(owner.clone());
        let (epoch, observed) = bound_owner(&coordinator).unwrap();
        assert_eq!(observed.instance_id, owner.instance_id);
        assert!(coordinator.current(epoch));
        coordinator.begin_attempt().unwrap();
        assert!(!coordinator.current(epoch));
        assert!(bound_owner(&coordinator).is_err());
        coordinator.0.lock().unwrap().observed = Some(owner);
        coordinator.close();
        assert!(bound_owner(&coordinator).is_err());
    }

    #[test]
    fn pre_quit_waiter_never_adopts_new_generation() {
        let temp = tempfile::tempdir().unwrap();
        let owner = hifimule_lifecycle::OwnerGuard::acquire(temp.path()).unwrap();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            owner.advance_generation().unwrap();
            drop(owner);
        });
        let mut spawned = false;
        let result = coordinate_daemon_at(
            temp.path(),
            &coordinator(),
            1,
            Instant::now() + Duration::from_secs(1),
            |_, _| {
                spawned = true;
                Ok(())
            },
        );
        worker.join().unwrap();
        assert_eq!(result.err(), Some(Code::DaemonStopped));
        assert!(!spawned);
    }

    #[test]
    fn observed_slow_owner_never_authorizes_later_election() {
        let temp = tempfile::tempdir().unwrap();
        let owner = hifimule_lifecycle::OwnerGuard::acquire(temp.path()).unwrap();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(owner);
        });
        let mut spawned = false;
        let result = coordinate_daemon_at(
            temp.path(),
            &coordinator(),
            1,
            Instant::now() + Duration::from_millis(450),
            |_, _| {
                spawned = true;
                Ok(())
            },
        );
        worker.join().unwrap();
        assert_eq!(result.err(), Some(Code::StartupTimeout));
        assert!(!spawned);
    }

    #[test]
    fn candidate_failure_is_reported_without_waiting_for_timeout() {
        let temp = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let result = coordinate_daemon_at(
            temp.path(),
            &coordinator(),
            1,
            started + Duration::from_secs(2),
            |_, id| {
                hifimule_lifecycle::publish_launch_failure(
                    temp.path(),
                    id,
                    Code::LegacyEndpointOccupied,
                )
                .unwrap();
                Ok(())
            },
        );
        assert_eq!(result.err(), Some(Code::LegacyEndpointOccupied));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn retry_replaces_failed_attempt_and_invalidates_old_results() {
        let coordinator = coordinator();
        coordinator.0.lock().unwrap().status =
            status(LifecycleState::Failed, Some(Code::SpawnFailed));
        let (epoch, _) = coordinator.begin_attempt().unwrap();
        assert_eq!(epoch, 2);
        assert!(!coordinator.current(1));
        assert!(coordinator.current(2));
        assert_eq!(
            coordinator.0.lock().unwrap().status.state,
            LifecycleState::Starting
        );
        coordinator.close();
        assert!(!coordinator.current(2));
        assert!(coordinator.begin_attempt().is_none());
    }
}

#[cfg(test)]
mod window_activation_tests {
    use super::window_to_activate;

    #[test]
    fn splash_wins_while_main_is_unhydrated_and_hidden() {
        assert_eq!(
            window_to_activate(Some(false), Some(false), Some(true), false),
            Some("splashscreen")
        );
        assert_eq!(
            window_to_activate(Some(false), Some(false), Some(false), false),
            Some("splashscreen")
        );
        assert_eq!(
            window_to_activate(Some(false), Some(false), None, false),
            None
        );
    }

    #[test]
    fn ready_main_can_be_restored_when_hidden_or_minimized() {
        assert_eq!(
            window_to_activate(Some(true), Some(false), Some(true), true),
            Some("main")
        );
        assert_eq!(
            window_to_activate(Some(false), Some(true), Some(true), true),
            Some("main")
        );
        assert_eq!(
            window_to_activate(Some(false), Some(false), None, true),
            Some("main")
        );
    }

    #[test]
    fn absent_windows_do_not_consume_a_request() {
        assert_eq!(window_to_activate(None, None, None, false), None);
        assert_eq!(
            window_to_activate(None, None, Some(true), false),
            Some("splashscreen")
        );
    }
}
