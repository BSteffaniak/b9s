//! Resource quantities (`250m`, `1.5Gi`, `2e3`), parsed exactly.
//!
//! A [`Quantity`] holds the value in nano-units as an `i128`, which is exact for every
//! suffix from `n` to `Ei`. Like the API server, values finer than a nano-unit round up.

use std::{fmt, str::FromStr};

const NANOS: i128 = 1_000_000_000;

/// Why a quantity failed to parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QuantityError {
    /// Empty input.
    #[error("empty quantity")]
    Empty,
    /// No digits in the number part.
    #[error("quantity `{0}` has no number")]
    NoNumber(String),
    /// An unknown suffix.
    #[error("quantity `{0}` has an unknown suffix")]
    UnknownSuffix(String),
    /// Too large to represent.
    #[error("quantity `{0}` is out of range")]
    OutOfRange(String),
}

/// A quantity, in nano-units of whatever it measures (cores for CPU, bytes for memory).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Quantity {
    nanos: i128,
}

impl Quantity {
    /// Zero.
    pub const ZERO: Self = Self { nanos: 0 };

    /// A quantity of `nanos` nano-units.
    #[must_use]
    pub const fn from_nanos(nanos: i128) -> Self {
        Self { nanos }
    }

    /// A quantity of `millis` milli-units (millicores).
    #[must_use]
    pub const fn from_millis(millis: i128) -> Self {
        Self {
            nanos: millis * 1_000_000,
        }
    }

    /// A quantity of whole units (bytes).
    #[must_use]
    pub const fn from_units(units: i128) -> Self {
        Self {
            nanos: units * NANOS,
        }
    }

    /// Parse a Kubernetes quantity string.
    ///
    /// # Errors
    ///
    /// * [`QuantityError`] if it is empty, has no number, has an unknown suffix or overflows
    pub fn parse(input: &str) -> Result<Self, QuantityError> {
        let s = input.trim();
        if s.is_empty() {
            return Err(QuantityError::Empty);
        }
        let out_of_range = || QuantityError::OutOfRange(input.to_owned());
        let bytes = s.as_bytes();
        let mut i = 0;
        let negative = match bytes[0] {
            b'-' => {
                i += 1;
                true
            }
            b'+' => {
                i += 1;
                false
            }
            _ => false,
        };
        let mut mantissa: i128 = 0;
        let mut frac_digits: i32 = 0;
        let mut digits = 0;
        let mut seen_dot = false;
        while i < bytes.len() {
            match bytes[i] {
                d @ b'0'..=b'9' => {
                    mantissa = mantissa
                        .checked_mul(10)
                        .and_then(|m| m.checked_add(i128::from(d - b'0')))
                        .ok_or_else(out_of_range)?;
                    digits += 1;
                    if seen_dot {
                        frac_digits += 1;
                    }
                }
                b'.' if !seen_dot => seen_dot = true,
                _ => break,
            }
            i += 1;
        }
        if digits == 0 {
            return Err(QuantityError::NoNumber(input.to_owned()));
        }
        let (exp10, binary) =
            parse_suffix(&s[i..]).ok_or_else(|| QuantityError::UnknownSuffix(input.to_owned()))?;

        let mut value = mantissa;
        for _ in 0..binary {
            value = value.checked_mul(1024).ok_or_else(out_of_range)?;
        }
        let power = 9 + exp10 - frac_digits;
        if power >= 0 {
            let factor = 10_i128
                .checked_pow(u32::try_from(power).map_err(|_| out_of_range())?)
                .ok_or_else(out_of_range)?;
            value = value.checked_mul(factor).ok_or_else(out_of_range)?;
        } else {
            let divisor = u32::try_from(-power)
                .ok()
                .and_then(|p| 10_i128.checked_pow(p));
            value = divisor.map_or_else(
                || i128::from(value != 0),
                |d| value / d + i128::from(value % d != 0),
            );
        }
        Ok(Self {
            nanos: if negative { -value } else { value },
        })
    }

    /// The value in nano-units.
    #[must_use]
    pub const fn nanos(self) -> i128 {
        self.nanos
    }

    /// The value in milli-units (millicores), rounded up.
    #[must_use]
    pub const fn millis(self) -> i128 {
        ceil_div(self.nanos, 1_000_000)
    }

    /// The value in whole units (bytes, cores), rounded up.
    #[must_use]
    pub const fn units(self) -> i128 {
        ceil_div(self.nanos, NANOS)
    }

    /// The value in units as a float, for ratios and percentages.
    #[must_use]
    // Precision loss is fine for display.
    #[allow(clippy::cast_precision_loss)]
    pub const fn as_f64(self) -> f64 {
        self.nanos as f64 / 1e9
    }
}

const fn ceil_div(value: i128, divisor: i128) -> i128 {
    let q = value / divisor;
    if value % divisor > 0 { q + 1 } else { q }
}

