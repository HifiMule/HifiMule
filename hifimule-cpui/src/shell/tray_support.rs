//! Whether this desktop can show the daemon's tray icon. GNOME needs an extension for it.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraySupport {
    Available,
    Missing {
        fedora: bool,
    },
    Unknown,
    /// Another desktop, which has its own ways.
    NotApplicable,
}

#[cfg(not(target_os = "linux"))]
pub fn probe() -> TraySupport {
    TraySupport::NotApplicable
}

#[cfg(any(target_os = "linux", test))]
fn is_gnome(desktop: &str) -> bool {
    let mut names = desktop.split([':', ';']);
    names.any(|name| name.trim().eq_ignore_ascii_case("gnome"))
}

/// Reads whether a tray host is registered, or the D-Bus name of the error met instead.
#[cfg(any(target_os = "linux", test))]
fn classify(host: Result<bool, Option<&str>>, fedora: bool) -> TraySupport {
    match host {
        Ok(true) => TraySupport::Available,
        Ok(false)
        | Err(Some(
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner",
        )) => TraySupport::Missing { fedora },
        Err(_) => TraySupport::Unknown,
    }
}

#[cfg(target_os = "linux")]
fn host_registered() -> Result<bool, Option<String>> {
    let connection = zbus::blocking::Connection::session().map_err(|_| None)?;
    let watcher = "org.kde.StatusNotifierWatcher";
    let mut call = zbus::message::Message::method_call("/StatusNotifierWatcher", "Get")
        .and_then(|call| call.destination(watcher))
        .and_then(|call| call.interface("org.freedesktop.DBus.Properties"))
        .map_err(|_| None)?;
    // Only a host that already runs counts.
    call = call
        .with_flags(zbus::message::Flags::NoAutoStart)
        .map_err(|_| None)?;
    let call = call
        .build(&(watcher, "IsStatusNotifierHostRegistered"))
        .map_err(|_| None)?;
    let serial = call.primary_header().serial_num();
    let replies = zbus::blocking::MessageIterator::from(&connection);
    connection.send(&call).map_err(|_| None)?;
    for reply in replies {
        let reply = reply.map_err(|_| None)?;
        let header = reply.header();
        if header.reply_serial() != Some(serial) {
            continue;
        }
        if let Some(error) = header.error_name() {
            return Err(Some(error.to_string()));
        }
        let body = reply.body();
        let value: zbus::zvariant::Value<'_> = body.deserialize().map_err(|_| None)?;
        return bool::try_from(value).map_err(|_| None);
    }
    Err(None)
}

/// Asks the session bus. Blocks for two seconds at most.
#[cfg(target_os = "linux")]
pub fn probe() -> TraySupport {
    let system = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let mut ids = system.lines().filter_map(|line| line.strip_prefix("ID="));
    let fedora = ids.any(|id| id.trim_matches(['"', '\'']).eq_ignore_ascii_case("fedora"));
    let named = |name| {
        let desktop = std::env::var(name).ok();
        desktop.filter(|desktop: &String| !desktop.trim().is_empty())
    };
    let desktop = named("XDG_CURRENT_DESKTOP").or_else(|| named("XDG_SESSION_DESKTOP"));
    if !is_gnome(&desktop.unwrap_or_default()) {
        return TraySupport::NotApplicable;
    }
    // Neither connecting nor waiting for the answer has a limit of its own.
    let (done, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(host_registered()));
    let limit = std::time::Duration::from_secs(2);
    let host = answer.recv_timeout(limit).unwrap_or(Err(None));
    let host = host
        .as_ref()
        .map(|host| *host)
        .map_err(|name| name.as_deref());
    classify(host, fedora)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_is_told_by_a_whole_name() {
        for desktop in [
            "GNOME",
            "gnome",
            "ubuntu:GNOME",
            "GNOME:Unity",
            " GNOME ;other",
        ] {
            assert!(is_gnome(desktop), "{desktop}");
        }
        for desktop in ["", "KDE", "X-GNOME", "gnome-classic", "Windows"] {
            assert!(!is_gnome(desktop), "{desktop}");
        }
    }

    #[test]
    fn only_a_missing_host_is_missing() {
        assert_eq!(classify(Ok(true), true), TraySupport::Available);
        let missing = TraySupport::Missing { fedora: true };
        assert_eq!(classify(Ok(false), true), missing);
        for name in ["ServiceUnknown", "NameHasNoOwner"] {
            let name = format!("org.freedesktop.DBus.Error.{name}");
            assert_eq!(classify(Err(Some(&name)), true), missing);
        }
        for name in [None, Some("org.freedesktop.DBus.Error.NoReply")] {
            assert_eq!(classify(Err(name), true), TraySupport::Unknown);
        }
    }
}
