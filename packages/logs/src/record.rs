//! A log line read once, when it arrives: its level, the format it came
//! in, its embedded time, its message and its fields.
//!
//! Only formats that can be recognized exactly are read (see [`Detector`]);
//! a line in none of them is plain text with no level.

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Value;
use switchy_regex::Regex;

use crate::level::Level;

/// The format a line was read as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// A JSON object.
    Json,
    /// `key=value` pairs.
    Logfmt,
    /// klog/glog (every Kubernetes component).
    Klog,
    /// A configured pattern.
    Regex,
}

impl Format {
    /// Whether it is shown compactly (`[time] LEVEL message key=value`)
    /// rather than as written.
    #[must_use]
    pub const fn is_structured(self) -> bool {
        matches!(self, Self::Json | Self::Logfmt)
    }

    /// Its name (`json`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Logfmt => "logfmt",
            Self::Klog => "klog",
            Self::Regex => "regex",
        }
    }
}

/// One field of a structured line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Its key.
    pub key: String,
    /// Its value as text (strings without quotes; objects and arrays as
    /// compact JSON).
    pub value: String,
    /// An object or array, kept to be shown pretty-printed.
    pub json: Option<Box<Value>>,
}

impl Field {
    fn text(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            json: None,
        }
    }
}

/// What a line says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    /// Its level, when its format states one exactly.
    pub level: Option<Level>,
    /// The format it was read as (`None`: plain text).
    pub format: Option<Format>,
    /// The time written in the line (as written).
    pub time: Option<String>,
    /// Its message (`None`: the whole line).
    pub message: Option<String>,
    /// Its other fields, in the order written.
    pub fields: Vec<Field>,
}

impl Record {
    /// A plain line: no format, no level.
    #[must_use]
    pub const fn plain() -> Self {
        Self {
            level: None,
            format: None,
            time: None,
            message: None,
            fields: Vec::new(),
        }
    }

    /// The field `key`.
    #[must_use]
    pub fn field(&self, key: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.key == key)
    }
}

/// How a container's lines are read.
#[derive(Debug, Clone)]
pub enum Mode {
    /// JSON, klog, then logfmt with a level key.
    Auto,
    /// JSON only.
    Json,
    /// logfmt only.
    Logfmt,
    /// klog only.
    Klog,
    /// A pattern with named groups.
    Regex(Regex),
    /// Nothing is read.
    None,
}

/// Reads lines in one container's formats.
#[derive(Debug, Clone)]
pub struct Detector {
    /// How.
    pub mode: Mode,
    /// Extra level spellings (compared ignoring case), checked before the
    /// standard ones.
    pub levels: Vec<(String, Level)>,
}

impl Default for Detector {
    fn default() -> Self {
        Self::auto()
    }
}

/// The keys a JSON level may have, in the order they are looked for.
const LEVEL_KEYS: &[&str] = &[
    "level",
    "lvl",
    "severity",
    "log.level",
    "severityText",
    "severity_text",
    "@l",
    "levelname",
];
/// The keys a JSON message may have.
const MESSAGE_KEYS: &[&str] = &["msg", "message", "@m", "@mt", "body"];
/// The keys a time may have.
const TIME_KEYS: &[&str] = &["time", "ts", "timestamp", "@timestamp", "@t"];

impl Detector {
    /// Detection without a rule.
    #[must_use]
    pub const fn auto() -> Self {
        Self {
            mode: Mode::Auto,
            levels: Vec::new(),
        }
    }

