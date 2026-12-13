//! The filter language of the resources and events lists.
//!
//! | Term | Matches |
//! |---|---|
//! | `web` | names that contain the letters in order (fuzzy) |
//! | `name:web-*` | the name (a glob: `*`, `?`; without either, a substring) |
//! | `ns:shop` | the namespace (glob or substring) |
//! | `label:app=web`, `label:app` | a label's value (glob), or that the label is set |
//! | `status:crashloop` | the Status (or Phase) column, case-insensitively |
//! | `node:x` | the Node column |
//! | `restarts:>3` | the Restarts column (`<`, `<=`, `>`, `>=`, `=`) |
//! | `age:<1h` | how long ago it was created (`s`, `m`, `h`, `d`, `w`) |
//! | `type:warning`, `reason:x`, `kind:x`, `obj:name` | events: type, reason, the object's kind and name |
//! | `!term` | everything the term does not match |
//! | `@label` | a saved filter (from `[filters.resources]` / `[filters.events]`) |
//!
//! Every term must match. Terms that cannot be used are reported (the
//! helper shows them with ⚠) and left out.

use std::collections::BTreeMap;

/// Which list a filter is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Resource tables.
    Resources,
    /// Events.
    Events,
    /// The logs' query (its own language: [`b9s_logs::Query`]).
    Logs,
}

/// A comparison.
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
    /// `=` (or nothing)
    Eq,
}

impl Cmp {
    /// Split a comparison off the front of `text`.
    fn split(text: &str) -> (Self, &str) {
        for (prefix, cmp) in [
            ("<=", Self::Le),
            (">=", Self::Ge),
            ("<", Self::Lt),
            (">", Self::Gt),
            ("=", Self::Eq),
        ] {
            if let Some(rest) = text.strip_prefix(prefix) {
                return (cmp, rest);
            }
        }
        (Self::Eq, text)
    }

    /// Whether `value` compares to `bound` this way.
    #[must_use]
    pub const fn holds(self, value: i64, bound: i64) -> bool {
        match self {
            Self::Lt => value < bound,
            Self::Le => value <= bound,
            Self::Gt => value > bound,
            Self::Ge => value >= bound,
            Self::Eq => value == bound,
        }
    }
}

/// One term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// Free text: fuzzy on the name (events: the object, reason, message).
    Text(String),
    /// `name:`
    Name(String),
    /// `ns:`
    Namespace(String),
    /// `label:key=value` or `label:key`.
    Label(String, Option<String>),
    /// `status:`
    Status(String),
    /// `node:`
    Node(String),
    /// `restarts:`
    Restarts(Cmp, i64),
    /// `age:` (seconds).
    Age(Cmp, i64),
    /// `type:` (events).
    Type(String),
    /// `reason:` (events).
    Reason(String),
    /// `kind:` (events: the object's kind).
    Kind(String),
    /// `obj:` (events: the object's name).
    Object(String),
}

/// A term, maybe negated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clause {
    /// `!term`.
    pub negated: bool,
    /// The term.
    pub term: Term,
}

/// A parsed filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Every clause must hold.
    pub clauses: Vec<Clause>,
    /// What could not be used, one line each.
    pub problems: Vec<String>,
}

/// The fields each scope knows, with what they mean (suggestions, errors).
pub const RESOURCE_FIELDS: &[(&str, &str)] = &[
    ("name:", "the name; * and ? match anything"),
    ("ns:", "the namespace"),
    ("label:", "a label: key=value, or key"),
    ("status:", "the Status or Phase column"),
    ("node:", "the node it runs on"),
    ("restarts:", "restarts: >3, <=1, =0"),
    ("age:", "created: <1h (newer), >7d (older)"),
];

/// The events list's fields.
pub const EVENT_FIELDS: &[(&str, &str)] = &[
    ("type:", "Normal or Warning"),
    ("reason:", "why it happened (BackOff, Pulled, …)"),
    ("kind:", "the kind of object it is about"),
    ("obj:", "the name of the object it is about"),
    ("ns:", "the namespace"),
    ("age:", "last seen: <10m (newer), >1h (older)"),
];

