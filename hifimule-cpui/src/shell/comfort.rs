//! What the system was told about the person in front of it: CPUI does not read this.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Comfort {
    /// A screen reader runs.
    pub reader: bool,
    /// Nothing should move without need.
    pub still: bool,
}

thread_local! {
    static READER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a screen reader runs, for what is drawn on this thread.
pub fn has_reader() -> bool {
    READER.get()
}

pub fn set_reader(runs: bool) {
    READER.set(runs);
}

#[cfg(target_os = "macos")]
pub fn read() -> Comfort {
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
    Comfort {
        reader: workspace.isVoiceOverEnabled(),
        still: workspace.accessibilityDisplayShouldReduceMotion(),
    }
}

#[cfg(windows)]
pub fn read() -> Comfort {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SPI_GETSCREENREADER, SystemParametersInfoW,
    };
    let ask = |what| {
        let mut answer: i32 = 0;
        // SAFETY: both questions write one BOOL to the address given.
        let told = unsafe { SystemParametersInfoW(what, 0, (&raw mut answer).cast(), 0) };
        (told != 0).then_some(answer != 0)
    };
    Comfort {
        reader: ask(SPI_GETSCREENREADER).unwrap_or(false) || narrator_runs(),
        still: ask(SPI_GETCLIENTAREAANIMATION) == Some(false),
    }
}

/// Narrator does not set what other screen readers do, but it keeps this value.
#[cfg(windows)]
fn narrator_runs() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::core::w;
    let mut runs: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the names end with a zero, and the answer fits in the size given.
    let told = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Narrator\\NoRoam"),
            w!("RunningState"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut runs).cast(),
            &raw mut size,
        )
    };
    told == 0 && runs != 0
}

/// Asks the session bus. Blocks for two seconds at most; what has not answered by then is taken
/// as it was the last time, and is not asked again before it has.
#[cfg(target_os = "linux")]
pub fn read() -> Comfort {
    static READER: Asked = Asked::new();
    static STILL: Asked = Asked::new();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let reader = READER.ask(reader_runs);
    let still = STILL.ask(|| animations_wanted().map(|wanted| !wanted));
    Comfort {
        reader: READER.answer(reader, until),
        still: STILL.answer(still, until),
    }
}

/// A question to another program, which may never answer.
#[cfg(target_os = "linux")]
struct Asked {
    waiting: std::sync::atomic::AtomicBool,
    last: std::sync::atomic::AtomicBool,
}

#[cfg(target_os = "linux")]
impl Asked {
    const fn new() -> Asked {
        Asked {
            waiting: std::sync::atomic::AtomicBool::new(false),
            last: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn ask(
        &'static self,
        question: impl FnOnce() -> Option<bool> + Send + 'static,
    ) -> Option<std::sync::mpsc::Receiver<()>> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.waiting.swap(true, SeqCst) {
            return None;
        }
        let (done, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            self.last.store(question().unwrap_or(false), SeqCst);
            self.waiting.store(false, SeqCst);
            // Nobody waits any more if it took too long.
            let _ = done.send(());
        });
        Some(answer)
    }

    fn answer(
        &self,
        asked: Option<std::sync::mpsc::Receiver<()>>,
        until: std::time::Instant,
    ) -> bool {
        if let Some(asked) = asked {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let _ = asked.recv_timeout(left);
        }
        self.last.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(target_os = "linux")]
fn reader_runs() -> Option<bool> {
    let session = zbus::blocking::Connection::session().ok()?;
    let status =
        zbus::blocking::Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status");
    status.ok()?.get_property("ScreenReaderEnabled").ok()
}

/// As GNOME and the desktops that follow it tell through the portal.
#[cfg(target_os = "linux")]
fn animations_wanted() -> Option<bool> {
    let session = zbus::blocking::Connection::session().ok()?;
    let settings = zbus::blocking::Proxy::new(
        &session,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    );
    let asked = &("org.gnome.desktop.interface", "enable-animations");
    let told = settings.ok()?.call_method("Read", asked).ok()?;
    let told: zbus::zvariant::OwnedValue = told.body().deserialize().ok()?;
    unwrapped(told.into())
}

/// The portal wraps its answer once more than the call does.
#[cfg(target_os = "linux")]
fn unwrapped(told: zbus::zvariant::Value<'_>) -> Option<bool> {
    let mut told = told;
    while let zbus::zvariant::Value::Value(inner) = told {
        told = *inner;
    }
    bool::try_from(told).ok()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::unwrapped;
    use zbus::zvariant::Value;

    #[test]
    fn the_answer_of_the_portal_is_read_however_it_is_wrapped() {
        for wanted in [true, false] {
            let once = Value::Value(Box::new(Value::Bool(wanted)));
            let twice = Value::Value(Box::new(once.try_clone().unwrap()));
            for told in [Value::Bool(wanted), once, twice] {
                assert_eq!(unwrapped(told), Some(wanted));
            }
        }
        assert_eq!(unwrapped(Value::U32(1)), None);
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
pub fn read() -> Comfort {
    Comfort::default()
}
