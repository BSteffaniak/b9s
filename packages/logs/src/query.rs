//! The logs query language: what the logs' search box takes.
//!
//! | Term | Matches lines |
//! |---|---|
//! | `timeout` | containing it (ignoring case, unless it has an uppercase letter) |
//! | `"connection reset"` | containing the phrase (same case rule) |
//! | `/5\d\d/` | the regex matches (`switchy_regex`, regex 1.x syntax; add `(?i)` to ignore case) |
//! | `level:warn` | warn and above; `level:=warn` exactly; `level:error,fatal` either; `level:<info` below |
//! | `pod:web-*` | from pods matching the glob (`*`, `?`; without either, containing it) |
//! | `container:app` | from containers matching the glob |
//! | `revision:canary` | from an Argo Rollout's pods on that side (`stable`, `canary`, `preview`, `old`) |
//! | `f.status:5*` | whose field `status` matches the glob (exactly, ignoring case, without wildcards); `f.user:*` has the field |
//! | `f.ms:>100` | whose field compares so (`<`, `<=`, `>`, `>=`): as numbers when both are, else as text |
//! | `!term` | not matching the term |
//! | `@label` | the saved query `[filters.logs.<label>]`, spliced in |
//!
//! Terms separated by spaces must all match; `|` between terms (with
//! spaces around it) ORs the groups on each side: `level:error | timeout
//! pod:web-*` is errors, or timeouts from web pods. A word with a colon
//! that is not one of the fields above is plain text (`timeout:`), and a
//! word between slashes is a regex only when it ends with a slash.
//!
//! A query is parsed once; [`Query::matches`] runs against each line's
//! stored [`Record`], and [`Query::highlights`] finds what to mark in the
//! text drawn.

use std::ops::Range;

use switchy_regex::Regex;

use crate::level::{Level, LevelSet};
use crate::record::Record;

/// The fields a query knows, with what they mean (suggestions).
pub const FIELDS: &[(&str, &str)] = &[
    (
        "level:",
        "warn and above; =warn exactly; error,fatal either",
    ),
    ("pod:", "the pod; * and ? match anything"),
    ("container:", "the container"),
    (
        "revision:",
        "an Argo Rollout's pods: stable, canary (preview), old",
    ),
    (
        "f.",
        "a field of JSON or logfmt lines: f.status:500, f.ms:>100",
    ),
];

/// A comparison of a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

impl Cmp {
    /// A comparison off the front of `text`.
    fn split(text: &str) -> Option<(Self, &str)> {
        [
            ("<=", Self::Le),
            (">=", Self::Ge),
            ("<", Self::Lt),
            (">", Self::Gt),
        ]
        .into_iter()
        .find_map(|(prefix, cmp)| text.strip_prefix(prefix).map(|rest| (cmp, rest)))
    }

    fn holds(self, order: std::cmp::Ordering) -> bool {
        use std::cmp::Ordering::{Equal, Greater, Less};
        match self {
            Self::Lt => order == Less,
            Self::Le => order != Greater,
            Self::Gt => order == Greater,
            Self::Ge => matches!(order, Greater | Equal),
        }
    }
}

/// How a field is tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldTest {
    /// The field is there.
    Present,
    /// Its value matches a glob (exactly, ignoring case, without wildcards).
    Glob(String),
    /// Its value compares to this one.
    Compare(Cmp, String),
}

/// One term.
#[derive(Debug, Clone)]
pub enum Term {
    /// Text the line contains; `case`: match case (the text had an
    /// uppercase letter), else `needle` is lowercase.
    Text {
        /// What to find.
        needle: String,
        /// Whether case matters.
        case: bool,
    },
    /// A regex.
    Regex(Regex),
    /// The line's level is one of these (lines without a level never are).
    Level(LevelSet),
    /// The pod (a glob).
    Pod(String),
    /// The container (a glob).
    Container(String),
    /// An Argo Rollout's side (a glob): `stable`, `canary`.
    Revision(String),
    /// A field.
    Field {
        /// Its key.
        key: String,
        /// The test.
        test: FieldTest,
    },
}

/// A term, maybe negated.
#[derive(Debug, Clone)]
pub struct Clause {
    /// `!term`.
    pub negated: bool,
    /// The term.
    pub term: Term,
}

