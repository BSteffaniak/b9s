//! The selection syntax, parsed into an expression and evaluated against a
//! [`ResourceGraph`].
//!
//! Precedence follows bdag (and Dagster): `not` binds tightest, then `and`
//! (also implied between neighbouring terms), then `or`; parentheses group,
//! and lineage operators apply to a term, a group or a function call
//! (`+(app:web or app:api)+`). Lineage follows dbt: `+term` adds everything
//! upstream, `term+` everything downstream, `2+term` / `term+2` at most two
//! hops. Syntax errors (unbalanced parentheses, a dangling `or` or `not`, an
//! unknown function) fail [`Selection::parse`]; a term b9s does not
//! understand selects nothing and is listed in [`Selection::problems`].

use std::collections::BTreeSet;

use crate::health::Health;
use crate::kinds::builtin_kind;
use crate::{Direction, EdgeKind, Node, NodeIndex, ResourceGraph, glob};

/// The fields b9s understands, for problem messages.
const FIELDS: &str = "kind, name, ns, label, status, node, app, restarts";

/// Resolves a kind alias (`po`, `deployments`, a CRD's short name) to its
/// kind (`Pod`), as discovery knows it.
pub type KindResolver<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Why a selection could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", messages.join("; "))]
pub struct ParseError {
    /// Each syntax error, in the order found.
    pub messages: Vec<String>,
}

/// A parsed selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// `None`: nothing typed, which selects everything.
    expr: Option<Expr>,
    problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    All,
    Nothing,
    Term(Matcher),
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
    Lineage {
        inner: Box<Self>,
        upstream: Option<Hops>,
        downstream: Option<Hops>,
    },
    /// Members with nothing upstream inside the set.
    Roots(Box<Self>),
    /// Members with nothing downstream inside the set.
    Sinks(Box<Self>),
}

/// How far a lineage operator reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hops {
    /// At most n hops.
    Limited(usize),
    /// Everything reachable.
    Unlimited,
}

