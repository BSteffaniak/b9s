//! Log levels and the exact spellings each format uses for them.

/// How severe a line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// The finest detail.
    Trace,
    /// Diagnostics.
    Debug,
    /// Normal operation.
    Info,
    /// Something unexpected that was handled.
    Warn,
    /// Something failed.
    Error,
    /// The program cannot go on.
    Fatal,
}

/// Every spelling a level is known by (compared ignoring ASCII case).
///
/// From zap, logrus, zerolog, slog, Python's `levelname`, Serilog, `OpenTelemetry`,
/// syslog and Google Cloud's `severity`, Java's `java.util.logging`.
const NAMES: &[(&str, Level)] = &[
    ("trace", Level::Trace),
    ("trc", Level::Trace),
    ("verbose", Level::Trace),
    ("vrb", Level::Trace),
    ("finest", Level::Trace),
    ("finer", Level::Trace),
    ("debug", Level::Debug),
    ("dbg", Level::Debug),
    ("fine", Level::Debug),
    ("config", Level::Debug),
    ("info", Level::Info),
    ("inf", Level::Info),
    ("information", Level::Info),
    ("informational", Level::Info),
    ("notice", Level::Info),
    ("warn", Level::Warn),
    ("wrn", Level::Warn),
    ("warning", Level::Warn),
    ("error", Level::Error),
    ("err", Level::Error),
    ("eror", Level::Error),
    ("severe", Level::Error),
    ("dpanic", Level::Error),
    ("fatal", Level::Fatal),
    ("ftl", Level::Fatal),
    ("crit", Level::Fatal),
    ("critical", Level::Fatal),
    ("panic", Level::Fatal),
    ("emerg", Level::Fatal),
    ("emergency", Level::Fatal),
    ("alert", Level::Fatal),
];

impl Level {
    /// Every level, least severe first.
    pub const ALL: [Self; 6] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warn,
        Self::Error,
        Self::Fatal,
    ];

    /// The gutter's three letters (`ERR`).
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Trace => "TRC",
            Self::Debug => "DBG",
            Self::Info => "INF",
            Self::Warn => "WRN",
            Self::Error => "ERR",
            Self::Fatal => "FTL",
        }
    }

    /// Its name in queries and configuration (`warn`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Fatal => "fatal",
        }
    }

    /// One bit per level, for sets.
    #[must_use]
    pub const fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// Whether it is a warning or worse.
    #[must_use]
    pub const fn is_problem(self) -> bool {
        matches!(self, Self::Warn | Self::Error | Self::Fatal)
    }

    /// The level a value names, ignoring ASCII case and surrounding space
    /// (`WARNING`, `err`, `crit`). `OpenTelemetry`'s numbered names
    /// (`INFO2`, `ERROR4`) count as their level. Anything else is `None`:
    /// levels are never guessed.
    #[must_use]
    pub fn from_name(value: &str) -> Option<Self> {
        let value = value.trim();
        if let Some(level) = NAMES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(value))
            .map(|(_, level)| *level)
        {
            return Some(level);
        }
        let base = value.strip_suffix(['2', '3', '4'])?;
        Self::ALL
            .into_iter()
            .find(|l| l.name().eq_ignore_ascii_case(base))
    }

    /// An `OpenTelemetry` `severityNumber`: 1–4 trace, 5–8 debug, 9–12
    /// info, 13–16 warn, 17–20 error, 21–24 fatal.
    #[must_use]
    pub const fn from_otel(number: i64) -> Option<Self> {
        Some(match number {
            1..=4 => Self::Trace,
            5..=8 => Self::Debug,
            9..=12 => Self::Info,
            13..=16 => Self::Warn,
            17..=20 => Self::Error,
            21..=24 => Self::Fatal,
            _ => return None,
        })
    }

    /// A bunyan or pino numeric `level`: 10 trace, 20 debug, 30 info,
    /// 40 warn, 50 error, 60 fatal.
    #[must_use]
    pub const fn from_bunyan(number: i64) -> Option<Self> {
        Some(match number {
            10 => Self::Trace,
            20 => Self::Debug,
            30 => Self::Info,
            40 => Self::Warn,
            50 => Self::Error,
            60 => Self::Fatal,
            _ => return None,
        })
    }
}

