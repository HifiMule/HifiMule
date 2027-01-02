//! Recognizes iPods from the files Apple's firmware and tools keep on them. Only reads.
use super::DeviceClass;
use anyhow::{Context, Result, ensure};
use rpodlib::{FlatSysInfo, IpodModel, SysInfoProperties, resolve_ipod_info, resolve_path};
use std::io::Read;
use std::path::Path;

/// The files are a few dozen KiB. A damaged one must not fill the memory.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// rpodlib's reader calls itself for each nested list, and would exhaust the stack.
const MAX_PLIST_LISTS: usize = 512;
/// Enough for that many levels, which the 2 MiB of an ordinary thread are not in a debug build.
const PLIST_STACK_BYTES: usize = 16 * 1024 * 1024;

/// An iPod, and its entry in rpodlib's table when its serial or model number is known.
#[derive(Debug, Clone, PartialEq)]
pub struct AppleDeviceInfo {
    pub model: Option<&'static rpodlib::IpodInfo>,
}

impl AppleDeviceInfo {
    pub fn model_name(&self) -> Option<&'static str> {
        self.model.map(|info| info.model.name_string())
    }
}

/// Looks for an iPod on a mounted device. Says in the log why one was not recognized.
pub(super) async fn recognize(path: &Path, class: &DeviceClass) -> Option<AppleDeviceInfo> {
    if *class != DeviceClass::Msc {
        return None;
    }
    let root = path.to_path_buf();
    let examine = move || {
        if let Some(report) = super::apple_report::describe(&root) {
            crate::daemon_log!("{report}");
        }
        detect_apple_device(&root)
    };
    let result = tokio::task::spawn_blocking(examine)
        .await
        .unwrap_or_else(|error| Err(error.into()));
    match result {
        Ok(found) => {
            if let Some(found) = &found {
                crate::daemon_log!(
                    "[Device] Apple device recognized at {:?}: {}",
                    path,
                    found.model.map_or("unknown model".into(), |info| format!(
                        "{} {}, {}",
                        info.model_number,
                        info.model.name_string(),
                        info.generation.name_string()
                    ))
                );
            }
            found
        }
        Err(error) => {
            crate::daemon_log!(
                "[Device] {:?} has an iPod_Control folder but is not recognized as an Apple device, so apple mode is unavailable: {:#}",
                path,
                error
            );
            None
        }
    }
}

/// `None` when nothing Apple is there. An error says why an `iPod_Control` folder was not enough.
fn detect_apple_device(root: &Path) -> Result<Option<AppleDeviceInfo>> {
    let Some(control) = resolve_path(root, ["iPod_Control"]).filter(|path| path.is_dir()) else {
        return Ok(None);
    };
    let extended = resolve_path(&control, ["Device", "SysInfoExtended"])
        .map(|path| read_extended(&path).context("SysInfoExtended cannot be used"))
        .transpose()?;
    let flat = resolve_path(&control, ["Device", "SysInfo"])
        .map(|path| read_bounded(&path).context("SysInfo cannot be read"))
        .transpose();
    let model_number = flat.as_ref().ok().and_then(|bytes| {
        FlatSysInfo::from_bytes(bytes.as_deref()?)
            .get("ModelNumStr")
            .map(str::to_owned)
    });
    let serial = extended.as_ref().and_then(SysInfoProperties::serial_number);
    let info = resolve_ipod_info(serial, model_number.as_deref());
    let model = (!matches!(info.model, IpodModel::Invalid | IpodModel::Unknown)).then_some(info);
    if extended.is_none() && model.is_none() {
        // A restored iPod has an empty SysInfo until something fills it.
        let database = resolve_path(&control, ["iTunes", "iTunesDB"])
            .context("there is no iTunesDB")
            .and_then(|path| check_database(&path).context("iTunesDB cannot be used"));
        if let Err(error) = database {
            flat?;
            return Err(error.context(format!(
                "there is no SysInfoExtended, and SysInfo names no known model ({})",
                model_number.as_deref().unwrap_or("none")
            )));
        }
    }
    Ok(Some(AppleDeviceInfo { model }))
}

