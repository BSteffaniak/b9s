//! RFC 3339 timestamps and kubectl-style ages (`5s`, `3m`, `2d4h`, `95d`).

use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};

/// Why a timestamp failed to parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid RFC 3339 timestamp `{0}`")]
pub struct TimestampError(pub String);

/// A point in time: seconds and nanoseconds since the Unix epoch (UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp {
    seconds: i64,
    nanos: u32,
}

impl Timestamp {
    /// A timestamp from Unix seconds.
    #[must_use]
    pub const fn from_unix(seconds: i64) -> Self {
        Self { seconds, nanos: 0 }
    }

    /// The current time from the system clock.
    #[must_use]
    pub fn now() -> Self {
        Self::from(SystemTime::now())
    }

    /// Seconds since the Unix epoch.
    #[must_use]
    pub const fn unix_seconds(self) -> i64 {
        self.seconds
    }

    /// The sub-second part, in nanoseconds.
    #[must_use]
    pub const fn subsec_nanos(self) -> u32 {
        self.nanos
    }

    /// Parse `2024-01-02T03:04:05Z`, `2024-01-02T03:04:05.123456Z` or
    /// `2024-01-02T03:04:05+02:00` (a space or lowercase `t`/`z` is accepted too).
    ///
    /// # Errors
    ///
    /// * [`TimestampError`] if it is not RFC 3339
    pub fn parse(input: &str) -> Result<Self, TimestampError> {
        parse(input.trim()).ok_or_else(|| TimestampError(input.to_owned()))
    }

    /// Whole seconds from `self` to `now` (negative when `self` is in the future).
    #[must_use]
    pub const fn seconds_until(self, now: Self) -> i64 {
        now.seconds - self.seconds
    }

    /// The kubectl age of `self` at `now`.
    #[must_use]
    pub fn age_at(self, now: Self) -> String {
        format_age(self.seconds_until(now))
    }

    /// The kubectl age of `self` now.
    #[must_use]
    pub fn age(self) -> String {
        self.age_at(Self::now())
    }

    /// RFC 3339 in UTC with seconds precision (`2024-01-02T03:04:05Z`), as the API server
    /// writes timestamps and `kubectl rollout restart` writes `restartedAt`.
    #[must_use]
    pub fn to_rfc3339(self) -> String {
        self.to_string()
    }

    /// RFC 3339 in UTC with nanoseconds (`2024-01-02T03:04:05.123456789Z`), as container log
    /// timestamps are written.
    #[must_use]
    pub fn to_rfc3339_nanos(self) -> String {
        let seconds = self.to_string();
        let stem = seconds.strip_suffix('Z').unwrap_or(&seconds);
        format!("{stem}.{:09}Z", self.nanos)
    }

    /// Parse an RFC 3339 timestamp at the start of `line`, up to the first space, returning
    /// it and the rest after that space (as `kubectl logs --timestamps` lines are written).
    #[must_use]
    pub fn parse_prefix(line: &str) -> Option<(Self, &str)> {
        let (head, rest) = line.split_once(' ').unwrap_or((line, ""));
        parse(head).map(|ts| (ts, rest))
    }
}

/// The current time as RFC 3339 in UTC, seconds precision (`2024-01-02T03:04:05Z`).
#[must_use]
pub fn now_rfc3339() -> String {
    Timestamp::now().to_rfc3339()
}

impl From<SystemTime> for Timestamp {
    fn from(time: SystemTime) -> Self {
        match time.duration_since(UNIX_EPOCH) {
            Ok(d) => Self {
                seconds: i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                nanos: d.subsec_nanos(),
            },
            Err(e) => {
                let d = e.duration();
                let secs = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
                if d.subsec_nanos() == 0 {
                    Self::from_unix(-secs)
                } else {
                    Self {
                        seconds: -secs - 1,
                        nanos: 1_000_000_000 - d.subsec_nanos(),
                    }
                }
            }
        }
    }
}

impl fmt::Display for Timestamp {
    /// RFC 3339 in UTC, with seconds precision (`2024-01-02T03:04:05Z`), like the API server.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let days = self.seconds.div_euclid(86_400);
        let secs = self.seconds.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        write!(
            f,
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            secs / 3600,
            secs / 60 % 60,
            secs % 60
        )
    }
}

fn digits(s: &[u8]) -> Option<i64> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    s.iter().try_fold(0i64, |acc, &b| {
        acc.checked_mul(10)?.checked_add(i64::from(b - b'0'))
    })
}

fn parse(s: &str) -> Option<Timestamp> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    if !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    let year = digits(&b[0..4])?;
    let month = digits(&b[5..7])?;
    let day = digits(&b[8..10])?;
    let hour = digits(&b[11..13])?;
    let minute = digits(&b[14..16])?;
    let second = digits(&b[17..19])?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &b[19..];
    let mut nanos = 0u32;
    if let Some(frac) = rest.strip_prefix(b".") {
        let len = frac.iter().take_while(|c| c.is_ascii_digit()).count();
        if len == 0 {
            return None;
        }
        for (i, &c) in frac[..len].iter().enumerate().take(9) {
            nanos += u32::from(c - b'0') * 10u32.pow(8 - u32::try_from(i).ok()?);
        }
        rest = &frac[len..];
    }
    let offset = match rest {
        b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let hours = digits(&[*h1, *h2])?;
            let minutes = digits(&[*m1, *m2])?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = hours * 3600 + minutes * 60;
            if *sign == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    // A leap second (`:60`) folds into the next second, as Go's parser does.
    let seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset;
    Some(Timestamp { seconds, nanos })
}

const fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

const fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date for days since 1970-01-01.
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

/// An age as kubectl prints it (`HumanDuration` in apimachinery): `45s`, `3m10s`, `25m`,
/// `5h30m`, `20h`, `2d4h`, `95d`, `2y30d`, `9y`. Up to a second in the future is `0s`;
/// further is `<invalid>`.
#[must_use]
pub fn format_age(seconds: i64) -> String {
    if seconds < -1 {
        return "<invalid>".to_owned();
    }
    if seconds < 0 {
        return "0s".to_owned();
    }
    if seconds < 60 * 2 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 10 {
        let s = seconds % 60;
        return if s == 0 {
            format!("{minutes}m")
        } else {
            format!("{minutes}m{s}s")
        };
    }
    if minutes < 60 * 3 {
        return format!("{minutes}m");
    }
    let hours = seconds / 3600;
    if hours < 8 {
        let m = minutes % 60;
        return if m == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h{m}m")
        };
    }
    if hours < 48 {
        return format!("{hours}h");
    }
    let days = hours / 24;
    if hours < 24 * 8 {
        let h = hours % 24;
        return if h == 0 {
            format!("{days}d")
        } else {
            format!("{days}d{h}h")
        };
    }
    if hours < 24 * 365 * 2 {
        return format!("{days}d");
    }
    let years = days / 365;
    if hours < 24 * 365 * 8 {
        let d = days % 365;
        return if d == 0 {
            format!("{years}y")
        } else {
            format!("{years}y{d}d")
        };
    }
    format!("{years}y")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        Timestamp::parse(s).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn parses_rfc3339() {
        assert_eq!(ts("1970-01-01T00:00:00Z").unix_seconds(), 0);
        assert_eq!(ts("2024-01-02T03:04:05Z").unix_seconds(), 1_704_164_645);
        assert_eq!(ts("2024-02-29T00:00:00Z").unix_seconds(), 1_709_164_800);
        let frac = ts("2024-01-02T03:04:05.123456Z");
        assert_eq!(frac.unix_seconds(), 1_704_164_645);
        assert_eq!(frac.subsec_nanos(), 123_456_000);
        assert_eq!(
            ts("2024-01-02T05:04:05+02:00").unix_seconds(),
            1_704_164_645
        );
        assert_eq!(
            ts("2024-01-01T22:04:05-05:00").unix_seconds(),
            1_704_164_645
        );
        assert_eq!(ts("1969-12-31T23:59:59Z").unix_seconds(), -1);
    }

    #[test]
    fn rejects_bad_timestamps() {
        for bad in [
            "",
            "2024-01-02",
            "2024-01-02T03:04:05",
            "2024-13-02T03:04:05Z",
            "2023-02-29T03:04:05Z",
            "2024-01-02T24:04:05Z",
            "2024-01-02T03:04:05.Z",
            "2024-01-02T03:04:05+0200",
            "2024/01/02T03:04:05Z",
        ] {
            assert!(Timestamp::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn displays_utc() {
        assert_eq!(
            ts("2024-01-02T05:04:05+02:00").to_string(),
            "2024-01-02T03:04:05Z"
        );
        assert_eq!(Timestamp::from_unix(-1).to_string(), "1969-12-31T23:59:59Z");
        assert_eq!(
            ts("2000-02-29T12:00:00Z").to_string(),
            "2000-02-29T12:00:00Z"
        );
    }

    #[test]
    fn formats_rfc3339() {
        let t = ts("2024-01-02T03:04:05.000123456Z");
        assert_eq!(t.to_rfc3339(), "2024-01-02T03:04:05Z");
        assert_eq!(t.to_rfc3339_nanos(), "2024-01-02T03:04:05.000123456Z");
        let now = now_rfc3339();
        assert_eq!(now.len(), 20);
        assert!(Timestamp::parse(&now).is_ok());
        let (prefix, rest) = Timestamp::parse_prefix("2024-01-02T03:04:05.5Z hello world").unwrap();
        assert_eq!(prefix.unix_seconds(), 1_704_164_645);
        assert_eq!(prefix.subsec_nanos(), 500_000_000);
        assert_eq!(rest, "hello world");
        assert_eq!(
            Timestamp::parse_prefix("2024-01-02T03:04:05Z").unwrap().1,
            ""
        );
        assert!(Timestamp::parse_prefix("hello world").is_none());
    }

    #[test]
    fn ages_like_kubectl() {
        let cases = [
            (-5, "<invalid>"),
            (-1, "0s"),
            (0, "0s"),
            (5, "5s"),
            (119, "119s"),
            (120, "2m"),
            (180, "3m"),
            (190, "3m10s"),
            (600, "10m"),
            (179 * 60, "179m"),
            (3 * 3600, "3h"),
            (5 * 3600 + 30 * 60, "5h30m"),
            (20 * 3600, "20h"),
            (47 * 3600 + 59 * 60, "47h"),
            (2 * 86_400, "2d"),
            (2 * 86_400 + 4 * 3600, "2d4h"),
            (8 * 86_400, "8d"),
            (95 * 86_400 + 3600, "95d"),
            (730 * 86_400, "2y"),
            (760 * 86_400, "2y30d"),
            (9 * 365 * 86_400, "9y"),
        ];
        for (secs, want) in cases {
            assert_eq!(format_age(secs), want, "{secs}s");
        }
        let created = ts("2024-01-01T00:00:00Z");
        assert_eq!(created.age_at(ts("2024-01-03T04:00:00Z")), "2d4h");
    }
}