/// A set of levels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct LevelSet(u8);

impl LevelSet {
    /// No level.
    pub const EMPTY: Self = Self(0);

    /// `level` and every more severe one.
    #[must_use]
    pub fn at_least(level: Level) -> Self {
        Self(
            Level::ALL
                .into_iter()
                .filter(|l| *l >= level)
                .fold(0, |bits, l| bits | l.bit()),
        )
    }

    /// The levels `keep` accepts.
    #[must_use]
    pub fn of(keep: impl Fn(Level) -> bool) -> Self {
        Self(
            Level::ALL
                .into_iter()
                .filter(|l| keep(*l))
                .fold(0, |bits, l| bits | l.bit()),
        )
    }

    /// With `level` added.
    #[must_use]
    pub const fn with(self, level: Level) -> Self {
        Self(self.0 | level.bit())
    }

    /// Whether it holds `level`.
    #[must_use]
    pub const fn contains(self, level: Level) -> bool {
        self.0 & level.bit() != 0
    }

    /// Whether it holds none.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_exactly_and_ignore_case() {
        for (text, level) in [
            ("WARN", Level::Warn),
            ("warning", Level::Warn),
            ("Err", Level::Error),
            ("ERROR", Level::Error),
            ("crit", Level::Fatal),
            ("CRITICAL", Level::Fatal),
            ("panic", Level::Fatal),
            ("emerg", Level::Fatal),
            ("alert", Level::Fatal),
            ("notice", Level::Info),
            ("Information", Level::Info),
            ("Verbose", Level::Trace),
            ("dbg", Level::Debug),
            (" info ", Level::Info),
            ("INFO2", Level::Info),
            ("ERROR4", Level::Error),
            ("severe", Level::Error),
        ] {
            assert_eq!(Level::from_name(text), Some(level), "{text}");
        }
        for text in ["", "e", "w", "default", "ok", "INFO5", "warnings", "i"] {
            assert_eq!(Level::from_name(text), None, "{text}");
        }
    }

    #[test]
    fn otel_and_bunyan_numbers() {
        let otel: Vec<_> = [1, 4, 5, 8, 9, 12, 13, 16, 17, 20, 21, 24]
            .into_iter()
            .map(|n| Level::from_otel(n).unwrap())
            .collect();
        assert_eq!(
            otel,
            [
                Level::Trace,
                Level::Trace,
                Level::Debug,
                Level::Debug,
                Level::Info,
                Level::Info,
                Level::Warn,
                Level::Warn,
                Level::Error,
                Level::Error,
                Level::Fatal,
                Level::Fatal
            ]
        );
        assert_eq!(Level::from_otel(0), None);
        assert_eq!(Level::from_otel(25), None);
        assert_eq!(Level::from_bunyan(10), Some(Level::Trace));
        assert_eq!(Level::from_bunyan(30), Some(Level::Info));
        assert_eq!(Level::from_bunyan(40), Some(Level::Warn));
        assert_eq!(Level::from_bunyan(50), Some(Level::Error));
        assert_eq!(Level::from_bunyan(60), Some(Level::Fatal));
        assert_eq!(Level::from_bunyan(35), None);
    }

    #[test]
    fn sets() {
        let warn_up = LevelSet::at_least(Level::Warn);
        assert!(warn_up.contains(Level::Fatal) && warn_up.contains(Level::Warn));
        assert!(!warn_up.contains(Level::Info));
        let exact = LevelSet::EMPTY.with(Level::Error).with(Level::Fatal);
        assert!(exact.contains(Level::Error) && !exact.contains(Level::Warn));
        assert!(LevelSet::EMPTY.is_empty());
    }
}