/// A line as a query sees it.
#[derive(Debug, Clone, Copy)]
pub struct Facts<'a> {
    /// The line's text (without escape sequences).
    pub text: &'a str,
    /// What it says about itself.
    pub record: &'a Record,
    /// Its pod (empty for notes from b9s).
    pub pod: &'a str,
    /// Its container.
    pub container: &'a str,
    /// Its side of an Argo Rollout (`stable`, `canary`; empty otherwise).
    pub revision: &'a str,
}

/// A parsed query.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Groups, any of which may match; each group's clauses must all hold.
    pub groups: Vec<Vec<Clause>>,
    /// What could not be used, one line each (left out of the query).
    pub problems: Vec<String>,
}

/// A word of the query.
enum Token {
    Or,
    Term {
        negated: bool,
        body: Body,
        /// As typed, for problems.
        typed: String,
    },
}

enum Body {
    Phrase(String),
    Regex(String),
    Word(String),
}

/// Split `text` into words: quoted phrases, `/regex/` (which may hold
/// spaces), `|`, and words (quotes inside a word group spaces and are
/// dropped: `f.msg:"a b"`).
fn tokens(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        if chars[i] == '|' && chars.get(i + 1).is_none_or(|c| c.is_whitespace()) {
            out.push(Token::Or);
            i += 1;
            continue;
        }
        let negated = chars[i] == '!' && chars.get(i + 1).is_some_and(|c| !c.is_whitespace());
        if negated {
            i += 1;
        }
        let typed = |end: usize| chars[start..end].iter().collect::<String>();
        // A phrase.
        if chars[i] == '"' {
            let close = chars[i + 1..].iter().position(|c| *c == '"');
            let end = close.map_or(chars.len(), |p| i + 1 + p);
            let phrase: String = chars[i + 1..end].iter().collect();
            i = (end + 1).min(chars.len());
            out.push(Token::Term {
                negated,
                body: Body::Phrase(phrase),
                typed: typed(i),
            });
            continue;
        }
        // A regex: up to a slash followed by a space or the end.
        if chars[i] == '/' {
            let mut j = i + 1;
            let mut pattern = String::new();
            let mut closed = None;
            while j < chars.len() {
                match chars[j] {
                    '\\' if chars.get(j + 1) == Some(&'/') => {
                        pattern.push('/');
                        j += 2;
                    }
                    '/' if chars.get(j + 1).is_none_or(|c| c.is_whitespace()) => {
                        closed = Some(j);
                        break;
                    }
                    c => {
                        pattern.push(c);
                        j += 1;
                    }
                }
            }
            if let Some(end) = closed.filter(|_| !pattern.is_empty()) {
                i = end + 1;
                out.push(Token::Term {
                    negated,
                    body: Body::Regex(pattern),
                    typed: typed(i),
                });
                continue;
            }
        }
        // A word.
        let mut word = String::new();
        let mut quoted = false;
        while i < chars.len() && (quoted || !chars[i].is_whitespace()) {
            if chars[i] == '"' {
                quoted = !quoted;
            } else {
                word.push(chars[i]);
            }
            i += 1;
        }
        out.push(Token::Term {
            negated,
            body: Body::Word(word),
            typed: typed(i),
        });
    }
    out
}

/// Text to find, with the smart-case rule.
fn text_term(text: &str) -> Term {
    let case = text.chars().any(char::is_uppercase);
    Term::Text {
        needle: if case {
            text.to_owned()
        } else {
            text.to_lowercase()
        },
        case,
    }
}

/// `level:` values.
fn level_term(value: &str) -> Result<Term, String> {
    let names = "trace, debug, info, warn, error, fatal";
    let level = |name: &str| {
        Level::from_name(name).ok_or_else(|| format!("`{name}` is not a level ({names})"))
    };
    if value.contains(',') {
        let mut set = LevelSet::EMPTY;
        for name in value.split(',').filter(|n| !n.trim().is_empty()) {
            set = set.with(level(name)?);
        }
        return Ok(Term::Level(set));
    }
    if let Some(name) = value.strip_prefix('=') {
        let wanted = level(name)?;
        return Ok(Term::Level(LevelSet::of(|l| l == wanted)));
    }
    if let Some((cmp, name)) = Cmp::split(value) {
        let bound = level(name)?;
        return Ok(Term::Level(LevelSet::of(|l| cmp.holds(l.cmp(&bound)))));
    }
    Ok(Term::Level(LevelSet::at_least(level(value)?)))
}

