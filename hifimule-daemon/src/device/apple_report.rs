//! What the log says about a connected iPod, for users to copy into a bug report. Only reads, and leaves
//! out the serial number and FireWire identifier, which belong to one device.
use rpodlib::{DeviceCapabilities, FlatSysInfo, IpodModel, SysInfoProperties, resolve_path};
use std::fmt::Write;
use std::io::Read;
use std::path::Path;

/// Values come from files anyone can have written.
const MAX_VALUE_CHARS: usize = 40;
const DATABASES: [&str; 7] = [
    "iTunesDB",
    "iTunesCDB",
    "iTunesSD",
    "iTunes Library.itlp",
    "Play Counts",
    "iTunesStats",
    "PlayCounts.plist",
];

/// `None` when the device has no `iPod_Control` folder.
pub(super) fn describe(root: &Path) -> Option<String> {
    let control = resolve_path(root, ["iPod_Control"]).filter(|path| path.is_dir())?;
    let find = |parts: &[&str]| resolve_path(&control, parts);
    let extended =
        find(&["Device", "SysInfoExtended"]).map(|path| super::apple::read_extended(&path));
    let properties = extended.as_ref().and_then(|read| read.as_ref().ok());
    let flat = find(&["Device", "SysInfo"]).map(|path| super::apple::read_bounded(&path));
    let entries = flat.as_ref().and_then(|read| read.as_ref().ok());
    let entries = FlatSysInfo::from_bytes(entries.map_or(&[], Vec::as_slice));
    let entry = |name| entries.get(name).filter(|value| !value.is_empty());

    let serial = properties.and_then(SysInfoProperties::serial_number);
    // As `apple` finds the model: it does not use the serial number in `SysInfo`.
    let info = rpodlib::resolve_ipod_info(serial, entry("ModelNumStr"));
    let serial = serial.or_else(|| entry("pszSerialNumber"));
    let capabilities = match properties {
        Some(properties) => DeviceCapabilities::from_ipod_info_with_sysinfo(info, properties),
        None => DeviceCapabilities::from_ipod_info(info),
    };
    let model = match info.model {
        IpodModel::Invalid | IpodModel::Unknown => "unknown".to_owned(),
        model => format!(
            "{} {}, {}, {} GB",
            info.model_number,
            model.name_string(),
            info.generation.name_string(),
            info.capacity_gb
        ),
    };
    let guid = properties
        .and_then(SysInfoProperties::firewire_id)
        .or_else(|| entry("FirewireGuid"));
    let firmware = properties
        .and_then(SysInfoProperties::firmware_version)
        .or_else(|| entry("visibleBuildID"));

    let mut report = String::from("[iPod] Details for bug reports:");
    let mut line = |name: &str, value: String| {
        let _ = write!(report, "\n  {name}: {value}");
    };
    line(
        "HifiMule",
        format!(
            "{} on {} {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    line("Model", model);
    line("ModelNumStr", value(entry("ModelNumStr")));
    // Apple gives these three characters to every iPod of one model and color.
    let ending = serial.and_then(|serial| serial.trim().get(serial.trim().len().checked_sub(3)?..));
    line("End of the serial number", value(ending));
    line("Board", value(entry("BoardHwName")));
    line("Firmware", value(firmware));
    line(
        "SysInfo",
        match &flat {
            None => "missing".into(),
            Some(Ok(bytes)) => format!("{} bytes", bytes.len()),
            Some(Err(error)) => format!("unusable, {error:#}"),
        },
    );
    line(
        "SysInfoExtended",
        match &extended {
            None => "missing".into(),
            Some(Ok(read)) => format!("family {}, database {}", read.family_id, read.db_version),
            Some(Err(error)) => format!("unusable, {error:#}"),
        },
    );
    line(
        "Signature",
        format!(
            "{:?}, FirewireGuid {}, HashInfo {}",
            capabilities.checksum_type(),
            presence(guid.is_some()),
            presence(find(&["Device", "HashInfo"]).is_some())
        ),
    );
    line(
        "Cover sizes",
        capabilities.cover_art_formats().len().to_string(),
    );
    line("iTunes files", sizes(&control, "iTunes", &DATABASES));
    line("Artwork files", sizes(&control, "Artwork", &["ArtworkDB"]));
    line(
        "Database",
        find(&["iTunes", "iTunesCDB"])
            .filter(|path| path.metadata().is_ok_and(|data| data.len() > 0))
            .or_else(|| find(&["iTunes", "iTunesDB"]))
            .map_or("missing".into(), |path| header(&path)),
    );
    line(
        "Music folders",
        rpodlib::musicdirs_number_by_mountpoint(root).to_string(),
    );
    let gigabytes = |bytes: u64| bytes as f64 / 1e9;
    line(
        "Storage",
        super::get_storage_info(root).map_or("unknown".into(), |storage| {
            format!(
                "{}, {:.1} GB free of {:.1} GB",
                super::file_system(root).unwrap_or_else(|| "unknown file system".into()),
                gigabytes(storage.free_bytes),
                gigabytes(storage.total_bytes)
            )
        }),
    );
    Some(report)
}

fn presence(there: bool) -> &'static str {
    if there { "present" } else { "missing" }
}

fn value(value: Option<&str>) -> String {
    value.map_or("missing".into(), |value| {
        let clean = value.chars().filter(|char| !char.is_control());
        clean.take(MAX_VALUE_CHARS).collect()
    })
}

fn sizes(control: &Path, folder: &str, names: &[&str]) -> String {
    let found: Vec<_> = names
        .iter()
        .filter_map(|name| {
            let data = resolve_path(control, [folder, name])?.metadata().ok()?;
            Some(if data.is_dir() {
                format!("{name} (folder)")
            } else {
                format!("{name} ({} bytes)", data.len())
            })
        })
        .collect();
    if found.is_empty() {
        "none".into()
    } else {
        found.join(", ")
    }
}

/// The numbers that tell how the music database has to be written.
fn header(path: &Path) -> String {
    let mut start = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(0xa9).read_to_end(&mut start));
    if let Err(error) = read {
        return format!("unreadable, {error}");
    }
    let number = |at: usize| {
        let bytes = start.get(at..)?.first_chunk()?;
        Some(u32::from_le_bytes(*bytes))
    };
    let (true, Some(length), Some(version)) = (start.starts_with(b"mhbd"), number(4), number(0x10))
    else {
        return "not a music database".into();
    };
    // Older iPods have a header too short to hold these.
    let scheme = start.get(0x30).filter(|_| length > 0x31).unwrap_or(&0);
    let compressed = length > 0xa8 && start.get(0xa8) == Some(&1);
    format!(
        "version {version:#x}, header of {length} bytes, signature {scheme}, {}",
        if compressed {
            "compressed"
        } else {
            "not compressed"
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NANO: &str =
        include_str!("../../../dependencies/rpodlib/tests/fixtures/sysinfo/ipod_nano_3g.xml");

    fn device(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = root.path().join("iPod_Control").join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        root
    }

    #[test]
    fn tells_the_model_and_keeps_what_belongs_to_one_ipod() {
        let extended = NANO
            .replace("3N7380ABCDE", "3N7380ABY0P")
            .replace("DBVersion</key><integer>2", "DBVersion</key><integer>3");
        let mut database = b"mhbd".to_vec();
        database.extend(244u32.to_le_bytes());
        database.resize(300, 0);
        (database[0x10], database[0x30]) = (0x19, 1);
        let root = device(&[
            ("Device/SysInfoExtended", extended.as_bytes()),
            (
                "Device/SysInfo",
                b"ModelNumStr: MA978\nBoardHwName: iPod N46\nFirewireGuid: 000A2700FEDCBA98\n",
            ),
            ("iTunes/iTunesDB", &database),
        ]);
        let report = describe(root.path()).unwrap();
        for part in [
            env!("CARGO_PKG_VERSION"),
            "Model: A978",
            "ModelNumStr: MA978",
            "End of the serial number: Y0P",
            "Board: iPod N46",
            "Signature: Hash58, FirewireGuid present, HashInfo missing",
            "iTunes files: iTunesDB (300 bytes)",
            "Database: version 0x19, header of 244 bytes, signature 1, not compressed",
        ] {
            assert!(report.contains(part), "{part} is not in {report}");
        }
        for private in ["3N7380", "000A2700"] {
            assert!(!report.contains(private), "{private} is in {report}");
        }
        assert!(!report.contains("unknown file system"), "{report}");
    }

    #[test]
    fn an_ipod_that_is_not_recognized_is_described_too() {
        let long = format!("ModelNumStr: {}\n", "x\u{1b}".repeat(4000));
        for (files, part) in [
            (vec![("Device/other", &b""[..])], "SysInfo: missing"),
            (vec![("Device/SysInfo", b"")], "SysInfo: 0 bytes"),
            (
                vec![("Device/SysInfoExtended", b"no")],
                "SysInfoExtended: unusable",
            ),
            (
                vec![("iTunes/iTunesDB", b"")],
                "Database: not a music database",
            ),
            (
                vec![("iTunes/iTunesDB", b"mhbd")],
                "Database: not a music database",
            ),
            (
                vec![("Device/SysInfo", b"pszSerialNumber: \xc3\xa9\n")],
                "serial number: missing",
            ),
            (vec![("Device/SysInfo", long.as_bytes())], "Model: unknown"),
        ] {
            let report = describe(device(&files).path()).unwrap();
            assert!(report.contains(part), "{part} is not in {report}");
            assert!(report.len() < 1500 && !report.contains('\u{1b}'));
        }
        assert_eq!(describe(tempfile::tempdir().unwrap().path()), None);
    }

    /// Prints the report of a real iPod: `HIFIMULE_TEST_IPOD=/Volumes/… … -- --ignored --nocapture`
    #[test]
    #[ignore = "needs an iPod"]
    fn describes_a_real_ipod() {
        let root = std::env::var("HIFIMULE_TEST_IPOD").unwrap();
        println!("{}", describe(Path::new(&root)).unwrap());
    }
}
