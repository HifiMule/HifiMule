//! The interface's words, from the catalogue shared with the daemon and the current UI.

use std::borrow::Cow;

use crate::client::RpcError;

pub struct Strings {
    language: Cow<'static, str>,
}

impl Strings {
    pub const ENGLISH: Strings = Strings {
        language: Cow::Borrowed("en"),
    };

    pub fn system() -> Strings {
        Strings::new(&hifimule_i18n::system_language())
    }

    pub fn new(language: &str) -> Strings {
        Strings {
            language: Cow::Owned(language.to_owned()),
        }
    }

    pub fn get(&self, key: &str) -> String {
        hifimule_i18n::translate(&self.language, key)
    }

    pub fn with(&self, key: &str, values: &[(&str, &str)]) -> String {
        hifimule_i18n::translate_with(&self.language, key, values)
    }
}

/// What to tell someone about a failed call.
pub fn describe_error(error: &RpcError, text: &Strings) -> String {
    let key = error.data["i18nKey"].as_str().map(str::trim);
    if let Some(key) = key.filter(|key| !key.is_empty()) {
        return text.get(key);
    }
    let message = error.message.trim();
    let unsupported = message.strip_prefix("provider capability is unsupported: ");
    match unsupported.unwrap_or(message) {
        "Unknown server type at this URL" => text.get("error.unknown_server_type"),
        "" => text.get("error.unknown_rpc"),
        _ => message.to_owned(),
    }
}