/// A word: a field term, or text. `Ok(None)`: a field still being typed.
fn word_term(word: &str) -> Result<Option<Term>, String> {
    let Some((field, value)) = word.split_once(':') else {
        return Ok(Some(text_term(word)));
    };
    let name = field.to_ascii_lowercase();
    let known = matches!(name.as_str(), "level" | "pod" | "container" | "revision")
        || (name.starts_with("f.") && field.len() > 2);
    if !known {
        return Ok(Some(text_term(word)));
    }
    if value.is_empty() {
        return Ok(None);
    }
    Ok(Some(match name.as_str() {
        "level" => level_term(value).map_err(|e| format!("`{word}`: {e}"))?,
        "pod" => Term::Pod(value.to_owned()),
        "container" => Term::Container(value.to_owned()),
        "revision" => Term::Revision(value.to_owned()),
        _ => {
            let key = field[2..].to_owned();
            let test = if value == "*" {
                FieldTest::Present
            } else if let Some((cmp, bound)) = Cmp::split(value) {
                FieldTest::Compare(cmp, bound.to_owned())
            } else {
                FieldTest::Glob(value.strip_prefix('=').unwrap_or(value).to_owned())
            };
            Term::Field { key, test }
        }
    }))
}

impl Query {
    /// Parse `text`; `@label` references are expanded first with `saved`
    /// (label → query).
    #[must_use]
    pub fn parse(text: &str, saved: &dyn Fn(&str) -> Option<String>) -> Self {
        let (expanded, problems) =
            b9s_config_models::filters::expand_references(text, saved, false);
        let mut out = Self {
            groups: vec![Vec::new()],
            problems,
        };
        for token in tokens(&expanded) {
            let (negated, body, typed) = match token {
                Token::Or => {
                    out.groups.push(Vec::new());
                    continue;
                }
                Token::Term {
                    negated,
                    body,
                    typed,
                } => (negated, body, typed),
            };
            let term = match body {
                Body::Phrase(p) if p.is_empty() => continue,
                Body::Phrase(p) => Ok(Some(text_term(&p))),
                Body::Regex(pattern) => Regex::new(&pattern)
                    .map(|r| Some(Term::Regex(r)))
                    .map_err(|e| format!("`{typed}`: {}", crate::rules::regex_error(&e))),
                Body::Word(w) if w.is_empty() || w.eq_ignore_ascii_case("and") => continue,
                Body::Word(w) => word_term(&w),
            };
            match term {
                Ok(Some(term)) => {
                    if let Some(group) = out.groups.last_mut() {
                        group.push(Clause { negated, term });
                    }
                }
                Ok(None) => {}
                Err(problem) => out.problems.push(problem),
            }
        }
        out.groups.retain(|g| !g.is_empty());
        out
    }

    /// Whether it selects every line.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Whether a line matches: every clause of some group holds.
    #[must_use]
    pub fn matches(&self, facts: &Facts<'_>) -> bool {
        self.groups.is_empty()
            || self
                .groups
                .iter()
                .any(|g| g.iter().all(|c| c.term.matches(facts) != c.negated))
    }

    /// Where `text` (as drawn) has what the query looks for: character
    /// ranges of its text and regex terms (negated ones excepted).
    #[must_use]
    pub fn highlights(&self, text: &str) -> Vec<Range<usize>> {
        let mut bytes: Vec<Range<usize>> = Vec::new();
        for clause in self.groups.iter().flatten().filter(|c| !c.negated) {
            match &clause.term {
                Term::Text { needle, case } => find_all(text, needle, *case, &mut bytes),
                Term::Regex(regex) => bytes.extend(
                    regex
                        .find_iter(text)
                        .filter(|m| !m.is_empty())
                        .map(|m| m.range()),
                ),
                _ => {}
            }
        }
        if bytes.is_empty() {
            return bytes;
        }
        bytes.sort_by_key(|r| r.start);
        let char_at = |byte: usize| text[..byte].chars().count();
        bytes
            .into_iter()
            .map(|r| char_at(r.start)..char_at(r.end))
            .collect()
    }
}

