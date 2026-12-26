//! The interface's words, from the catalogue shared with the daemon and the current UI.

pub struct Strings {
    language: String,
}

impl Strings {
    pub fn system() -> Strings {
        Strings::new(&hifimule_i18n::system_language())
    }

    pub fn new(language: &str) -> Strings {
        Strings {
            language: language.to_owned(),
        }
    }

    pub fn get(&self, key: &str) -> String {
        hifimule_i18n::translate(&self.language, key)
    }

    pub fn with(&self, key: &str, values: &[(&str, &str)]) -> String {
        hifimule_i18n::translate_with(&self.language, key, values)
    }
}
