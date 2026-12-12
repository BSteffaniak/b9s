//! YAML 1.2 core schema resolution of plain scalars.

use serde_json::{Number, Value};

/// Whether `s` is one of the core schema's null spellings.
pub fn is_null(s: &str) -> bool {
    matches!(s, "" | "~" | "null" | "Null" | "NULL")
}

/// The core schema boolean `s` spells, if any.
pub fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

/// The core schema integer `s` spells, if any.
///
/// Decimal integers that fit neither `i64` nor `u64` become `f64`; hex and
/// octal integers that overflow `u64` keep their text as a string.
pub fn parse_int(s: &str) -> Option<Value> {
    if let Some(hex) = s.strip_prefix("0x") {
        return parse_radix(hex, 16, s);
    }
    if let Some(oct) = s.strip_prefix("0o") {
        return parse_radix(oct, 8, s);
    }
    let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Ok(i) = s.parse::<i64>() {
        return Some(Value::from(i));
    }
    if !s.starts_with('-')
        && let Ok(u) = digits.parse::<u64>()
    {
        return Some(Value::from(u));
    }
    Some(finite_or_text(s))
}

fn parse_radix(digits: &str, radix: u32, original: &str) -> Option<Value> {
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    Some(
        u64::from_str_radix(digits, radix)
            .map_or_else(|_| Value::String(original.to_owned()), Value::from),
    )
}

/// The core schema float `s` spells, if any.
///
/// JSON cannot hold infinities or NaN, so `.inf`/`.nan` spellings (and
/// literals that overflow `f64`) resolve to their text as a string.
pub fn parse_float(s: &str) -> Option<Value> {
    let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") || matches!(s, ".nan" | ".NaN" | ".NAN") {
        return Some(Value::String(s.to_owned()));
    }
    if !is_float_syntax(unsigned) {
        return None;
    }
    Some(finite_or_text(s))
}

fn finite_or_text(s: &str) -> Value {
    s.parse::<f64>()
        .ok()
        .and_then(Number::from_f64)
        .map_or_else(|| Value::String(s.to_owned()), Value::Number)
}

/// `(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?`
fn is_float_syntax(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let int_digits = digits(&mut i);
    let frac_digits = if i < b.len() && b[i] == b'.' {
        i += 1;
        digits(&mut i)
    } else {
        0
    };
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// Resolves an untagged plain scalar under the core schema.
pub fn resolve_plain(s: &str) -> Value {
    if is_null(s) {
        return Value::Null;
    }
    if let Some(b) = parse_bool(s) {
        return Value::Bool(b);
    }
    parse_int(s)
        .or_else(|| parse_float(s))
        .unwrap_or_else(|| Value::String(s.to_owned()))
}

/// Whether a plain `s` would be read as something other than the string `s`
/// (including `.inf`/`.nan`, which other YAML readers treat as floats).
pub fn plain_is_non_string(s: &str) -> bool {
    is_null(s) || parse_bool(s).is_some() || parse_int(s).is_some() || parse_float(s).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_core_schema() {
        assert_eq!(resolve_plain("~"), Value::Null);
        assert_eq!(resolve_plain("NULL"), Value::Null);
        assert_eq!(resolve_plain("True"), json!(true));
        assert_eq!(resolve_plain("yes"), json!("yes"));
        assert_eq!(resolve_plain("42"), json!(42));
        assert_eq!(resolve_plain("+42"), json!(42));
        assert_eq!(resolve_plain("-17"), json!(-17));
        assert_eq!(resolve_plain("0x1F"), json!(31));
        assert_eq!(resolve_plain("0o17"), json!(15));
        assert_eq!(resolve_plain("0X1F"), json!("0X1F"));
        assert_eq!(resolve_plain("1.5"), json!(1.5));
        assert_eq!(resolve_plain(".5"), json!(0.5));
        assert_eq!(resolve_plain("1."), json!(1.0));
        assert_eq!(resolve_plain("1e3"), json!(1000.0));
        assert_eq!(resolve_plain("-2.5E-1"), json!(-0.25));
        assert_eq!(resolve_plain(".inf"), json!(".inf"));
        assert_eq!(resolve_plain("-.Inf"), json!("-.Inf"));
        assert_eq!(resolve_plain(".NaN"), json!(".NaN"));
        assert_eq!(resolve_plain("1e999"), json!("1e999"));
        assert_eq!(resolve_plain("1.2.3"), json!("1.2.3"));
        assert_eq!(resolve_plain("e3"), json!("e3"));
        assert_eq!(resolve_plain("."), json!("."));
    }

    #[test]
    fn resolves_large_integers() {
        assert_eq!(resolve_plain("18446744073709551615"), json!(u64::MAX));
        assert_eq!(resolve_plain("-9223372036854775808"), json!(i64::MIN));
        assert_eq!(
            resolve_plain("123456789012345678901234567890"),
            json!(1.234_567_890_123_456_8e29)
        );
        assert_eq!(
            resolve_plain("0xFFFFFFFFFFFFFFFFFF"),
            json!("0xFFFFFFFFFFFFFFFFFF")
        );
    }
}