/// Every occurrence of `needle` in `text` (byte ranges).
fn find_all(text: &str, needle: &str, case: bool, out: &mut Vec<Range<usize>>) {
    if needle.is_empty() {
        return;
    }
    if !case && (!needle.is_ascii() || !text.is_ascii()) {
        // Lowercasing can move byte offsets: only when lengths agree.
        let lower = text.to_lowercase();
        if lower.len() == text.len() {
            out.extend(lower.match_indices(needle).map(|(i, m)| i..i + m.len()));
        }
        return;
    }
    let (hay, n) = (text.as_bytes(), needle.as_bytes());
    let mut i = 0;
    while i + n.len() <= hay.len() {
        let window = &hay[i..i + n.len()];
        let hit = if case {
            window == n
        } else {
            window.eq_ignore_ascii_case(n)
        };
        if hit {
            out.push(i..i + n.len());
            i += n.len();
        } else {
            i += 1;
        }
    }
}

/// Whether `text` contains `needle` (lowercase unless `case`).
fn contains(text: &str, needle: &str, case: bool) -> bool {
    if case {
        return text.contains(needle);
    }
    if needle.is_ascii() {
        let (h, n) = (text.as_bytes(), needle.as_bytes());
        return n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    text.to_lowercase().contains(needle)
}

/// Whether `text` matches `pattern` (`*`, `?`) ignoring case; without
/// wildcards, whether it contains it.
#[must_use]
pub fn glob(pattern: &str, text: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return contains(text, &pattern.to_lowercase(), false);
    }
    glob_whole(pattern, text)
}

