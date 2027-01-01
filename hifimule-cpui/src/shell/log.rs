//! `ui.log`, for release builds where nothing reads standard output.

#[cfg(any(target_os = "windows", target_os = "macos"))]
const LOG_MAX_BYTES: u64 = 1_048_576; // 1 MB

#[cfg(any(target_os = "windows", target_os = "macos", test))]
fn log_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Simple file-based log for release mode where stdout/stderr are unavailable.
/// Truncates at 1 MB.
pub fn ui_log(msg: &str) {
    // Always try println (works in debug mode)
    println!("{}", msg);

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let timestamp = log_timestamp();

    #[cfg(target_os = "windows")]
    if let Ok(appdata) = std::env::var("APPDATA") {
        let log_dir = std::path::Path::new(&appdata).join("HifiMule");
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