impl Hops {
    const fn limit(self) -> Option<usize> {
        match self {
            Self::Limited(n) => Some(n),
            Self::Unlimited => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KindPattern {
    /// A kind, exactly (case-insensitive).
    Exact(String),
    /// A glob over kinds.
    Glob(String),
}

impl KindPattern {
    fn matches(&self, kind: &str) -> bool {
        match self {
            Self::Exact(k) => k.eq_ignore_ascii_case(kind),
            Self::Glob(g) => glob(g, kind),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StatusPattern {
    Health(Health),
    /// Warning or failed.
    Problem,
    /// Part of the status text, lowercase (`crashloop`).
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compare {
    More(u32),
    Less(u32),
    Equal(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Matcher {
    Kind(KindPattern),
    Name(String),
    /// Lowercase part of the name.
    Substring(String),
    Namespace(String),
    /// A label key glob and, optionally, a value glob (negated with `!=`).
    Label(String, Option<(bool, String)>),
    Status(StatusPattern),
    Node(String),
    App(String),
    Restarts(Compare),
}

impl Matcher {
    fn matches(&self, node: &Node) -> bool {
        match self {
            Self::Kind(k) => k.matches(node.kind()),
            Self::Name(pattern) => glob(pattern, node.name()),
            Self::Substring(needle) => node.name().to_ascii_lowercase().contains(needle.as_str()),
            Self::Namespace(pattern) => node.namespace().is_some_and(|ns| glob(pattern, ns)),
            Self::Label(key, value) => match value {
                None => node.labels.keys().any(|k| glob(key, k)),
                Some((false, value)) => node
                    .labels
                    .iter()
                    .any(|(k, v)| glob(key, k) && glob(value, v)),
                Some((true, value)) => !node
                    .labels
                    .iter()
                    .any(|(k, v)| glob(key, k) && glob(value, v)),
            },
            Self::Status(StatusPattern::Health(h)) => node.health == *h,
            Self::Status(StatusPattern::Problem) => node.health.is_problem(),
            Self::Status(StatusPattern::Text(t)) => {
                let status = node.status_text.to_ascii_lowercase();
                if t.contains(['*', '?']) {
                    glob(t, &status)
                } else {
                    status.contains(t.as_str())
                }
            }
            Self::Node(pattern) => {
                node.node_name.as_deref().is_some_and(|n| glob(pattern, n))
                    || (node.kind() == "Node" && glob(pattern, node.name()))
            }
            Self::App(pattern) => glob(pattern, &node.zone.app),
            Self::Restarts(cmp) => node.restarts.is_some_and(|r| match cmp {
                Compare::More(n) => r > *n,
                Compare::Less(n) => r < *n,
                Compare::Equal(n) => r == *n,
            }),
        }
    }
}

fn not(e: Expr) -> Expr {
    match e {
        Expr::All => Expr::Nothing,
        Expr::Nothing => Expr::All,
        Expr::Not(inner) => *inner,
        other => Expr::Not(Box::new(other)),
    }
}

fn and(items: Vec<Expr>) -> Expr {
    if items.contains(&Expr::Nothing) {
        return Expr::Nothing;
    }
    let mut items: Vec<Expr> = items.into_iter().filter(|e| *e != Expr::All).collect();
    match items.len() {
        0 => Expr::All,
        1 => items.remove(0),
        _ => Expr::And(items),
    }
}

fn or(items: Vec<Expr>) -> Expr {
    if items.contains(&Expr::All) {
        return Expr::All;
    }
    let mut items: Vec<Expr> = items.into_iter().filter(|e| *e != Expr::Nothing).collect();
    match items.len() {
        0 => Expr::Nothing,
        1 => items.remove(0),
        _ => Expr::Or(items),
    }
}

fn lineage(inner: Expr, upstream: Option<Hops>, downstream: Option<Hops>) -> Expr {
    if matches!(inner, Expr::Nothing) || (upstream.is_none() && downstream.is_none()) {
        return inner;
    }
    Expr::Lineage {
        inner: Box::new(inner),
        upstream,
        downstream,
    }
}

impl Selection {
    /// Parse a selection, resolving `kind:` values with b9s's built-in
    /// kinds only (see [`Self::parse_with`]).
    ///
    /// # Errors
    ///
    /// On a syntax error: unbalanced parentheses, `or` or `not` without a
    /// selection, an unknown function.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        Self::parse_with(text, &|_| None)
    }

    /// Parse a selection; `resolve` turns `kind:` values (plural and short
    /// names, CRDs) into kinds before b9s's built-in table is tried.
    ///
    /// # Errors
    ///
    /// On a syntax error: unbalanced parentheses, `or` or `not` without a
    /// selection, an unknown function.
    pub fn parse_with(text: &str, resolve: KindResolver<'_>) -> Result<Self, ParseError> {
        let mut parser = Parser {
            tokens: tokenize(text),
            pos: 0,
            errors: Vec::new(),
            problems: Vec::new(),
            resolve,
        };
        if parser.tokens.is_empty() {
            return Ok(Self::default());
        }
        let mut parts = vec![parser.or()];
        while parser.pos < parser.tokens.len() {
            // Only a stray `)` stops the top level early.
            parser.errors.push("unmatched `)`".to_owned());
            parser.pos += 1;
            parts.push(parser.or());
        }
        if !parser.errors.is_empty() {
            return Err(ParseError {
                messages: parser.errors,
            });
        }
        Ok(Self {
            expr: Some(and(parts)),
            problems: parser.problems,
        })
    }

    /// Terms b9s could not understand (each selects nothing), one line each.
    #[must_use]
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Whether nothing was given (selects everything).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.expr.is_none()
    }

    /// The nodes it selects, following every edge kind for lineage.
    #[must_use]
    pub fn select(&self, graph: &ResourceGraph) -> BTreeSet<NodeIndex> {
        self.select_along(graph, &EdgeKind::ALL.into_iter().collect())
    }

    /// The nodes it selects, following only edges of `kinds` for lineage,
    /// `roots()` and `sinks()`.
    #[must_use]
    pub fn select_along(
        &self,
        graph: &ResourceGraph,
        kinds: &BTreeSet<EdgeKind>,
    ) -> BTreeSet<NodeIndex> {
        self.expr.as_ref().map_or_else(
            || (0..graph.len()).collect(),
            |expr| eval(graph, expr, kinds),
        )
    }
}

fn eval(graph: &ResourceGraph, expr: &Expr, kinds: &BTreeSet<EdgeKind>) -> BTreeSet<NodeIndex> {
    let all = || (0..graph.len()).collect::<BTreeSet<NodeIndex>>();
    match expr {
        Expr::All => all(),
        Expr::Nothing => BTreeSet::new(),
        Expr::Term(m) => graph
            .nodes()
            .iter()
            .enumerate()
            .filter(|(_, n)| m.matches(n))
            .map(|(i, _)| i)
            .collect(),
        Expr::Not(e) => {
            let inner = eval(graph, e, kinds);
            all().difference(&inner).copied().collect()
        }
        Expr::And(items) => {
            let mut acc: Option<BTreeSet<NodeIndex>> = None;
            for e in items {
                let set = eval(graph, e, kinds);
                let next = match acc {
                    None => set,
                    Some(prev) => prev.intersection(&set).copied().collect(),
                };
                if next.is_empty() {
                    return next;
                }
                acc = Some(next);
            }
            acc.unwrap_or_else(all)
        }
        Expr::Or(items) => items.iter().flat_map(|e| eval(graph, e, kinds)).collect(),
        Expr::Lineage {
            inner,
            upstream,
            downstream,
        } => {
            let base = eval(graph, inner, kinds);
            let mut out = base.clone();
            for (direction, hops) in [
                (Direction::Upstream, upstream),
                (Direction::Downstream, downstream),
            ] {
                let Some(hops) = hops else { continue };
                out.extend(
                    graph
                        .walk(base.iter().copied(), direction, Some(kinds), hops.limit())
                        .into_iter()
                        .map(|(_, j)| j),
                );
            }
            out
        }
        Expr::Roots(e) | Expr::Sinks(e) => {
            let set = eval(graph, e, kinds);
            let direction = if matches!(expr, Expr::Roots(_)) {
                Direction::Upstream
            } else {
                Direction::Downstream
            };
            set.iter()
                .copied()
                .filter(|i| {
                    graph
                        .neighbors(*i, direction)
                        .iter()
                        .filter(|(_, k)| kinds.contains(k))
                        .all(|(j, _)| !set.contains(j))
                })
                .collect()
        }
    }
}

// -- Tokens ----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Open,
    Close,
    Word(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token {
    tok: Tok,
    /// Written right after the previous token, with no space between.
    glued: bool,
}

/// Words and parentheses; quoted text stays in its word (quotes kept).
fn tokenize(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut spaced = true;
    let flush = |current: &mut String, out: &mut Vec<Token>, spaced: &mut bool| {
        if !current.is_empty() {
            out.push(Token {
                tok: Tok::Word(std::mem::take(current)),
                glued: !*spaced,
            });
            *spaced = false;
        }
    };
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            c if quoted => current.push(c),
            c if c.is_whitespace() => {
                flush(&mut current, &mut out, &mut spaced);
                spaced = true;
            }
            '(' | ')' => {
                flush(&mut current, &mut out, &mut spaced);
                out.push(Token {
                    tok: if c == '(' { Tok::Open } else { Tok::Close },
                    glued: !spaced,
                });
                spaced = false;
            }
            c => current.push(c),
        }
    }
    flush(&mut current, &mut out, &mut spaced);
    out
}

// -- Parser ----------------------------------------------------------------

struct Parser<'r> {
    tokens: Vec<Token>,
    pos: usize,
    errors: Vec<String>,
    problems: Vec<String>,
    resolve: KindResolver<'r>,
}

/// A `-` or `!` written against a term negates it.
fn strip_negation(word: &str) -> (bool, &str) {
    word.strip_prefix(['-', '!'])
        .filter(|r| !r.is_empty())
        .map_or((false, word), |r| (true, r))
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_word(&self) -> Option<String> {
        match self.peek() {
            Some(Token {
                tok: Tok::Word(w), ..
            }) => Some(w.to_ascii_lowercase()),
            _ => None,
        }
    }

    fn at_end_of_group(&self) -> bool {
        matches!(
            self.peek(),
            None | Some(Token {
                tok: Tok::Close,
                ..
            })
        )
    }

    /// `a or b or …`
    fn or(&mut self) -> Expr {
        let mut alternatives = vec![self.and()];
        while matches!(self.peek_word().as_deref(), Some("or" | "|" | "||")) {
            self.pos += 1;
            let next = self.and();
            if next.is_none() || alternatives.last().is_some_and(Option::is_none) {
                self.errors
                    .push("`or` needs a selection on both sides".to_owned());
            }
            alternatives.push(next);
        }
        or(alternatives
            .into_iter()
            .map(|a| a.unwrap_or(Expr::Nothing))
            .collect())
    }

    /// `a and b`, `a b`; `None` when there is nothing before the next `or`
    /// or `)`.
    fn and(&mut self) -> Option<Expr> {
        let mut items = Vec::new();
        loop {
            if self.at_end_of_group() {
                break;
            }
            match self.peek_word().as_deref() {
                Some("or" | "|" | "||") => break,
                Some("and" | "&" | "&&") => {
                    self.pos += 1;
                    continue;
                }
                _ => {}
            }
            items.push(self.unary());
        }
        (!items.is_empty()).then(|| and(items))
    }

    /// `not a`, `! a`
    fn unary(&mut self) -> Expr {
        if matches!(self.peek_word().as_deref(), Some("not" | "!" | "-")) {
            self.pos += 1;
            if self.at_end_of_group() {
                self.errors
                    .push("`not` needs a selection after it".to_owned());
                return Expr::Nothing;
            }
            return not(self.unary());
        }
        self.primary()
    }

    /// A term, `( … )`, `roots( … )` / `sinks( … )`, with lineage operators
    /// around groups and calls.
    fn primary(&mut self) -> Expr {
        let Some(token) = self.peek().cloned() else {
            return Expr::Nothing;
        };
        let next_is_glued_open = matches!(
            self.tokens.get(self.pos + 1),
            Some(Token {
                tok: Tok::Open,
                glued: true
            })
        );
        match token.tok {
            Tok::Open => {
                self.pos += 1;
                let inner = self.group_body();
                self.with_suffix(inner)
            }
            Tok::Close => Expr::Nothing,
            Tok::Word(word) if next_is_glued_open => {
                // `+(`, `2+(`, `!(`, `roots(`, `+sinks(`, …
                let (negated, rest) = word
                    .strip_prefix(['-', '!'])
                    .map_or((false, word.as_str()), |r| (true, r));
                let (upstream, name) = graph_prefix(rest);
                if !name.is_empty() && !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    // A term written against a parenthesis: keep it a term.
                    self.pos += 1;
                    return self.term(&word);
                }
                self.pos += 2;
                let body = self.group_body();
                let inner = match name.to_ascii_lowercase().as_str() {
                    "" => body,
                    "roots" => Expr::Roots(Box::new(body)),
                    "sinks" => Expr::Sinks(Box::new(body)),
                    other => {
                        self.errors
                            .push(format!("unknown function `{other}()` (roots, sinks)"));
                        Expr::Nothing
                    }
                };
                let expr = self.with_suffix(lineage(inner, upstream, None));
                if negated { not(expr) } else { expr }
            }
            Tok::Word(word) => {
                self.pos += 1;
                self.term(&word)
            }
        }
    }

    /// After `(`: the expression and its `)`.
    fn group_body(&mut self) -> Expr {
        let inner = self.or();
        if matches!(
            self.peek(),
            Some(Token {
                tok: Tok::Close,
                ..
            })
        ) {
            self.pos += 1;
        } else {
            self.errors.push("missing `)`".to_owned());
        }
        inner
    }

    /// `)+`, `)+2` right after a group or call.
    fn with_suffix(&mut self, expr: Expr) -> Expr {
        if let Some(Token {
            tok: Tok::Word(w),
            glued: true,
        }) = self.peek()
            && let Some(hops) = suffix_only(w)
        {
            self.pos += 1;
            return match expr {
                Expr::Lineage {
                    inner, upstream, ..
                } => lineage(*inner, upstream, Some(hops)),
                other => lineage(other, None, Some(hops)),
            };
        }
        expr
    }

    fn term(&mut self, word: &str) -> Expr {
        let (negated, rest) = strip_negation(word);
        if rest == "*" {
            return if negated { Expr::Nothing } else { Expr::All };
        }
        let (upstream, rest) = graph_prefix(rest);
        let (rest, downstream) = graph_suffix(rest);
        let inner = self.matcher(rest);
        let expr = lineage(inner, upstream, downstream);
        if negated { not(expr) } else { expr }
    }

    fn kind(&self, value: &str) -> KindPattern {
        if value.contains(['*', '?']) {
            return KindPattern::Glob(value.to_owned());
        }
        KindPattern::Exact(
            (self.resolve)(value)
                .or_else(|| builtin_kind(value).map(str::to_owned))
                .unwrap_or_else(|| value.to_owned()),
        )
    }

    fn matcher(&mut self, text: &str) -> Expr {
        let Some((field, raw)) = text.split_once(':') else {
            let text = unquote(text);
            // `deploy/web`: a kind and a name.
            if let Some((kind, name)) = text.split_once('/')
                && !kind.is_empty()
                && !name.is_empty()
            {
                return and(vec![
                    Expr::Term(Matcher::Kind(self.kind(kind))),
                    Expr::Term(Matcher::Name(name.to_owned())),
                ]);
            }
            return Expr::Term(if text.contains(['*', '?']) {
                Matcher::Name(text)
            } else {
                Matcher::Substring(text.to_ascii_lowercase())
            });
        };
        let value = unquote(raw);
        let field = field.to_ascii_lowercase();
        Expr::Term(match field.as_str() {
            "kind" | "k" => Matcher::Kind(self.kind(&value)),
            "name" => Matcher::Name(value),
            "ns" | "namespace" => Matcher::Namespace(value),
            "label" | "l" => {
                if let Some((key, v)) = value.split_once("!=") {
                    Matcher::Label(unquote(key), Some((true, unquote(v))))
                } else if let Some((key, v)) = value.split_once('=') {
                    Matcher::Label(
                        unquote(key.trim_end_matches('=')),
                        Some((false, unquote(v.trim_start_matches('=')))),
                    )
                } else if let Some((key, v)) = value.split_once(':') {
                    // A label key never holds a colon: `label:a:b` is a typo.
                    self.problems
                        .push(format!("`label:{key}:{v}`: write it label:{key}={v}"));
                    return Expr::Nothing;
                } else {
                    Matcher::Label(value, None)
                }
            }
            "status" | "health" => Matcher::Status(match value.to_ascii_lowercase().as_str() {
                "ok" | "healthy" | "good" => StatusPattern::Health(Health::Ok),
                "progressing" => StatusPattern::Health(Health::Progressing),
                "warning" | "warn" | "degraded" => StatusPattern::Health(Health::Warning),
                "failed" | "failing" | "error" | "bad" => StatusPattern::Health(Health::Failed),
                "unknown" => StatusPattern::Health(Health::Unknown),
                "problem" | "problems" | "unhealthy" => StatusPattern::Problem,
                "" => {
                    self.problems
                        .push("`status:` needs a value (ok, failed, crashloop, …)".to_owned());
                    return Expr::Nothing;
                }
                other => StatusPattern::Text(other.to_owned()),
            }),
            "node" | "no" => Matcher::Node(value),
            "app" => Matcher::App(value),
            "restarts" => {
                if let Some(cmp) = parse_compare(&value) {
                    Matcher::Restarts(cmp)
                } else {
                    self.problems.push(format!(
                        "`restarts:{value}`: use a count (restarts:>3, restarts:<1, restarts:0)"
                    ));
                    return Expr::Nothing;
                }
            }
            _ => {
                self.problems
                    .push(format!("unknown filter `{field}:` (try {FIELDS})"));
                return Expr::Nothing;
            }
        })
    }
}

/// `>3`, `<1`, `=2`, `2`.
fn parse_compare(value: &str) -> Option<Compare> {
    let value = value.trim();
    let (make, rest): (fn(u32) -> Compare, &str) = match value.chars().next() {
        Some('>') => (Compare::More, &value[1..]),
        Some('<') => (Compare::Less, &value[1..]),
        _ => (Compare::Equal, value.strip_prefix('=').unwrap_or(value)),
    };
    rest.trim().parse().ok().map(make)
}

/// `+`, `+2`: a lineage suffix written on its own after `)`.
fn suffix_only(word: &str) -> Option<Hops> {
    if !word.is_empty() && word.chars().all(|c| c == '+') {
        return Some(Hops::Unlimited);
    }
    word.strip_prefix('+')
        .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        .and_then(|d| d.parse().ok())
        .map(Hops::Limited)
}

/// `+x` → everything upstream, `3+x` → three hops.
fn graph_prefix(token: &str) -> (Option<Hops>, &str) {
    let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
    let after_digits = &token[digits.len()..];
    if !digits.is_empty()
        && let Some(rest) = after_digits.strip_prefix('+')
    {
        return (digits.parse().ok().map(Hops::Limited), rest);
    }
    let pluses = token.chars().take_while(|c| *c == '+').count();
    if pluses > 0 {
        return (Some(Hops::Unlimited), &token[pluses..]);
    }
    (None, token)
}

/// `x+` → everything downstream, `x+3` → three hops.
fn graph_suffix(token: &str) -> (&str, Option<Hops>) {
    let digits: String = token
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect();
    let before_digits = &token[..token.len() - digits.len()];
    if !digits.is_empty()
        && let Some(rest) = before_digits.strip_suffix('+')
        && !rest.is_empty()
    {
        let n: String = digits.chars().rev().collect();
        return (rest, n.parse().ok().map(Hops::Limited));
    }
    let pluses = token.chars().rev().take_while(|c| *c == '+').count();
    if pluses > 0 && pluses < token.len() {
        return (&token[..token.len() - pluses], Some(Hops::Unlimited));
    }
    (token, None)
}

fn unquote(value: &str) -> String {
    value.trim().trim_matches('"').to_owned()
}