    /// The level `value` names (the extra spellings first).
    #[must_use]
    pub fn level(&self, value: &str) -> Option<Level> {
        let trimmed = value.trim();
        self.levels
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(trimmed))
            .map(|(_, l)| *l)
            .or_else(|| Level::from_name(trimmed))
    }

    /// Read `line` (without escape sequences).
    #[must_use]
    pub fn parse(&self, line: &str) -> Record {
        let parsed = match &self.mode {
            Mode::Auto => self
                .json(line)
                .or_else(|| klog(line))
                .or_else(|| self.logfmt(line, true)),
            Mode::Json => self.json(line),
            Mode::Logfmt => self.logfmt(line, false),
            Mode::Klog => klog(line),
            Mode::Regex(regex) => self.regex(regex, line),
            Mode::None => None,
        };
        parsed.unwrap_or_else(Record::plain)
    }

    /// A JSON object line.
    fn json(&self, line: &str) -> Option<Record> {
        let trimmed = line.trim();
        if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
            return None;
        }
        let Ordered(mut entries) = serde_json::from_str(trimmed).ok()?;
        let mut record = Record {
            format: Some(Format::Json),
            ..Record::plain()
        };
        record.level = self.json_level(&mut entries);
        if let Some(i) = MESSAGE_KEYS.iter().find_map(|k| {
            entries
                .iter()
                .position(|(key, v)| key == k && v.is_string())
        }) {
            let (_, value) = entries.remove(i);
            record.message = value.as_str().map(str::to_owned);
        }
        if let Some(i) = TIME_KEYS.iter().find_map(|k| {
            entries
                .iter()
                .position(|(key, v)| key == k && (v.is_string() || v.is_number()))
        }) {
            let (_, value) = entries.remove(i);
            record.time = Some(scalar(&value));
        }
        record.fields = entries
            .into_iter()
            .map(|(key, value)| match value {
                Value::Object(_) | Value::Array(_) => Field {
                    key,
                    value: value.to_string(),
                    json: Some(Box::new(value)),
                },
                other => Field::text(key, scalar(&other)),
            })
            .collect();
        Some(record)
    }

    /// The level of a JSON object, taking its key out of `entries` when it
    /// names a level.
    fn json_level(&self, entries: &mut Vec<(String, Value)>) -> Option<Level> {
        for key in LEVEL_KEYS {
            let Some(i) = entries.iter().position(|(k, _)| k == key) else {
                continue;
            };
            let level = match &entries[i].1 {
                Value::String(s) => self.level(s),
                Value::Number(n) if *key == "level" => n.as_i64().and_then(Level::from_bunyan),
                _ => None,
            };
            if level.is_some() {
                entries.remove(i);
                return level;
            }
        }
        // ECS nested: {"log": {"level": "info", ...}}.
        if let Some(i) = entries.iter().position(|(k, _)| k == "log")
            && let Value::Object(log) = &mut entries[i].1
            && let Some(level) = log
                .get("level")
                .and_then(Value::as_str)
                .and_then(|s| self.level(s))
        {
            log.remove("level");
            if log.is_empty() {
                entries.remove(i);
            }
            return Some(level);
        }
        for key in ["severityNumber", "severity_number"] {
            if let Some(i) = entries.iter().position(|(k, _)| k == key)
                && let Some(level) = entries[i].1.as_i64().and_then(Level::from_otel)
            {
                entries.remove(i);
                return Some(level);
            }
        }
        None
    }

    /// A logfmt line; in auto mode it needs a `level` or `lvl` key.
    fn logfmt(&self, line: &str, needs_level: bool) -> Option<Record> {
        let pairs = logfmt_pairs(line)?;
        let level_at = pairs.iter().position(|(k, _)| k == "level" || k == "lvl");
        if needs_level && level_at.is_none() {
            return None;
        }
        let mut record = Record {
            format: Some(Format::Logfmt),
            ..Record::plain()
        };
        let mut fields = Vec::with_capacity(pairs.len());
        for (i, (key, value)) in pairs.into_iter().enumerate() {
            if Some(i) == level_at
                && let Some(level) = self.level(&value)
            {
                record.level = Some(level);
                continue;
            }
            if record.message.is_none() && (key == "msg" || key == "message") {
                record.message = Some(value);
                continue;
            }
            if record.time.is_none() && TIME_KEYS.contains(&key.as_str()) {
                record.time = Some(value);
                continue;
            }
            fields.push(Field::text(key, value));
        }
        record.fields = fields;
        Some(record)
    }

    /// A line the configured pattern matches.
    fn regex(&self, regex: &Regex, line: &str) -> Option<Record> {
        let captures = regex.captures(line)?;
        let mut record = Record {
            format: Some(Format::Regex),
            ..Record::plain()
        };
        for name in regex.capture_names().flatten() {
            let Some(m) = captures.name(name) else {
                continue;
            };
            let text = m.as_str();
            match name {
                "level" => record.level = self.level(text),
                "time" => record.time = Some(text.to_owned()),
                "msg" => record.message = Some(text.to_owned()),
                _ => record.fields.push(Field::text(name, text)),
            }
        }
        Some(record)
    }
}