/// The fields of a scope.
#[must_use]
pub const fn fields(scope: Scope) -> &'static [(&'static str, &'static str)] {
    match scope {
        Scope::Resources => RESOURCE_FIELDS,
        Scope::Events => EVENT_FIELDS,
        Scope::Logs => b9s_logs::query::FIELDS,
    }
}

/// Split `text` into words at spaces outside quotes.
#[must_use]
pub fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// A duration like `90s`, `5m`, `1h30m`, `2d`, `1w` in seconds.
#[must_use]
pub fn duration(text: &str) -> Option<i64> {
    let mut total = 0i64;
    let mut number = String::new();
    let mut any = false;
    for c in text.trim().chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let n: i64 = number.parse().ok()?;
        number.clear();
        let unit = match c.to_ascii_lowercase() {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            'w' => 604_800,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(unit)?)?;
        any = true;
    }
    if !number.is_empty() {
        return None;
    }
    any.then_some(total)
}

/// Parse `text` for `scope`. `@label` references are expanded first with
/// `saved` (label → filter).
#[must_use]
pub fn parse(text: &str, scope: Scope, saved: &dyn Fn(&str) -> Option<String>) -> Filter {
    let (expanded, problems) = b9s_config::filters::expand_references(text, saved, false);
    let mut out = Filter {
        clauses: Vec::new(),
        problems,
    };
    for word in words(&expanded) {
        if word.eq_ignore_ascii_case("and") {
            continue;
        }
        let (negated, body) = match word.strip_prefix('!') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, word.as_str()),
        };
        match term(body, scope) {
            Ok(term) => out.clauses.push(Clause { negated, term }),
            Err(problem) if problem.is_empty() => {}
            Err(problem) => out.problems.push(problem),
        }
    }
    out
}

