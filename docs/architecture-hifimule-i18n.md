# HifiMule i18n — Architecture

**Last Updated:** 2026-11-05 | **Scan depth:** Deep | **Workspace version:** 0.21.0

## Overview

`hifimule-i18n` is a shared Rust crate that embeds a JSON translation catalog at compile time and provides lookup functions. The daemon and the interface both use it.

## Catalog

- **File:** `catalog.json` (~349 KB, 4,026 lines)
- **Languages:** English (`en`, default), French (`fr`), Spanish (`es`), German (`de`)
- **Keys:** 1,092 flat dot-namespaced keys per language (parity enforced by tests)
- **Largest namespaces:** `playback` (316), `basket` (284), `library` (97), `profiles` (57), `device` (54), `playlist` (44), `lifecycle` (28), `login` (25), `repair` (25), `error` (19), `numeric` (16)

## API

| Function | Purpose |
|----------|---------|
| `system_language()` | Resolves language: `HIFIMULE_LANG` env → OS locale (Windows `GetUserDefaultLocaleName` / POSIX `LANG` etc.) → `"en"` |
| `normalize_language(lang)` | Lowercases, `_`→`-`, matches base subtag; unknown → `"en"` |
| `t(key)` | Translate using system language |
| `tf(key, replacements)` | Translate with `{placeholder}` interpolation |
| `translate(language, key)` | Translate in specific language with English fallback |
| `translate_with(language, key, replacements)` | Translate with interpolation and fallback |

## In the interface

`hifimule-cpui/src/text.rs` chooses the language from `HIFIMULE_LANG` or the languages preferred in the system, then looks words up with `translate` and `translate_with`. It adds plurals, dates and the few words CPUI itself shows.