pub(super) fn read_extended(path: &Path) -> Result<SysInfoProperties> {
    let xml = String::from_utf8(read_bounded(path)?)?;
    // Comments and odd spacing make the real depth hard to tell, but it cannot exceed the total.
    let lists = xml
        .split('<')
        .map(str::trim_start)
        .filter(|tag| tag.starts_with("dict") || tag.starts_with("array"))
        .count();
    ensure!(lists <= MAX_PLIST_LISTS, "it has too many lists");
    let properties = std::thread::Builder::new()
        .stack_size(PLIST_STACK_BYTES)
        .spawn(move || SysInfoProperties::from_xml(&xml))?
        .join()
        .map_err(|_| anyhow::anyhow!("its reader failed"))??;
    let named = |value: Option<&str>| value.is_some_and(|value| !value.trim().is_empty());
    ensure!(
        named(properties.serial_number()) || named(properties.firewire_id()),
        "it has neither a serial number nor a FireWire identifier"
    );
    Ok(properties)
}

/// Whether the file is a music database that is all there. Its content is not read.
fn check_database(path: &Path) -> Result<()> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut start = [0; 12];
    file.read_exact(&mut start)?;
    let number =
        |at: usize| u32::from_le_bytes([start[at], start[at + 1], start[at + 2], start[at + 3]]);
    let (header, total) = (number(4), number(8));
    ensure!(start.starts_with(b"mhbd"), "it is not a music database");
    ensure!(
        header as usize >= start.len() && header <= total && u64::from(total) == size,
        "it is incomplete"
    );
    Ok(())
}