/// The suffix as (power of ten, power of 1024).
fn parse_suffix(suffix: &str) -> Option<(i32, u32)> {
    let known = match suffix {
        "" => Some((0, 0)),
        "n" => Some((-9, 0)),
        "u" => Some((-6, 0)),
        "m" => Some((-3, 0)),
        "k" => Some((3, 0)),
        "M" => Some((6, 0)),
        "G" => Some((9, 0)),
        "T" => Some((12, 0)),
        "P" => Some((15, 0)),
        "E" => Some((18, 0)),
        "Ki" => Some((0, 1)),
        "Mi" => Some((0, 2)),
        "Gi" => Some((0, 3)),
        "Ti" => Some((0, 4)),
        "Pi" => Some((0, 5)),
        "Ei" => Some((0, 6)),
        _ => None,
    };
    if known.is_some() {
        return known;
    }
    let exponent = suffix
        .strip_prefix('e')
        .or_else(|| suffix.strip_prefix('E'))?;
    let digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((exponent.parse().ok()?, 0))
}

impl FromStr for Quantity {
    type Err = QuantityError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Quantity {
    /// A compact canonical form: whole units when exact, else millis, else nanos.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.nanos % NANOS == 0 {
            write!(f, "{}", self.nanos / NANOS)
        } else if self.nanos % 1_000_000 == 0 {
            write!(f, "{}m", self.nanos / 1_000_000)
        } else {
            write!(f, "{}n", self.nanos)
        }
    }
}

/// CPU as kubectl top prints it: `250m`.
#[must_use]
pub fn format_millicores(quantity: Quantity) -> String {
    format!("{}m", quantity.millis())
}

/// Memory as kubectl top prints it: whole `Mi` (`128Mi`), or `Ki` below 1Mi.
#[must_use]
pub fn format_mebibytes(quantity: Quantity) -> String {
    let bytes = quantity.units();
    if bytes.abs() < 1024 * 1024 {
        format!("{}Ki", ceil_div(bytes, 1024))
    } else {
        format!("{}Mi", bytes / (1024 * 1024))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> Quantity {
        Quantity::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn cpu() {
        assert_eq!(q("250m").millis(), 250);
        assert_eq!(q("1").millis(), 1000);
        assert_eq!(q("1.5").millis(), 1500);
        assert_eq!(q("0.1").millis(), 100);
        assert_eq!(q("100000n").millis(), 1);
        assert_eq!(q("1500000n").millis(), 2);
        assert_eq!(q("500u").millis(), 1);
        assert_eq!(q("2").units(), 2);
    }

    #[test]
    fn memory() {
        assert_eq!(q("128Mi").units(), 128 * 1024 * 1024);
        assert_eq!(q("1Gi").units(), 1 << 30);
        assert_eq!(q("1.5Gi").units(), 3 << 29);
        assert_eq!(q("512Ki").units(), 512 * 1024);
        assert_eq!(q("1k").units(), 1000);
        assert_eq!(q("1M").units(), 1_000_000);
        assert_eq!(q("2G").units(), 2_000_000_000);
        assert_eq!(q("1Ei").units(), 1 << 60);
        assert_eq!(q("1E").units(), 1_000_000_000_000_000_000);
        assert_eq!(q("129e6").units(), 129_000_000);
        assert_eq!(q("1.5e3").units(), 1500);
        assert_eq!(q("12E+2").units(), 1200);
        assert_eq!(q("5e-3").millis(), 5);
        assert_eq!(q("1000m").units(), 1);
        assert_eq!(q("1m").units(), 1, "fractions of a byte round up");
    }

    #[test]
    fn signs_and_display() {
        assert_eq!(q("-1").millis(), -1000);
        assert_eq!(q("+2").units(), 2);
        assert_eq!(q(" 3 ").units(), 3);
        assert_eq!(q("250m").to_string(), "250m");
        assert_eq!(q("2").to_string(), "2");
        assert_eq!(q("1Ki").to_string(), "1024");
        assert_eq!(format_millicores(q("0.25")), "250m");
        assert_eq!(format_mebibytes(q("128Mi")), "128Mi");
        assert_eq!(format_mebibytes(q("512Ki")), "512Ki");
        assert!(q("1Gi") > q("1G"));
    }

    #[test]
    fn errors() {
        assert_eq!(Quantity::parse(""), Err(QuantityError::Empty));
        assert!(matches!(
            Quantity::parse("Mi"),
            Err(QuantityError::NoNumber(_))
        ));
        assert!(matches!(
            Quantity::parse("1Xi"),
            Err(QuantityError::UnknownSuffix(_))
        ));
        assert!(matches!(
            Quantity::parse("1e"),
            Err(QuantityError::UnknownSuffix(_))
        ));
        assert!(matches!(
            Quantity::parse("1.2.3"),
            Err(QuantityError::UnknownSuffix(_))
        ));
        assert!(matches!(
            Quantity::parse("1e99"),
            Err(QuantityError::OutOfRange(_))
        ));
    }
}