/// One word as a term.
fn term(word: &str, scope: Scope) -> Result<Term, String> {
    let Some((field, value)) = word.split_once(':') else {
        return Ok(Term::Text(word.to_ascii_lowercase()));
    };
    let field = field.to_ascii_lowercase();
    let value = value.to_owned();
    if value.is_empty() {
        // Still being typed.
        return Err(String::new());
    }
    let lower = value.to_ascii_lowercase();
    let known = fields(scope)
        .iter()
        .map(|(f, _)| f.trim_end_matches(':'))
        .collect::<Vec<_>>();
    let field = match field.as_str() {
        "namespace" => "ns".to_owned(),
        "object" | "involved" => "obj".to_owned(),
        _ => field,
    };
    if !known.contains(&field.as_str()) {
        return Err(format!(
            "unknown filter `{field}:` (try {})",
            known
                .iter()
                .map(|f| format!("{f}:"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    Ok(match field.as_str() {
        "name" => Term::Name(lower),
        "ns" => Term::Namespace(lower),
        "label" => match value.split_once('=') {
            Some((k, v)) => Term::Label(k.to_owned(), Some(v.to_owned())),
            None => Term::Label(value, None),
        },
        "status" => Term::Status(lower),
        "node" => Term::Node(lower),
        "type" => Term::Type(lower),
        "reason" => Term::Reason(lower),
        "kind" => Term::Kind(lower),
        "obj" => Term::Object(lower),
        "restarts" => {
            let (cmp, n) = Cmp::split(&value);
            let n = n
                .parse()
                .map_err(|_| format!("`restarts:{value}`: use a number, like >3 or =0"))?;
            Term::Restarts(cmp, n)
        }
        _ => {
            let (cmp, d) = Cmp::split(&value);
            let secs = duration(d).ok_or_else(|| {
                format!("`age:{value}`: use a duration, like <1h (newer) or >7d (older)")
            })?;
            Term::Age(cmp, secs)
        }
    })
}

/// What a row offers the filter; facts a kind does not have are `None`.
#[derive(Debug, Clone, Default)]
pub struct Facts<'a> {
    /// The name.
    pub name: &'a str,
    /// The namespace.
    pub namespace: Option<&'a str>,
    /// Labels.
    pub labels: Option<&'a BTreeMap<String, String>>,
    /// The Status / Phase column.
    pub status: Option<&'a str>,
    /// The Node column.
    pub node: Option<&'a str>,
    /// Restarts.
    pub restarts: Option<i64>,
    /// Seconds since it was created (events: last seen).
    pub age: Option<i64>,
    /// Events: the type.
    pub kind_of_event: Option<&'a str>,
    /// Events: the reason.
    pub reason: Option<&'a str>,
    /// Events: the object's kind.
    pub object_kind: Option<&'a str>,
    /// Events: the object's name.
    pub object_name: Option<&'a str>,
    /// Events: the message.
    pub message: Option<&'a str>,
}

/// Whether `haystack` contains `needle`, ignoring ASCII case (without
/// allocating: the filter runs this for every row).
#[must_use]
pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Whether ASCII `text` matches ASCII `pattern` (`*`, `?`), ignoring case.
fn glob_ascii(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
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
    p[pi..].iter().all(|c| *c == b'*')
}

/// Whether `text` matches a glob (`*`, `?`), case-insensitively; without
/// wildcards, whether it contains the pattern.
#[must_use]
pub fn glob(pattern: &str, text: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return contains_ignore_case(text, pattern);
    }
    if pattern.is_ascii() && text.is_ascii() {
        return glob_ascii(pattern.as_bytes(), text.as_bytes());
    }
    let pattern = pattern.to_ascii_lowercase();
    let text = text.to_ascii_lowercase();
    if !pattern.contains(['*', '?']) {
        return text.contains(&pattern);
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // Iterative matching with backtracking to the last star.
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

fn has(value: Option<&str>, needle: &str) -> bool {
    value.is_some_and(|v| contains_ignore_case(v, needle))
}

impl Term {
    /// Whether a row with `facts` matches.
    #[must_use]
    pub fn matches(&self, facts: &Facts<'_>) -> bool {
        match self {
            Self::Text(text) => {
                if facts.message.is_some() {
                    has(facts.message, text)
                        || has(facts.reason, text)
                        || facts
                            .object_name
                            .is_some_and(|n| crate::commands::fuzzy_score(text, n).is_some())
                } else {
                    crate::commands::fuzzy_score(text, facts.name).is_some()
                }
            }
            Self::Name(pattern) => glob(pattern, facts.name),
            Self::Namespace(pattern) => facts.namespace.is_some_and(|ns| glob(pattern, ns)),
            Self::Label(key, value) => facts
                .labels
                .and_then(|l| l.get(key))
                .is_some_and(|v| value.as_ref().is_none_or(|want| glob_exact(want, v))),
            Self::Status(text) => has(facts.status, text),
            Self::Node(pattern) => facts.node.is_some_and(|n| glob(pattern, n)),
            Self::Restarts(cmp, n) => facts.restarts.is_some_and(|r| cmp.holds(r, *n)),
            Self::Age(cmp, secs) => facts.age.is_some_and(|a| cmp.holds(a, *secs)),
            Self::Type(text) => has(facts.kind_of_event, text),
            Self::Reason(text) => has(facts.reason, text),
            Self::Kind(text) => facts
                .object_kind
                .is_some_and(|k| k.eq_ignore_ascii_case(text) || glob(text, k)),
            Self::Object(pattern) => facts.object_name.is_some_and(|n| glob(pattern, n)),
        }
    }
}

/// A label value: exact unless it has wildcards.
fn glob_exact(pattern: &str, text: &str) -> bool {
    if pattern.contains(['*', '?']) {
        glob(pattern, text)
    } else {
        pattern == text
    }
}

impl Filter {
    /// Whether every clause holds for `facts`.
    #[must_use]
    pub fn matches(&self, facts: &Facts<'_>) -> bool {
        self.clauses
            .iter()
            .all(|c| c.term.matches(facts) != c.negated)
    }

    /// Whether the filter selects everything.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.clauses.is_empty()
    }
}

/// The leading number of a cell (`3 (5m ago)` → 3).
#[must_use]
pub fn leading_number(cell: &str) -> Option<i64> {
    let cell = cell.trim();
    let end = cell
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(cell.len());
    cell[..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<String> {
        None
    }

    fn parse_r(text: &str) -> Filter {
        parse(text, Scope::Resources, &none)
    }

    #[test]
    fn terms_parse() {
        let f = parse_r("web name:web-* ns:shop label:app=web !status:running restarts:>3 age:<1h");
        assert!(f.problems.is_empty(), "{:?}", f.problems);
        let terms: Vec<_> = f
            .clauses
            .iter()
            .map(|c| (c.negated, c.term.clone()))
            .collect();
        assert_eq!(
            terms,
            vec![
                (false, Term::Text("web".to_owned())),
                (false, Term::Name("web-*".to_owned())),
                (false, Term::Namespace("shop".to_owned())),
                (false, Term::Label("app".to_owned(), Some("web".to_owned()))),
                (true, Term::Status("running".to_owned())),
                (false, Term::Restarts(Cmp::Gt, 3)),
                (false, Term::Age(Cmp::Lt, 3_600)),
            ]
        );
    }

    #[test]
    fn bad_terms_are_reported_and_left_out() {
        let f = parse_r("colour:red restarts:many age:soon node:");
        assert_eq!(f.clauses.len(), 0);
        assert_eq!(f.problems.len(), 3, "{:?}", f.problems);
        assert!(f.problems[0].contains("unknown filter `colour:`"));
        // Event fields are not resource fields.
        assert_eq!(parse_r("reason:BackOff").problems.len(), 1);
        assert_eq!(
            parse("reason:BackOff type:warning", Scope::Events, &none).problems,
            Vec::<String>::new()
        );
    }

    #[test]
    fn saved_filters_expand() {
        let saved = |label: &str| (label == "broken").then(|| "status:crash".to_owned());
        let f = parse("@broken ns:shop", Scope::Resources, &saved);
        assert_eq!(f.clauses.len(), 2);
        assert_eq!(f.clauses[0].term, Term::Status("crash".to_owned()));
        let f = parse("@nope", Scope::Resources, &saved);
        assert_eq!(f.problems.len(), 1, "{:?}", f.problems);
    }

    #[test]
    fn durations_and_globs() {
        assert_eq!(duration("90s"), Some(90));
        assert_eq!(duration("1h30m"), Some(5_400));
        assert_eq!(duration("2d"), Some(172_800));
        assert_eq!(duration("5"), None);
        assert_eq!(duration("x"), None);
        assert!(glob("web-*", "web-7d9f-abcde"));
        assert!(glob("*-abc??", "web-7d9f-abcde"));
        assert!(!glob("api-*", "web-7d9f-abcde"));
        assert!(glob("7d9f", "web-7d9f-abcde"), "no wildcard: substring");
    }

    #[test]
    fn facts_match() {
        let labels = BTreeMap::from([("app".to_owned(), "web".to_owned())]);
        let facts = Facts {
            name: "web-7d9f-abcde",
            namespace: Some("shop"),
            labels: Some(&labels),
            status: Some("CrashLoopBackOff"),
            node: Some("node-1"),
            restarts: Some(5),
            age: Some(600),
            ..Facts::default()
        };
        for yes in [
            "web",
            "wbc",
            "status:crashloop",
            "label:app=web",
            "label:app",
            "restarts:>3",
            "age:<1h",
            "!ns:kube-system",
            "node:node-*",
        ] {
            assert!(parse_r(yes).matches(&facts), "{yes}");
        }
        for no in [
            "api",
            "status:running",
            "label:app=api",
            "restarts:<3",
            "age:>1h",
            "!ns:shop",
        ] {
            assert!(!parse_r(no).matches(&facts), "{no}");
        }
    }

    #[test]
    fn restarts_cells_read_their_number() {
        assert_eq!(leading_number("3 (5m ago)"), Some(3));
        assert_eq!(leading_number("0"), Some(0));
        assert_eq!(leading_number(""), None);
    }
}

#[cfg(test)]
mod matching_tests {
    use super::*;

    #[test]
    fn globs_ignore_case_without_allocating_paths_changing_results() {
        assert!(glob("WEB", "shop-web-1"));
        assert!(glob("web-*", "Web-1"));
        assert!(glob("w?b", "WEB"));
        assert!(!glob("web-?", "web-12"));
        assert!(glob("*é*", "caf\u{e9}"), "non-ASCII takes the char path");
        assert!(contains_ignore_case("CrashLoopBackOff", "crashloop"));
        assert!(!contains_ignore_case("Running", "pending"));
        assert_eq!(leading_number(" 12 (3m ago)"), Some(12));
        assert_eq!(leading_number("n/a"), None);
    }
}
