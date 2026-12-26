#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_DEVICE_PROFILES_PATH: PathBuf; }

use anyhow::{Result, anyhow};
use std::path::PathBuf;

#[cfg(test)]
static TEST_APP_DATA_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub fn set_test_app_data_dir(path: PathBuf) {
    *TEST_APP_DATA_DIR.lock().unwrap() = Some(path);
}

#[cfg(test)]
pub fn clear_test_app_data_dir() {
    *TEST_APP_DATA_DIR.lock().unwrap() = None;
}

pub fn get_app_data_dir() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_APP_DATA_DIR.lock().unwrap().clone() {
        return prepare_app_data_dir(path);
    }

    prepare_app_data_dir(hifimule_lifecycle::resolve_app_data_dir()?)
}

fn prepare_app_data_dir(path: PathBuf) -> Result<PathBuf> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        if !path.is_dir() {
            builder.create(&path)?;
        }
        let permissions = std::fs::metadata(&path)?.permissions();
        if permissions.mode() & 0o777 != 0o700 {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(not(unix))]
    builder.create(&path)?;
    Ok(path)
}

#[cfg(unix)]
pub(crate) fn restrict_data_file(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn get_device_profiles_path() -> Result<PathBuf> {
    #[cfg(test)]
    if let Ok(path) = TEST_DEVICE_PROFILES_PATH.try_with(Clone::clone) { return Ok(path); }
    Ok(get_app_data_dir()?.join("device-profiles.json"))
}

/// Returns the local filesystem path for the cached MTP device manifest.
/// MTP writes are unreliable on some devices (e.g. Garmin); the local cache
/// is the authoritative manifest store and is preferred over the on-device copy.
pub fn get_local_mtp_manifest_path(device_id: &str) -> Result<PathBuf> {
    let dir = get_app_data_dir()?.join("manifests");
    std::fs::create_dir_all(&dir)
        .map_err(|e| anyhow!("Failed to create manifests directory: {}", e))?;
    Ok(dir.join(format!("{}.json.zst", device_id)))
}
