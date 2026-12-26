//! Where a device and what is recorded of it differ, after a sync that was interrupted.

use serde::Deserialize;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    #[serde(rename = "jellyfinId")]
    pub id: String,
    pub name: String,
    pub local_path: String,
}

impl Entry {
    /// The folder and the name of the file.
    pub fn place(&self) -> (&str, &str) {
        self.local_path
            .rsplit_once('/')
            .unwrap_or(("", &self.local_path))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Found {
    /// Recorded, but not on the device.
    pub missing: Vec<Entry>,
    /// On the device, but not recorded.
    pub orphaned: Vec<Entry>,
}

impl Found {
    pub fn is_clean(&self) -> bool {
        self.missing.is_empty() && self.orphaned.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct Repair {
    /// `None` while it is looked for.
    pub found: Option<Result<Found, String>>,
    /// Something is being changed: nothing else can be, and the dialog stays.
    pub busy: bool,
    /// The file whose entry is being picked, by its path.
    pub linking: Option<String>,
    pub picked: String,
}

impl Repair {
    pub fn looked(&mut self, answer: Result<Found, String>) {
        self.found = Some(answer);
        self.busy = false;
        self.linking = None;
        self.picked.clear();
    }

    fn missing(&self) -> &[Entry] {
        match &self.found {
            Some(Ok(found)) => &found.missing,
            _ => &[],
        }
    }

    /// Which entry this file belongs to: the only one missing, or `None` to have it picked.
    pub fn link(&mut self, path: &str) -> Option<String> {
        if self.busy {
            return None;
        }
        match self.missing() {
            [] => None,
            [only] => Some(only.id.clone()),
            _ => {
                self.linking = Some(path.to_owned());
                self.picked.clear();
                None
            }
        }
    }

    /// Every entry that is missing.
    pub fn all_missing(&self) -> Vec<String> {
        self.missing()
            .iter()
            .map(|entry| entry.id.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            name: id.into(),
            local_path: format!("Music/{id}.mp3"),
        }
    }

    fn found(missing: &[&str]) -> Repair {
        let missing = missing.iter().map(|id| entry(id)).collect();
        let mut repair = Repair::default();
        repair.looked(Ok(Found {
            missing,
            orphaned: vec![entry("x")],
        }));
        repair
    }

    #[test]
    fn a_file_belongs_to_the_only_entry_missing_or_to_the_one_picked() {
        assert_eq!(found(&[]).link("Music/x.mp3"), None);
        assert_eq!(found(&["a"]).link("Music/x.mp3").as_deref(), Some("a"));
        let mut several = found(&["a", "b"]);
        assert_eq!(several.link("Music/x.mp3"), None);
        assert_eq!(several.linking.as_deref(), Some("Music/x.mp3"));
        assert_eq!(several.all_missing(), ["a", "b"]);
        several.looked(Err("gone".into()));
        assert!(several.linking.is_none() && several.all_missing().is_empty());
    }

    #[test]
    fn a_file_is_told_with_its_folder() {
        assert_eq!(entry("a").place(), ("Music", "a.mp3"));
        let root = Entry {
            local_path: "a.mp3".into(),
            ..Entry::default()
        };
        assert_eq!(root.place(), ("", "a.mp3"));
    }
}