/// A klog/glog line: `Lmmdd hh:mm:ss.uuuuuu threadid file:line] msg`.
fn klog(line: &str) -> Option<Record> {
    let header = klog_header(line)?;
    let level = match line.as_bytes()[0] {
        b'I' => Level::Info,
        b'W' => Level::Warn,
        b'E' => Level::Error,
        _ => Level::Fatal,
    };
    let rest = &line[header.end..];
    let mut record = Record {
        level: Some(level),
        format: Some(Format::Klog),
        time: Some(line[1..21].to_owned()),
        message: Some(rest.to_owned()),
        fields: vec![Field::text("source", &line[header.source])],
    };
    // Structured klog: "message" key="value" key2=value.
    if let Some((message, after)) = quoted(rest)
        && let Some(pairs) = logfmt_pairs(after.trim_start())
    {
        record.message = Some(message);
        record
            .fields
            .extend(pairs.into_iter().map(|(k, v)| Field::text(k, v)));
    }
    Some(record)
}

/// A scalar JSON value as text (strings unquoted).
fn scalar(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A JSON object's entries in the order written.
struct Ordered(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Ordered;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::with_capacity(map.size_hint().unwrap_or(8));
                while let Some(entry) = map.next_entry::<String, Value>()? {
                    out.push(entry);
                }
                Ok(Ordered(out))
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

/// A quoted string at the start of `text` (`\"` and `\\` escapes), and
/// what follows it.
fn quoted(text: &str) -> Option<(String, &str)> {
    let rest = text.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &rest[i + 1..])),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// `key=value` pairs separated by spaces, when the whole of `line` is
/// nothing else (values bare or quoted; a key needs `=`).
#[must_use]
pub fn logfmt_pairs(line: &str) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut rest = line.trim();
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let eq = rest.find('=')?;
        let key = &rest[..eq];
        if key.is_empty() || key.contains([' ', '"', '\t']) {
            return None;
        }
        let after = &rest[eq + 1..];
        let (value, next) = if after.starts_with('"') {
            let (value, next) = quoted(after)?;
            if !(next.is_empty() || next.starts_with([' ', '\t'])) {
                return None;
            }
            (value, next)
        } else {
            let end = after.find([' ', '\t']).unwrap_or(after.len());
            let value = &after[..end];
            if value.contains('"') {
                return None;
            }
            (value.to_owned(), &after[end..])
        };
        out.push((key.to_owned(), value));
        rest = next.trim_start();
    }
    Some(out)
}

/// Where a klog header ends, and its `file:line`.
struct KlogHeader {
    end: usize,
    source: std::ops::Range<usize>,
}

