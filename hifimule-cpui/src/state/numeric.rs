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
    /// What it is multiplied by to become a whole number of something smaller.
    pub scale: Option<f64>,
    /// The daemon keeps it in single precision.
    pub single: bool,
}

/// Any number from 0.
pub const AMOUNT: Rules = Rules {
    required: false,
    integer: false,
    min: 0.0,
    max: f64::INFINITY,
    decimals: None,
    scale: None,
    single: false,
};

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
        return Some(limit("numeric.minimum", "min", rules.min));
    }
    if number > rules.max {
        return Some(limit("numeric.maximum", "max", rules.max));
    }
    let single = number as f32;
    if rules.single && !single.is_finite() {
        return Some(text.get("numeric.finite"));
    }
    let scaled = (number * rules.scale.unwrap_or(1.0)).round();
    let lost = rules.scale.is_some() && (scaled > SAFE || scaled == 0.0 && number > 0.0);
    let vanished = rules.single && single == 0.0 && number != 0.0;
    (lost || vanished).then(|| text.get("numeric.converted"))
}

/// What is wrong with a list of months, if anything.
pub fn months_error(typed: &str, text: &Strings) -> Option<String> {
    let month = Rules {
        required: true,
        integer: true,
        min: 1.0,
        max: 12.0,
        ..AMOUNT
    };
    let wrong = |typed: &str| error(typed, month, text).is_some();
    let wrong = !typed.trim().is_empty() && typed.split(',').any(wrong);
    wrong.then(|| text.get("numeric.months"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: Rules = Rules {
        required: true,
        integer: true,
        min: 1.0,
        max: 32.0,
        ..AMOUNT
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

    #[test]
    fn conversions_neither_overflow_nor_vanish() {
        for scale in [3600.0, 1_073_741_824.0] {
            let rules = Rules {
                scale: Some(scale),
                ..AMOUNT
            };
            for typed in ["9007199254740991", "0.0000000000001", "1e-999"] {
                let said = said(typed, rules).unwrap_or_default();
                assert!(said.contains("converts to a positive"), "{typed}: {said}");
            }
            for typed in ["0", "", "0.1234567"] {
                assert_eq!(said(typed, rules), None, "{typed}");
            }
        }
        let weight = Rules {
            single: true,
            ..AMOUNT
        };
        assert!(
            said("3.5e38", weight)
                .unwrap()
                .starts_with("Enter a finite")
        );
        assert!(said("1e-50", weight).unwrap().contains("converts to"));
        assert_eq!(said("0.1234567", weight), None);
        assert!(said("-1", weight).unwrap().starts_with("Enter 0 or more"));
    }

    #[test]
    fn months_are_a_list_without_gaps() {
        let said = |typed| months_error(typed, &Strings::ENGLISH);
        for typed in ["0", "13", "1,foo", "1,,2", "1,", "1.5", "Infinity"] {
            assert!(said(typed).is_some(), "{typed}");
        }
        for typed in ["", "12, 1", "3,3"] {
            assert_eq!(said(typed), None, "{typed}");
        }
    }
}