/// Whether all of `text` matches `pattern` (`*`, `?`) ignoring case.
fn glob_whole(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

impl FieldTest {
    fn holds(&self, value: &str) -> bool {
        match self {
            Self::Present => true,
            Self::Glob(pattern) if pattern.contains(['*', '?']) => glob_whole(pattern, value),
            Self::Glob(pattern) => pattern.to_lowercase() == value.to_lowercase(),
            Self::Compare(cmp, bound) => {
                let order = match (value.trim().parse::<f64>(), bound.trim().parse::<f64>()) {
                    (Ok(a), Ok(b)) => a.partial_cmp(&b),
                    _ => Some(value.cmp(bound.as_str())),
                };
                order.is_some_and(|o| cmp.holds(o))
            }
        }
    }
}

impl Term {
    /// Whether a line matches.
    #[must_use]
    pub fn matches(&self, facts: &Facts<'_>) -> bool {
        match self {
            Self::Text { needle, case } => contains(facts.text, needle, *case),
            Self::Regex(regex) => regex.is_match(facts.text),
            Self::Level(set) => facts.record.level.is_some_and(|l| set.contains(l)),
            Self::Pod(pattern) => !facts.pod.is_empty() && glob(pattern, facts.pod),
            Self::Container(pattern) => {
                !facts.container.is_empty() && glob(pattern, facts.container)
            }
            Self::Revision(pattern) => !facts.revision.is_empty() && glob(pattern, facts.revision),
            Self::Field { key, test } => facts
                .record
                .field(key)
                .is_some_and(|f| test.holds(&f.value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Detector;

    fn none(_: &str) -> Option<String> {
        None
    }

    fn q(text: &str) -> Query {
        Query::parse(text, &none)
    }

    fn hit(query: &str, line: &str) -> bool {
        let record = Detector::auto().parse(line);
        q(query).matches(&Facts {
            text: line,
            record: &record,
            pod: "web-7d9f-abcde",
            container: "app",
            revision: "canary",
        })
    }

    const JSON: &str =
        r#"{"level":"warn","msg":"slow query","status":"504","ms":812,"user":"Ann"}"#;

    #[test]
    fn rollout_sides() {
        assert!(hit("revision:canary", JSON));
        assert!(!hit("revision:stable", JSON));
        assert!(hit("!revision:stable", JSON));
    }

    #[test]
    fn words_phrases_and_smart_case() {
        assert!(hit("slow", JSON));
        assert!(hit("SLOW", "SLOW down"));
        assert!(!hit("Slow", JSON), "an uppercase letter matches case");
        assert!(hit("\"slow query\"", JSON));
        assert!(!hit("\"query slow\"", JSON));
        assert!(hit("slow ms", JSON), "terms AND");
        assert!(!hit("slow nothing", JSON));
        assert!(hit("!nothing", JSON));
        assert!(!hit("!slow", JSON));
        assert!(hit("timeout:", "timeout: 30s"), "an unknown field is text");
    }

    #[test]
    fn regexes_and_their_errors() {
        assert!(hit(r"/\d{3}ms/", "took 812ms"));
        assert!(!hit(r"/^took$/", "took 812ms"));
        assert!(hit("/took 8/", "took 812ms"), "spaces inside a regex");
        let query = q("/(/ slow");
        assert_eq!(query.problems.len(), 1, "{:?}", query.problems);
        assert!(
            query.problems[0].starts_with("`/(/`: unclosed group at column"),
            "{}",
            query.problems[0]
        );
        assert_eq!(query.groups[0].len(), 1, "the rest still applies");
        // A path is text, not an unclosed regex.
        assert!(hit("/api/cart", "GET /api/cart 200"));
        assert_eq!(q("/api/cart").problems, Vec::<String>::new());
    }

    #[test]
    fn levels() {
        assert!(hit("level:warn", JSON));
        assert!(hit("level:info", JSON), "info and above");
        assert!(!hit("level:error", JSON));
        assert!(hit("level:=warn", JSON));
        assert!(!hit("level:=info", JSON));
        assert!(hit("level:error,warn", JSON));
        assert!(!hit("level:error,fatal", JSON));
        assert!(hit("level:<error", JSON));
        assert!(!hit("level:<warn", JSON));
        assert!(hit("level:<=warning", JSON));
        assert!(!hit("level:warn", "WARN not structured"), "no level");
        assert!(hit("!level:warn", "WARN not structured"));
        let bad = q("level:loud");
        assert_eq!(bad.problems.len(), 1);
        assert!(
            bad.problems[0].contains("not a level"),
            "{:?}",
            bad.problems
        );
        assert!(q("level:").problems.is_empty(), "still being typed");
        assert!(q("level:").is_empty());
    }

    #[test]
    fn pods_containers_and_fields() {
        assert!(hit("pod:web-*", JSON));
        assert!(hit("pod:7d9f", JSON), "no wildcard: contains");
        assert!(!hit("pod:api-*", JSON));
        assert!(hit("container:app", JSON));
        assert!(hit("f.status:5*", JSON));
        assert!(hit("f.status:504", JSON));
        assert!(!hit("f.status:50", JSON), "exact without wildcards");
        assert!(hit("f.user:ann", JSON), "ignoring case");
        assert!(hit("f.ms:>100", JSON));
        assert!(!hit("f.ms:<100", JSON));
        assert!(hit("f.ms:>=812", JSON));
        assert!(hit("f.user:*", JSON));
        assert!(!hit("f.nope:*", JSON));
        assert!(hit("f.user:>Al", JSON), "text compares as text");
        assert!(hit(r#"f.note:"a b""#, r#"{"msg":"x","note":"a b"}"#));
    }

    #[test]
    fn or_groups() {
        assert!(hit("level:error | slow", JSON));
        assert!(hit("nothing | pod:web-* ms", JSON));
        assert!(!hit("nothing | level:error", JSON));
        assert_eq!(q("a | b c |").groups.len(), 2);
    }

    #[test]
    fn saved_queries_splice() {
        let saved = |label: &str| (label == "slow").then(|| "f.ms:>500".to_owned());
        let query = Query::parse("@slow level:warn", &saved);
        assert_eq!(query.problems, Vec::<String>::new());
        assert_eq!(query.groups[0].len(), 2);
        assert_eq!(Query::parse("@nope", &saved).problems.len(), 1);
    }

    #[test]
    fn highlights_are_character_ranges() {
        let query = q("err /t\\d+/ !ok");
        assert_eq!(query.highlights("é ERR t42 ok"), vec![2..5, 6..9]);
        assert_eq!(q("!err").highlights("err"), Vec::<Range<usize>>::new());
        assert_eq!(q("Err").highlights("ERR Err"), vec![4..7]);
    }
}