/// The exact klog header: `^[IWEF]\d{4} \d{2}:\d{2}:\d{2}\.\d{6}\s+\d+ \S+:\d+\] `.
fn klog_header(line: &str) -> Option<KlogHeader> {
    let b = line.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        b.get(range.clone())
            .is_some_and(|s| s.len() == range.len() && s.iter().all(u8::is_ascii_digit))
    };
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(matches!(b.first(), Some(b'I' | b'W' | b'E' | b'F'))
        && digits(1..5)
        && at(5, b' ')
        && digits(6..8)
        && at(8, b':')
        && digits(9..11)
        && at(11, b':')
        && digits(12..14)
        && at(14, b'.')
        && digits(15..21))
    {
        return None;
    }
    let mut i = 21;
    let spaces = b[i..]
        .iter()
        .take_while(|c| c.is_ascii_whitespace())
        .count();
    if spaces == 0 {
        return None;
    }
    i += spaces;
    let thread = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    if thread == 0 || !at(i + thread, b' ') {
        return None;
    }
    i += thread + 1;
    let token = b[i..]
        .iter()
        .take_while(|c| !c.is_ascii_whitespace())
        .count();
    let source = &b[i..i + token];
    // The token is `\S+:\d+]` and a space follows.
    let inner = source.strip_suffix(b"]")?;
    let colon = inner.iter().rposition(|c| *c == b':')?;
    let line_no = &inner[colon + 1..];
    if colon == 0 || line_no.is_empty() || !line_no.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if !at(i + token, b' ') {
        return None;
    }
    Some(KlogHeader {
        end: i + token + 1,
        source: i..i + token - 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto(line: &str) -> Record {
        Detector::auto().parse(line)
    }

    #[test]
    fn json_levels_messages_times_and_ordered_fields() {
        let r = auto(
            r#"{"time":"2026-12-01T10:00:00Z","level":"warn","msg":"slow","route":"/cart","ms":812,"ctx":{"a":1}}"#,
        );
        assert_eq!(r.format, Some(Format::Json));
        assert_eq!(r.level, Some(Level::Warn));
        assert_eq!(r.message.as_deref(), Some("slow"));
        assert_eq!(r.time.as_deref(), Some("2026-12-01T10:00:00Z"));
        let keys: Vec<_> = r.fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["route", "ms", "ctx"], "the order written");
        assert_eq!(r.fields[1].value, "812");
        assert_eq!(r.fields[2].value, r#"{"a":1}"#);
        assert!(r.fields[2].json.is_some());
    }

    #[test]
    fn json_level_keys_of_every_family() {
        for (line, level) in [
            (r#"{"lvl":"err","msg":"x"}"#, Level::Error),
            (r#"{"severity":"CRITICAL","message":"x"}"#, Level::Fatal),
            (r#"{"log.level":"info","message":"x"}"#, Level::Info),
            (
                r#"{"log":{"level":"warn","logger":"a"},"message":"x"}"#,
                Level::Warn,
            ),
            (r#"{"severityText":"ERROR","body":"x"}"#, Level::Error),
            (r#"{"severity_text":"DEBUG","body":"x"}"#, Level::Debug),
            (r#"{"severityNumber":13,"body":"x"}"#, Level::Warn),
            (r#"{"@l":"Warning","@mt":"x {A}","A":1}"#, Level::Warn),
            (r#"{"levelname":"CRITICAL","message":"x"}"#, Level::Fatal),
            (r#"{"level":50,"msg":"x"}"#, Level::Error),
            (r#"{"level":30,"msg":"x"}"#, Level::Info),
        ] {
            assert_eq!(auto(line).level, Some(level), "{line}");
        }
        // ECS: the rest of `log` stays.
        let r = auto(r#"{"log":{"level":"warn","logger":"a"},"message":"x"}"#);
        assert_eq!(r.field("log").unwrap().value, r#"{"logger":"a"}"#);
        // Unknown values and numbers under other keys are no level, and stay fields.
        let r = auto(r#"{"level":"loud","severity":7,"msg":"x"}"#);
        assert_eq!(r.level, None);
        assert_eq!(r.format, Some(Format::Json));
        assert_eq!(r.field("level").unwrap().value, "loud");
        // @m is preferred over @mt only by order of the keys looked for.
        assert_eq!(
            auto(r#"{"@m":"done","@mt":"{X}"}"#).message.as_deref(),
            Some("done")
        );
        assert_eq!(
            auto(r#"{"time":1733000000,"msg":"x"}"#).time.as_deref(),
            Some("1733000000")
        );
    }

    #[test]
    fn not_json() {
        assert_eq!(auto("{not json}").format, None);
        assert_eq!(auto("[1,2]").format, None);
        assert_eq!(auto(r#"{"a":1} trailing"#).format, None);
    }

    #[test]
    fn logfmt_needs_a_level_key_unless_declared() {
        let r = auto(r#"ts=2026-12-01T10:00:00Z level=error msg="db down" retries=3 host=db-1"#);
        assert_eq!(r.format, Some(Format::Logfmt));
        assert_eq!(r.level, Some(Level::Error));
        assert_eq!(r.message.as_deref(), Some("db down"));
        assert_eq!(r.time.as_deref(), Some("2026-12-01T10:00:00Z"));
        assert_eq!(r.fields.len(), 2);
        assert_eq!(r.fields[0], Field::text("retries", "3"));
        // No level key: plain in auto mode.
        assert_eq!(auto("a=1 b=2").format, None);
        // Not wholly logfmt.
        assert_eq!(auto("level=info then some words").format, None);
        assert_eq!(auto(r#"level=info msg="unclosed"#).format, None);
        assert_eq!(auto("GET /a?x=1 200").format, None);
        let declared = Detector {
            mode: Mode::Logfmt,
            levels: Vec::new(),
        };
        assert_eq!(declared.parse("a=1 b=2").format, Some(Format::Logfmt));
        assert_eq!(declared.parse("a=1 b=2").level, None);
    }

    #[test]
    fn klog_is_read_exactly() {
        let r = auto("E1213 10:00:00.123456    4242 controller.go:42] sync failed: boom");
        assert_eq!(r.format, Some(Format::Klog));
        assert_eq!(r.level, Some(Level::Error));
        assert_eq!(r.time.as_deref(), Some("1213 10:00:00.123456"));
        assert_eq!(r.message.as_deref(), Some("sync failed: boom"));
        assert_eq!(r.field("source").unwrap().value, "controller.go:42");
        assert_eq!(
            auto("I1213 10:00:00.123456 1 main.go:7] ok").level,
            Some(Level::Info)
        );
        assert_eq!(
            auto("W1213 10:00:00.123456 1 a/b.go:7] x").level,
            Some(Level::Warn)
        );
        assert_eq!(
            auto("F1213 10:00:00.123456 1 a.go:7] x").level,
            Some(Level::Fatal)
        );
        // Structured klog.
        let r =
            auto(r#"I1213 10:00:00.123456 1 pod.go:9] "Pod updated" pod="shop/web" ready=true"#);
        assert_eq!(r.message.as_deref(), Some("Pod updated"));
        assert_eq!(r.field("pod").unwrap().value, "shop/web");
        // Near misses are plain.
        for line in [
            "I1213 10:00:00.12345 1 a.go:7] five digits",
            "X1213 10:00:00.123456 1 a.go:7] wrong letter",
            "I1213 10:00:00.123456 a.go:7] no thread",
            "I1213 10:00:00.123456 1 a.go] no line",
            "I1213 10:00:00.123456 1 a.go:7]no space",
            "INFO starting",
            "E",
        ] {
            assert_eq!(auto(line).format, None, "{line}");
            assert_eq!(auto(line).level, None, "{line}");
        }
    }

    #[test]
    fn plain_lines_get_no_level() {
        for line in [
            "ERROR: something broke",
            "WARN slow query",
            "[error] nope",
            "panic: runtime error",
        ] {
            let r = auto(line);
            assert_eq!(r.level, None, "{line}");
            assert_eq!(r.format, None, "{line}");
        }
    }

    #[test]
    fn declared_modes_read_only_their_format() {
        let json = Detector {
            mode: Mode::Json,
            levels: Vec::new(),
        };
        assert_eq!(json.parse("level=info msg=x").format, None);
        let none = Detector {
            mode: Mode::None,
            levels: Vec::new(),
        };
        assert_eq!(none.parse(r#"{"level":"info"}"#).format, None);
        let regex = Detector {
            mode: Mode::Regex(
                Regex::new(r"^(?<time>\S+) \[(?<level>\w+)\] (?<msg>.*?)(?: user=(?<user>\w+))?$")
                    .unwrap(),
            ),
            levels: vec![
                ("E".to_owned(), Level::Error),
                ("WRN".to_owned(), Level::Warn),
            ],
        };
        let r = regex.parse("10:00 [E] boom user=ann");
        assert_eq!(r.format, Some(Format::Regex));
        assert_eq!(r.level, Some(Level::Error));
        assert_eq!(r.time.as_deref(), Some("10:00"));
        assert_eq!(r.message.as_deref(), Some("boom"));
        assert_eq!(r.field("user").unwrap().value, "ann");
        assert_eq!(regex.parse("10:00 [wrn] slow").level, Some(Level::Warn));
        assert_eq!(regex.parse("10:00 [INFO] fine").level, Some(Level::Info));
        assert_eq!(regex.parse("10:00 [LOUD] ?").level, None);
        assert_eq!(regex.parse("no match").format, None);
    }
}
