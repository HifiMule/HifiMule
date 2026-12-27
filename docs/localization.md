# Localization Guide

HifiMule uses a shared translation catalog for both the daemon and the interface.

## Files

- `hifimule-i18n/catalog.json` is the single source of truth for user-facing translations.
- `hifimule-i18n/src/lib.rs` loads the catalog for the daemon and for `hifimule-cpui`.
- `hifimule-cpui/src/text.rs` chooses the language of the interface and writes dates and plurals.
- `hifimule-ui/src/i18n.ts` and `hifimule-ui/src/i18n-catalog.d.ts` do the same for the former interface.

## Language Selection

Daemon language selection order:

1. `HIFIMULE_LANG`
2. OS user locale, when available
3. `LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`
4. English fallback

Interface language selection order:

1. `HIFIMULE_LANG`
2. The first supported language among those preferred in the system
3. English fallback

Both sides normalize language tags to the base language. For example, `fr-FR`, `fr_CA`, and `fr` all resolve to `fr`; `es-ES`, `es_MX`, and `es` all resolve to `es`.

Currently supported languages:

- `en` — English
- `fr` — French
- `es` — Spanish
- `de` — German

## Add A New Language

1. Add a new top-level object to `hifimule-i18n/catalog.json`.

   Example for a future language (replace `xx` with its code):

   ```json
   {
     "xx": {
       "app.name": "HifiMule",
       "server.default": "Server"
     }
   }
   ```

2. Copy every key from the English `en` catalog into the new language object.

   Do not omit keys. Missing keys fall back to English, but complete catalogs make review easier.

3. Preserve placeholders exactly.

   If English has `{count}`, `{size}`, `{message}`, `{name}`, `{profile}`, `{pct}`, `{completed}`, or `{total}`, the translated string must keep the same placeholder names.

   Good:

   ```json
   "basket.sync.file_counter": "{completed} de {total} archivos"
   ```

   Bad:

   ```json
   "basket.sync.file_counter": "{done} de {all} archivos"
   ```

4. Update language normalization.

   In `hifimule-i18n/src/lib.rs`, add the base language code to `normalize_language()`:

   ```rust
   match lower.split('-').next().unwrap_or(DEFAULT_LANGUAGE) {
       "fr" => "fr".to_string(),
       "es" => "es".to_string(),
       "de" => "de".to_string(),
       _ => DEFAULT_LANGUAGE.to_string(),
   }
   ```

   In `hifimule-cpui/src/text.rs`, add the names of months and days and the words of the toolkit; its tests
   compare every language with English.

   For as long as `hifimule-ui` exists, in `hifimule-ui/src/i18n.ts` add the language to the `Language` type and `SUPPORTED_LANGUAGES`:

   ```ts
   type Language = 'en' | 'fr' | 'es' | 'de' | 'xx';
   const SUPPORTED_LANGUAGES: readonly Language[] = ['en', 'fr', 'es', 'de', 'xx'];
   ```

   Also update `hifimule-ui/src/i18n-catalog.d.ts` to include the new code.

5. Test language selection.

   ```bash
   HIFIMULE_LANG=xx rtk cargo run -p hifimule-cpui
   HIFIMULE_LANG=xx rtk npm run build:daemon -- run -p hifimule-daemon
   ```

6. Run verification.

   ```bash
   rtk cargo test -p hifimule-i18n
   rtk cargo test -p hifimule-cpui --lib text
   rtk npm run build:daemon -- check -p hifimule-daemon
   ```

## Add Or Change A String

1. Add the key to every language object in `hifimule-i18n/catalog.json`.
2. Use `hifimule_i18n::t("key")` or `hifimule_i18n::tf("key", &[("name", value)])` in Rust.
3. Avoid hardcoded user-facing strings in daemon notifications, tray labels, UI labels, buttons, and visible errors.

## Notes

- English is the fallback language.
- Accents and non-ASCII characters are allowed in translations.
- Keep protocol values untranslated. RPC method names, enum values such as `artists`, and manifest fields must remain stable.
- Prefer concise UI labels. Some controls are narrow, especially the basket sidebar and navigation mode bar.
