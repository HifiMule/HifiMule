//! The interface's words, from the catalogue shared with the daemon and the current UI.

use std::borrow::Cow;

use chrono::{DateTime, Datelike, Local, NaiveDate, Timelike};
use cpui::Locale;

use crate::client::RpcError;

pub struct Strings {
    language: Cow<'static, str>,
}

impl Strings {
    pub const ENGLISH: Strings = Strings {
        language: Cow::Borrowed("en"),
    };

    pub fn system() -> Strings {
        let named = std::env::var("HIFIMULE_LANG").ok();
        let preferred = cpui::preferred_languages();
        Strings::new(&language_of(
            named,
            preferred,
            hifimule_i18n::system_language,
        ))
    }

    pub fn new(language: &str) -> Strings {
        Strings {
            language: Cow::Owned(hifimule_i18n::normalize_language(language)),
        }
    }

    pub fn get(&self, key: &str) -> String {
        hifimule_i18n::translate(&self.language, key)
    }

    pub fn with(&self, key: &str, values: &[(&str, &str)]) -> String {
        hifimule_i18n::translate_with(&self.language, key, values)
    }

    fn months(&self) -> [&'static str; 12] {
        match &*self.language {
            "fr" => [
                "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.",
                "nov.", "déc.",
            ],
            "es" => [
                "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
            ],
            "de" => [
                "Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.",
                "Nov.", "Dez.",
            ],
            _ => [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ],
        }
    }

    /// `May 4`. The month is a word, as its number comes second only for some.
    pub fn day_of_year(&self, day: NaiveDate) -> String {
        let (month, number) = (self.months()[day.month0() as usize], day.day());
        match &*self.language {
            "fr" | "es" => format!("{number} {month}"),
            "de" => format!("{number}. {month}"),
            _ => format!("{month} {number}"),
        }
    }

    /// `May 4, 2020`
    pub fn day(&self, day: NaiveDate) -> String {
        let between = if self.language == "en" { "," } else { "" };
        format!("{}{between} {}", self.day_of_year(day), day.year())
    }

    /// `May 4, 2020, 9:07 PM`
    pub fn moment(&self, when: &DateTime<Local>) -> String {
        let day = self.day(when.date_naive());
        let minute = when.minute();
        match &*self.language {
            "fr" => format!("{day} {:02}:{minute:02}", when.hour()),
            "es" | "de" => format!("{day}, {:02}:{minute:02}", when.hour()),
            _ => {
                let (afternoon, hour) = when.hour12();
                let half = if afternoon { "PM" } else { "AM" };
                format!("{day}, {hour}:{minute:02} {half}")
            }
        }
    }

    /// What CPUI itself says, such as in the menu of a text field: it knows English only.
    pub fn locale(&self) -> Locale {
        let mut words = Locale::en();
        words.week_starts_on_sunday = false;
        words.twelve_hour_clock = false;
        match &*self.language {
            "fr" => {
                words.ok = "OK";
                words.cancel = "Annuler";
                words.cut = "Couper";
                words.copy = "Copier";
                words.paste = "Coller";
                words.select_all = "Tout sélectionner";
                words.decrease = "Diminuer";
                words.increase = "Augmenter";
                words.clear = "Effacer";
                words.close = "Fermer";
                words.show_password = "Afficher le mot de passe";
                words.hide_password = "Masquer le mot de passe";
                words.search = "Rechercher…";
                words.no_results = "Aucun résultat";
                words.create = "Créer « {text} »";
                words.hour = "Heure";
                words.minute = "Minute";
                words.pagination = "Pages";
                words.previous_page = "Page précédente";
                words.next_page = "Page suivante";
                words.page = "Page {page}";
                words.current_page = "Page {page}, actuelle";
                words.breadcrumb = "Chemin";
                words.minimum = "Minimum";
                words.maximum = "Maximum";
                words.open_file = "Ouvrir un fichier";
                words.open_folder = "Ouvrir un dossier";
                words.save_file = "Enregistrer";
            }
            "es" => {
                words.ok = "Aceptar";
                words.cancel = "Cancelar";
                words.cut = "Cortar";
                words.copy = "Copiar";
                words.paste = "Pegar";
                words.select_all = "Seleccionar todo";
                words.decrease = "Reducir";
                words.increase = "Aumentar";
                words.clear = "Borrar";
                words.close = "Cerrar";
                words.show_password = "Mostrar contraseña";
                words.hide_password = "Ocultar contraseña";
                words.search = "Buscar…";
                words.no_results = "Sin resultados";
                words.create = "Crear «{text}»";
                words.hour = "Hora";
                words.minute = "Minuto";
                words.pagination = "Páginas";
                words.previous_page = "Página anterior";
                words.next_page = "Página siguiente";
                words.page = "Página {page}";
                words.current_page = "Página {page}, actual";
                words.breadcrumb = "Ruta";
                words.minimum = "Mínimo";
                words.maximum = "Máximo";
                words.open_file = "Abrir archivo";
                words.open_folder = "Abrir carpeta";
                words.save_file = "Guardar archivo";
            }
            "de" => {
                words.ok = "OK";
                words.cancel = "Abbrechen";
                words.cut = "Ausschneiden";
                words.copy = "Kopieren";
                words.paste = "Einfügen";
                words.select_all = "Alles auswählen";
                words.decrease = "Verringern";
                words.increase = "Erhöhen";
                words.clear = "Löschen";
                words.close = "Schließen";
                words.show_password = "Passwort anzeigen";
                words.hide_password = "Passwort verbergen";
                words.search = "Suchen…";
                words.no_results = "Keine Ergebnisse";
                words.create = "„{text}“ erstellen";
                words.hour = "Stunde";
                words.minute = "Minute";
                words.pagination = "Seiten";
                words.previous_page = "Vorherige Seite";
                words.next_page = "Nächste Seite";
                words.page = "Seite {page}";
                words.current_page = "Seite {page}, aktuell";
                words.breadcrumb = "Pfad";
                words.minimum = "Minimum";
                words.maximum = "Maximum";
                words.open_file = "Datei öffnen";
                words.open_folder = "Ordner öffnen";
                words.save_file = "Datei speichern";
            }
            _ => return Locale::en(),
        }
        words
    }
}

