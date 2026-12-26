//! Numbers as they are typed. What was typed is judged, not what it would be read as.

use crate::text::Strings;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rules {
    pub required: bool,
    pub integer: bool,
    pub min: f64,
    pub max: f64,
    /// At most this many places after the point.
    pub decimals: Option<usize>,
}

/// JavaScript's largest exact integer, which is the daemon's limit too.
const SAFE: f64 = 9_007_199_254_740_991.0;

/// Splits a number as written into digits before and after the point, and its exponent.
fn parts(value: &str) -> Option<(&str, &str, i64)> {
    let value = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (digits, exponent) = match value.split_once(['e', 'E']) {
        Some((digits, exponent)) => (digits, exponent.parse().ok()?),
        None => (value, 0),
    };
    let (whole, rest) = digits.split_once('.').unwrap_or((digits, ""));
    let plain = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    (plain(whole) && plain(rest) && whole.len() + rest.len() > 0).then_some((whole, rest, exponent))
}

/// What is wrong with a number, if anything.
pub fn error(typed: &str, rules: Rules, text: &Strings) -> Option<String> {
    let value = typed.trim();
    if value.is_empty() {
        return rules.required.then(|| text.get("numeric.required"));
    }
    let number = value
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite());
    let (Some(number), Some((whole, rest, exponent))) = (number, parts(value)) else {
        return Some(text.get("numeric.finite"));
    };
    let digits = format!("{whole}{rest}");
    if number == 0.0 && digits.bytes().any(|digit| digit != b'0') {
        return Some(text.get("numeric.converted"));
    }
    if rules.integer {
        let places = usize::try_from(rest.len() as i64 - exponent).unwrap_or(0);
        let fraction = &digits[digits.len().saturating_sub(places)..];
        if number.abs() > SAFE || fraction.bytes().any(|digit| digit != b'0') {
            return Some(text.get("numeric.integer"));
        }
    }
    if let Some(decimals) = rules.decimals {
        let plain = value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
        if !plain || whole.is_empty() || rest.len() > decimals || value.ends_with('.') {
            let count = decimals.to_string();
            return Some(text.with("numeric.precision", &[("count", &count)]));
        }
    }
    let limit = |key, name, limit: f64| text.with(key, &[(name, &limit.to_string())]);
    if number < rules.min {
        Some(limit("numeric.minimum", "min", rules.min))
    } else if number > rules.max {
        Some(limit("numeric.maximum", "max", rules.max))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: Rules = Rules {
        required: true,
        integer: true,
        min: 1.0,
        max: 32.0,
        decimals: None,
    };

    fn said(typed: &str, rules: Rules) -> Option<String> {
        error(typed, rules, &Strings::ENGLISH)
    }

    #[test]
    fn whole_numbers_within_limits_are_taken() {
        for typed in ["1", " 32 ", "2.0", "1e1", "20e-1"] {
            assert_eq!(said(typed, WHOLE), None, "{typed}");
        }
        for (typed, start) in [
            ("", "Enter a value"),
            ("two", "Enter a finite number"),
            ("Infinity", "Enter a finite number"),
            ("NaN", "Enter a finite number"),
            ("1e999", "Enter a finite number"),
            (".", "Enter a finite number"),
            ("1.5", "Enter a whole number"),
            ("15e-1", "Enter a whole number"),
            ("9007199254740993", "Enter a whole number"),
            ("0", "Enter 1 or more"),
            ("33", "Enter 32 or less"),
        ] {
            let said = said(typed, WHOLE).unwrap_or_default();
            assert!(said.starts_with(start), "{typed}: {said}");
        }
        let optional = Rules {
            required: false,
            ..WHOLE
        };
        assert_eq!(said("  ", optional), None);
    }

    #[test]
    fn a_number_that_vanishes_is_told() {
        let tiny = said(
            "1e-999",
            Rules {
                integer: false,
                min: 0.0,
                ..WHOLE
            },
        );
        assert!(tiny.unwrap().contains("converts to a positive"));
    }

    #[test]
    fn places_after_the_point_are_counted() {
        let kbps = Rules {
            integer: false,
            min: 0.001,
            max: 100_000.0,
            decimals: Some(3),
            ..WHOLE
        };
        for typed in ["256", "321.999", "0.001"] {
            assert_eq!(said(typed, kbps), None, "{typed}");
        }
        for typed in ["321.9999", "1e2", "5."] {
            assert!(
                said(typed, kbps).unwrap().contains("3 decimal places"),
                "{typed}"
            );
        }
        assert_eq!(said("0", kbps).unwrap(), "Enter 0.001 or more.");
    }
}