pub(super) fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "it is larger than 1 MiB"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NANO: &str =
        include_str!("../../../dependencies/rpodlib/tests/fixtures/sysinfo/ipod_nano_3g.xml");

    fn device(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        root
    }
    const EXTENDED: &str = "iPod_Control/Device/SysInfoExtended";
    const FLAT: &str = "iPod_Control/Device/SysInfo";

    fn model(root: &tempfile::TempDir) -> Option<&'static str> {
        detect_apple_device(root.path())
            .unwrap()
            .expect("an Apple device")
            .model
            .map(|m| m.model_number)
    }

    #[test]
    fn a_device_without_ipod_control_is_not_apple() {
        for file in ["Music/song.mp3", "iPod_Control"] {
            assert_eq!(
                detect_apple_device(device(&[(file, b"x")]).path()).unwrap(),
                None,
                "{file}"
            );
        }
    }

    #[test]
    fn sysinfo_extended_identifies_the_device_and_its_model_when_known() {
        // This serial is in no table: the device is known to be an iPod, not which one.
        assert_eq!(model(&device(&[(EXTENDED, NANO.as_bytes())])), None);
        let known = NANO.replace("3N7380ABCDE", "3N7380ABY0P");
        assert_eq!(
            model(&device(&[(EXTENDED, known.as_bytes())])),
            Some("A978")
        );
        // FAT file systems may return the names in another case.
        assert_eq!(
            model(&device(&[(
                "IPOD_CONTROL/DEVICE/SYSINFOEXTENDED",
                known.as_bytes()
            )])),
            Some("A978")
        );
        // The older file names the model when the serial does not.
        let both = device(&[(EXTENDED, NANO.as_bytes()), (FLAT, b"ModelNumStr: MA978\n")]);
        assert_eq!(model(&both), Some("A978"));
    }

    #[test]
    fn sysinfo_alone_needs_a_known_model() {
        assert_eq!(
            model(&device(&[(
                FLAT,
                b"BoardHwName: iPod\r\nModelNumStr: xA146\r\n"
            )])),
            Some("A146")
        );
        for content in [
            &b""[..],
            b"ModelNumStr: ZZ999\n",
            b"ModelNumStr:\n",
            b"\xff\xfe\x00",
        ] {
            let error = detect_apple_device(device(&[(FLAT, content)]).path()).unwrap_err();
            assert!(error.to_string().contains("SysInfo"), "{error:#}");
        }
    }

    #[test]
    fn an_unusable_sysinfo_extended_is_refused_even_beside_a_good_sysinfo() {
        let oversized = vec![b' '; 2 * 1024 * 1024];
        let nested = ["<array>", "< array>", "<array><!--</array>-->"]
            .map(|level| format!("<plist>{}", level.repeat(40_000)));
        for content in [
            &b""[..],
            b"not a plist",
            b"\xff\xfe\x00",
            b"<plist><dict><key>SerialNumber</key><string>3N7",
            b"<plist><array/></plist>",
            b"<plist><dict/></plist>",
            oversized.as_slice(),
            nested[0].as_bytes(),
            nested[1].as_bytes(),
            nested[2].as_bytes(),
        ] {
            let root = device(&[(EXTENDED, content), (FLAT, b"ModelNumStr: MA146\n")]);
            let error = detect_apple_device(root.path()).unwrap_err();
            assert!(
                format!("{error:#}").contains("SysInfoExtended"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn the_most_lists_allowed_are_read_side_by_side_or_nested() {
        // One more is the dictionary around them.
        let lists = MAX_PLIST_LISTS - 1;
        for value in [
            format!("<array>{}</array>", "<array/>".repeat(lists - 1)),
            format!("{}{}", "<array>".repeat(lists), "</array>".repeat(lists)),
        ] {
            let xml = format!(
                "<plist><dict><key>SerialNumber</key><string>3N7380ABY0P</string><key>Other</key>{value}</dict></plist>"
            );
            assert_eq!(model(&device(&[(EXTENDED, xml.as_bytes())])), Some("A978"));
        }
    }

    #[test]
    fn a_whole_itunesdb_identifies_an_ipod_whose_sysinfo_says_nothing() {
        const DATABASE: &str = "iPod_Control/iTunes/iTunesDB";
        let database = |magic: &[u8], header: u32, total: u32| {
            let mut bytes = [magic, &header.to_le_bytes(), &total.to_le_bytes()].concat();
            bytes.resize(300, 0);
            bytes
        };
        let good = database(b"mhbd", 244, 300);
        // As on an iPod that was just restored.
        assert_eq!(model(&device(&[(FLAT, b""), (DATABASE, &good)])), None);
        assert_eq!(model(&device(&[(DATABASE, &good)])), None);
        assert_eq!(
            model(&device(&[(FLAT, b"ModelNumStr: ZZ999"), (DATABASE, &good)])),
            None
        );
        assert_eq!(
            model(&device(&[(FLAT, b"ModelNumStr: xA146"), (DATABASE, &good)])),
            Some("A146")
        );
        for bad in [
            vec![],
            b"mhbd".to_vec(),
            database(b"xxxx", 244, 300),
            database(b"mhbd", 244, 301),
            database(b"mhbd", 244, 299),
            database(b"mhbd", 301, 300),
            database(b"mhbd", 0, 300),
        ] {
            let root = device(&[(FLAT, b""), (DATABASE, &bad)]);
            let error = detect_apple_device(root.path()).unwrap_err();
            assert!(format!("{error:#}").contains("iTunesDB"), "{error:#}");
        }
        let root = device(&[(EXTENDED, b"damaged"), (DATABASE, &good)]);
        assert!(detect_apple_device(root.path()).is_err());
    }

    #[test]
    fn an_ipod_control_folder_without_details_is_refused() {
        for file in ["iPod_Control/Music/F00/a.mp3", "iPod_Control/Device/other"] {
            assert!(detect_apple_device(device(&[(file, b"x")]).path()).is_err());
        }
    }
}