/// The language named for HifiMule, or the first one the user prefers. An app opened from the
/// Finder has none of the variables that `otherwise` looks at.
fn language_of(
    named: Option<String>,
    preferred: Vec<String>,
    otherwise: impl FnOnce() -> String,
) -> String {
    let language = named.or_else(|| preferred.into_iter().next());
    language.unwrap_or_else(otherwise)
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn dates_are_told_in_every_language() {
        let day = NaiveDate::from_ymd_opt(2020, 5, 4).unwrap();
        let evening = Local.with_ymd_and_hms(2020, 12, 31, 21, 7, 5).unwrap();
        for (language, whole, short, moment) in [
            ("en", "May 4, 2020", "May 4", "Dec 31, 2020, 9:07 PM"),
            ("fr", "4 mai 2020", "4 mai", "31 déc. 2020 21:07"),
            ("es", "4 may 2020", "4 may", "31 dic 2020, 21:07"),
            ("de", "4. Mai 2020", "4. Mai", "31. Dez. 2020, 21:07"),
        ] {
            let text = Strings::new(language);
            assert_eq!(text.day(day), whole);
            assert_eq!(text.day_of_year(day), short);
            assert_eq!(text.moment(&evening), moment);
        }
        let midnight = Local.with_ymd_and_hms(2020, 1, 2, 0, 5, 0).unwrap();
        assert_eq!(Strings::ENGLISH.moment(&midnight), "Jan 2, 2020, 12:05 AM");
    }

    #[test]
    fn the_words_of_the_toolkit_are_told_in_every_language() {
        let french = Strings::new("fr").locale();
        assert_eq!((french.copy, french.close), ("Copier", "Fermer"));
        assert_eq!(Strings::new("es").locale().paste, "Pegar");
        assert_eq!(Strings::new("de").locale().cancel, "Abbrechen");
        assert_eq!(Strings::ENGLISH.locale(), Locale::en());
    }

    #[test]
    fn the_language_is_the_first_one_preferred() {
        let choose = |named: Option<&str>, preferred: &[&str]| {
            let preferred = preferred.iter().map(|tag| (*tag).to_owned());
            Strings::new(&language_of(
                named.map(str::to_owned),
                preferred.collect(),
                || "de".into(),
            ))
            .language
            .into_owned()
        };
        assert_eq!(choose(None, &["fr-FR", "en-US"]), "fr");
        // As in the current interface, the next ones do not count.
        assert_eq!(choose(None, &["ja-JP", "fr-FR"]), "en");
        assert_eq!(choose(Some("es"), &["fr-FR"]), "es");
        assert_eq!(choose(None, &[]), "de");
    }

    #[test]
    fn every_language_has_the_same_words() {
        let catalog: serde_json::Value = serde_json::from_str(hifimule_i18n::CATALOG_JSON).unwrap();
        let keys = |language: &str| -> Vec<&String> {
            catalog[language].as_object().unwrap().keys().collect()
        };
        let named = |words: &serde_json::Value| -> Vec<String> {
            let words = words.as_str().unwrap().split('{').skip(1);
            let mut names: Vec<_> = words
                .filter_map(|w| Some(w.split_once('}')?.0.into()))
                .collect();
            names.sort();
            names.dedup();
            names
        };
        for language in ["fr", "es", "de"] {
            assert_eq!(keys(language), keys("en"));
            for (key, words) in catalog["en"].as_object().unwrap() {
                let told = &catalog[language][key];
                assert_eq!(named(told), named(words), "{language} {key}");
            }
        }
    }
}
