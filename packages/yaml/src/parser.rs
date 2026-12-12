//! A recursive-descent YAML parser that builds `serde_json::Value`s.
//!
//! Positions are tracked per character; indentation is measured in
//! characters from the start of the line. Block structure is driven by
//! [`Parser::skip_to_next_content`], which leaves the parser on the first
//! character of the next content line and reports its column.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::Error;
use crate::scalar;

/// Deepest nesting of collections accepted before giving up.
const MAX_DEPTH: usize = 256;

/// Upper bound on the number of nodes copied by alias expansion, which guards
/// against exponential "billion laughs" documents.
const MAX_ALIAS_NODES: usize = 10_000_000;

/// A parsed document and the position where it starts.
pub struct Document {
    pub line: usize,
    pub column: usize,
    pub value: Value,
}

/// Parses every document in `input`.
pub fn parse(input: &str) -> Result<Vec<Document>, Error> {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut chars: Vec<char> = normalized.chars().collect();
    if chars.first() == Some(&'\u{feff}') {
        chars.remove(0);
    }
    Parser {
        chars,
        pos: 0,
        line: 0,
        col: 0,
        anchors: BTreeMap::new(),
        alias_nodes: 0,
        depth: 0,
    }
    .parse_stream()
}

#[derive(Clone, Copy)]
struct Mark {
    pos: usize,
    line: usize,
    col: usize,
}

/// Where a node appears, which decides what may start on the same line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// At the start of a document's first content line.
    Document,
    /// Right after a `---` marker.
    DocInline,
    /// After a block mapping's `:`.
    MapValue,
    /// After a block sequence's `-`.
    SeqItem,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chomp {
    Strip,
    Clip,
    Keep,
}

/// Node properties: an anchor and a tag (with where the tag was written).
#[derive(Default)]
struct Props {
    anchor: Option<String>,
    tag: Option<(String, Mark)>,
}

impl Props {
    const fn is_empty(&self) -> bool {
        self.anchor.is_none() && self.tag.is_none()
    }
}

/// The first node on a block line, before it is known to be a mapping key.
enum Candidate {
    /// The first line of a plain scalar.
    Plain(String),
    Quoted(String),
    Flow(Value),
    Alias(Value),
}

struct KeyNode {
    key: String,
    /// A plain `<<` key: the value is merged into the mapping.
    merge: bool,
}

struct FlowNode {
    value: Value,
    /// Quoted scalars and collections may be followed directly by `:`.
    json_like: bool,
    merge: bool,
}

/// Collects mapping entries, applying merge keys once the mapping is done so
/// that explicit keys win regardless of order.
#[derive(Default)]
struct MapBuilder {
    entries: Map<String, Value>,
    merges: Vec<Map<String, Value>>,
}

impl MapBuilder {
    fn insert(&mut self, key: KeyNode, value: Value, at: Mark) -> Result<(), Error> {
        if !key.merge {
            self.entries.insert(key.key, value);
            return Ok(());
        }
        let invalid = || {
            error_at(
                at,
                "a merge key ('<<') needs a mapping or a sequence of mappings",
            )
        };
        match value {
            Value::Object(map) => self.merges.push(map),
            Value::Array(items) => {
                for item in items {
                    match item {
                        Value::Object(map) => self.merges.push(map),
                        _ => return Err(invalid()),
                    }
                }
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }

    fn finish(self) -> Value {
        let mut entries = self.entries;
        for map in self.merges {
            for (key, value) in map {
                entries.entry(key).or_insert(value);
            }
        }
        Value::Object(entries)
    }
}

fn error_at(mark: Mark, message: impl Into<String>) -> Error {
    Error {
        line: mark.line + 1,
        column: mark.col + 1,
        message: message.into(),
    }
}

const fn is_blank_or_end(c: Option<char>) -> bool {
    matches!(c, None | Some(' ' | '\t' | '\n'))
}

const fn is_flow_indicator(c: Option<char>) -> bool {
    matches!(c, Some(',' | '[' | ']' | '{' | '}'))
}

const fn is_plain_start(c: char, next: Option<char>, flow: bool) -> bool {
    match c {
        ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|' | '>' | '\'' | '"' | '%'
        | '@' | '`' | ' ' | '\t' | '\n' => false,
        '-' | '?' | ':' => !(is_blank_or_end(next) || (flow && is_flow_indicator(next))),
        _ => true,
    }
}

/// The string a mapping key resolves to.
fn key_string(value: Value, at: Mark) -> Result<String, Error> {
    match value {
        Value::String(s) => Ok(s),
        Value::Null => Ok("null".to_owned()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Array(_) | Value::Object(_) => Err(error_at(
            at,
            "complex mapping keys (collections as keys) are not supported",
        )),
    }
}

fn count_nodes(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(count_nodes).sum::<usize>(),
        Value::Object(map) => 1 + map.values().map(count_nodes).sum::<usize>(),
        _ => 1,
    }
}

/// Maps `!<tag:yaml.org,2002:x>` to its `!!x` shorthand.
fn normalize_tag(tag: &str) -> String {
    let verbatim = tag
        .strip_prefix("!<")
        .and_then(|t| t.strip_suffix('>'))
        .unwrap_or(tag);
    verbatim
        .strip_prefix("tag:yaml.org,2002:")
        .map_or_else(|| verbatim.to_owned(), |name| format!("!!{name}"))
}

/// Applies a block scalar's folding rules to its content lines (`None` is an
/// empty line).
fn fold_lines(lines: &[Option<String>]) -> String {
    #[derive(PartialEq, Eq)]
    enum Kind {
        Normal,
        More,
    }
    let mut out = String::new();
    let mut prev: Option<Kind> = None;
    let mut empty = 0;
    for line in lines {
        let Some(text) = line else {
            empty += 1;
            continue;
        };
        let kind = if text.starts_with([' ', '\t']) {
            Kind::More
        } else {
            Kind::Normal
        };
        match prev {
            None => out.push_str(&"\n".repeat(empty)),
            Some(Kind::Normal) if kind == Kind::Normal => {
                if empty == 0 {
                    out.push(' ');
                } else {
                    out.push_str(&"\n".repeat(empty));
                }
            }
            Some(_) => out.push_str(&"\n".repeat(empty + 1)),
        }
        out.push_str(text);
        prev = Some(kind);
        empty = 0;
    }
    out
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
    anchors: BTreeMap<String, Value>,
    alias_nodes: usize,
    depth: usize,
}

// Low-level cursor helpers.
impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.chars.get(self.pos + n).copied()
    }

    fn advance(&mut self) {
        if let Some(c) = self.peek() {
            self.pos += 1;
            if c == '\n' {
                self.line += 1;
                self.col = 0;
            } else {
                self.col += 1;
            }
        }
    }

    fn advance_n(&mut self, n: usize) {
        for _ in 0..n {
            self.advance();
        }
    }

    const fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            line: self.line,
            col: self.col,
        }
    }

    const fn reset(&mut self, mark: Mark) {
        self.pos = mark.pos;
        self.line = mark.line;
        self.col = mark.col;
    }

    fn error(&self, message: impl Into<String>) -> Error {
        error_at(self.mark(), message)
    }

    fn icol(&self) -> isize {
        isize::try_from(self.col).unwrap_or(isize::MAX)
    }

    fn prev_is_blank(&self) -> bool {
        self.pos == 0 || matches!(self.chars[self.pos - 1], ' ' | '\t' | '\n')
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.advance();
        }
    }

    fn skip_comment(&mut self) {
        if self.peek() == Some('#') && self.prev_is_blank() {
            while !matches!(self.peek(), None | Some('\n')) {
                self.advance();
            }
        }
    }

    fn skip_flow_ws(&mut self) {
        loop {
            match self.peek() {
                Some(' ' | '\t' | '\n') => self.advance(),
                Some('#') if self.prev_is_blank() => self.skip_comment(),
                _ => return,
            }
        }
    }

    fn at_line_end_or_comment(&self) -> bool {
        match self.peek() {
            None | Some('\n') => true,
            Some('#') => self.prev_is_blank(),
            _ => false,
        }
    }

    fn at_seq_indicator(&self) -> bool {
        self.peek() == Some('-') && is_blank_or_end(self.peek_at(1))
    }

    /// At a `---` or `...` document marker.
    fn at_marker(&self) -> bool {
        if self.col != 0 {
            return false;
        }
        let c = self.peek();
        matches!(c, Some('-' | '.'))
            && self.peek_at(1) == c
            && self.peek_at(2) == c
            && is_blank_or_end(self.peek_at(3))
    }

    /// Whether everything before the cursor on this line is whitespace.
    fn at_line_start_ws(&self) -> bool {
        self.chars[self.pos - self.col..self.pos]
            .iter()
            .all(|c| matches!(c, ' ' | '\t'))
    }

    /// Consumes `:` + whitespace lookahead: leaves the cursor on a mapping
    /// value indicator if one follows on this line.
    fn at_mapping_indicator(&mut self) -> bool {
        let start = self.mark();
        self.skip_inline_ws();
        if self.peek() == Some(':') && is_blank_or_end(self.peek_at(1)) {
            true
        } else {
            self.reset(start);
            false
        }
    }

    fn at_flow_colon(&self, json_like: bool) -> bool {
        self.peek() == Some(':')
            && (json_like || is_blank_or_end(self.peek_at(1)) || is_flow_indicator(self.peek_at(1)))
    }

    fn reject_complex_key(&self) -> Result<(), Error> {
        if self.peek() == Some('?') && is_blank_or_end(self.peek_at(1)) {
            return Err(self.error("complex mapping keys ('?') are not supported"));
        }
        Ok(())
    }

    fn descend(&mut self) -> Result<(), Error> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.error("maximum nesting depth exceeded"));
        }
        Ok(())
    }
}

// Line structure.
impl Parser {
    /// Finishes the current line (which may only hold whitespace and a
    /// comment), skips blank and comment lines, and stops on the first
    /// character of the next content line, returning its column. Returns
    /// `None` at the end of input or at a document marker. Calling it again
    /// at that position is a no-op.
    fn skip_to_next_content(&mut self) -> Result<Option<usize>, Error> {
        if !self.at_line_start_ws() {
            self.skip_inline_ws();
            self.skip_comment();
            match self.peek() {
                None => return Ok(None),
                Some('\n') => self.advance(),
                Some(_) => return Err(self.error("unexpected content after node")),
            }
        }
        self.skip_blank_lines()
    }

    fn skip_blank_lines(&mut self) -> Result<Option<usize>, Error> {
        loop {
            while self.peek() == Some(' ') {
                self.advance();
            }
            match self.peek() {
                None => return Ok(None),
                Some('\n') => self.advance(),
                Some('#') => self.skip_comment(),
                Some('\t') => {
                    let tab = self.mark();
                    self.skip_inline_ws();
                    if !self.at_line_end_or_comment() {
                        return Err(error_at(tab, "tabs are not allowed in indentation"));
                    }
                }
                Some(_) => {
                    if self.at_marker() {
                        return Ok(None);
                    }
                    return Ok(Some(self.col));
                }
            }
        }
    }

    fn skip_line(&mut self) {
        while !matches!(self.peek(), None | Some('\n')) {
            self.advance();
        }
    }

    fn expect_line_end(&mut self) -> Result<(), Error> {
        self.skip_inline_ws();
        self.skip_comment();
        if matches!(self.peek(), None | Some('\n')) {
            Ok(())
        } else {
            Err(self.error("unexpected content after document marker"))
        }
    }

    fn parse_stream(mut self) -> Result<Vec<Document>, Error> {
        let mut docs = Vec::new();
        loop {
            let mut directives = false;
            loop {
                self.skip_blank_lines()?;
                if self.col == 0 && self.peek() == Some('%') {
                    directives = true;
                    self.skip_line();
                } else {
                    break;
                }
            }
            if self.peek().is_none() {
                if directives {
                    return Err(self.error("expected '---' after directives"));
                }
                return Ok(docs);
            }
            let start = self.mark();
            if self.at_marker() && self.peek() == Some('.') {
                self.advance_n(3);
                self.expect_line_end()?;
                continue;
            }
            let value = if self.at_marker() {
                self.advance_n(3);
                self.parse_node(-1, Ctx::DocInline)?
            } else if directives {
                return Err(self.error("expected '---' after directives"));
            } else {
                self.parse_node(-1, Ctx::Document)?
            };
            if self.skip_to_next_content()?.is_some() {
                return Err(self.error("unexpected content after the document's root node"));
            }
            docs.push(Document {
                line: start.line + 1,
                column: start.col + 1,
                value,
            });
            if self.at_marker() && self.peek() == Some('.') {
                self.advance_n(3);
                self.expect_line_end()?;
            }
        }
    }
}

// Block structure.
impl Parser {
    /// Parses the node that follows an indicator (or starts a document).
    /// `parent` is the indentation of the enclosing block collection.
    fn parse_node(&mut self, parent: isize, ctx: Ctx) -> Result<Value, Error> {
        self.descend()?;
        let result = self.parse_node_inner(parent, ctx);
        self.depth -= 1;
        result
    }

    fn parse_node_inner(&mut self, parent: isize, ctx: Ctx) -> Result<Value, Error> {
        self.skip_inline_ws();
        let start = self.mark();
        let props = self.parse_props(false)?;
        if self.at_line_end_or_comment() {
            // The node (if any) is on a following line; these properties
            // belong to it as a whole.
            if let Some(col) = self.skip_to_next_content()? {
                let col = isize::try_from(col).unwrap_or(isize::MAX);
                let compact_seq = ctx == Ctx::MapValue && col == parent && self.at_seq_indicator();
                if col > parent || compact_seq {
                    return self.parse_block_at(parent, props, true);
                }
            }
            return self.empty_node(props);
        }
        self.reset(start);
        let allow_compound = matches!(ctx, Ctx::Document | Ctx::SeqItem);
        self.parse_block_at(parent, Props::default(), allow_compound)
    }

    fn empty_node(&mut self, props: Props) -> Result<Value, Error> {
        let value = Self::resolve_scalar(String::new(), true, props.tag.as_ref())?;
        Ok(self.finish(props.anchor, value))
    }

    /// Parses the block node starting at the cursor. `outer` holds properties
    /// written on an earlier line; `allow_compound` permits block sequences
    /// and mappings to start here.
    fn parse_block_at(
        &mut self,
        parent: isize,
        outer: Props,
        allow_compound: bool,
    ) -> Result<Value, Error> {
        let col = self.icol();
        if self.at_seq_indicator() {
            if !allow_compound {
                return Err(self.error("block sequence entries are not allowed in this context"));
            }
            let seq = self.parse_block_seq(col)?;
            return Ok(self.finish(outer.anchor, seq));
        }
        self.reject_complex_key()?;
        let inline = self.parse_props(false)?;
        if self.at_line_end_or_comment() || matches!(self.peek(), Some('|' | '>')) {
            let tag = inline.tag.or(outer.tag);
            let value = if self.at_line_end_or_comment() {
                Self::resolve_scalar(String::new(), true, tag.as_ref())?
            } else {
                let text = self.parse_block_scalar(parent)?;
                Self::resolve_scalar(text, false, tag.as_ref())?
            };
            let value = self.finish(inline.anchor, value);
            return Ok(self.finish(outer.anchor, value));
        }
        let start = self.mark();
        let candidate = self.parse_candidate()?;
        if self.line == start.line && self.at_mapping_indicator() {
            if !allow_compound {
                return Err(self.error("mapping values are not allowed in this context"));
            }
            let key = self.candidate_to_key(candidate, inline, start)?;
            let map = self.parse_block_map(col, key)?;
            return Ok(self.finish(outer.anchor, map));
        }
        let value = match candidate {
            Candidate::Plain(first) => {
                let text = self.continue_plain(first, parent);
                let tag = inline.tag.as_ref().or(outer.tag.as_ref());
                Self::resolve_scalar(text, true, tag)?
            }
            Candidate::Quoted(text) => {
                let tag = inline.tag.as_ref().or(outer.tag.as_ref());
                Self::resolve_scalar(text, false, tag)?
            }
            Candidate::Flow(value) => value,
            Candidate::Alias(value) => {
                if !inline.is_empty() {
                    return Err(error_at(start, "an alias cannot have properties"));
                }
                value
            }
        };
        let value = self.finish(inline.anchor, value);
        Ok(self.finish(outer.anchor, value))
    }

    fn parse_block_seq(&mut self, indent: isize) -> Result<Value, Error> {
        let mut items = Vec::new();
        loop {
            self.advance(); // '-'
            items.push(self.parse_node(indent, Ctx::SeqItem)?);
            let Some(col) = self.skip_to_next_content()? else {
                break;
            };
            let col = isize::try_from(col).unwrap_or(isize::MAX);
            if col > indent {
                return Err(self.error("bad indentation of a sequence entry"));
            }
            if col < indent || !self.at_seq_indicator() {
                break;
            }
        }
        Ok(Value::Array(items))
    }

    fn parse_block_map(&mut self, indent: isize, first: KeyNode) -> Result<Value, Error> {
        let mut map = MapBuilder::default();
        let mut key = first;
        loop {
            let at = self.mark();
            self.advance(); // ':'
            let value = self.parse_node(indent, Ctx::MapValue)?;
            map.insert(key, value, at)?;
            let Some(col) = self.skip_to_next_content()? else {
                break;
            };
            let col = isize::try_from(col).unwrap_or(isize::MAX);
            if col < indent {
                break;
            }
            if col > indent {
                return Err(self.error("bad indentation of a mapping entry"));
            }
            key = self.parse_block_key()?;
        }
        Ok(map.finish())
    }

    fn parse_block_key(&mut self) -> Result<KeyNode, Error> {
        if self.at_seq_indicator() {
            return Err(self.error("expected a mapping key, found a sequence entry"));
        }
        self.reject_complex_key()?;
        let props = self.parse_props(false)?;
        let start = self.mark();
        let candidate = self.parse_candidate()?;
        if self.line != start.line || !self.at_mapping_indicator() {
            return Err(self.error("expected ':' after a mapping key"));
        }
        self.candidate_to_key(candidate, props, start)
    }

    fn parse_candidate(&mut self) -> Result<Candidate, Error> {
        match self.peek() {
            Some('[' | '{') => Ok(Candidate::Flow(self.parse_flow_collection()?)),
            Some('"') => Ok(Candidate::Quoted(self.parse_double_quoted()?)),
            Some('\'') => Ok(Candidate::Quoted(self.parse_single_quoted()?)),
            Some('*') => Ok(Candidate::Alias(self.parse_alias()?)),
            Some(c) if is_plain_start(c, self.peek_at(1), false) => {
                Ok(Candidate::Plain(self.read_plain_line(false)))
            }
            None => Err(self.error("unexpected end of input")),
            Some('\n') => Err(self.error("unexpected end of line")),
            Some(c) => Err(self.error(format!("unexpected character '{c}'"))),
        }
    }

    fn candidate_to_key(
        &mut self,
        candidate: Candidate,
        props: Props,
        at: Mark,
    ) -> Result<KeyNode, Error> {
        let tag = props.tag.as_ref();
        let (value, merge) = match candidate {
            Candidate::Plain(text) => {
                let merge = text == "<<" && tag.is_none();
                (Self::resolve_scalar(text, true, tag)?, merge)
            }
            Candidate::Quoted(text) => (Self::resolve_scalar(text, false, tag)?, false),
            Candidate::Alias(value) => {
                if !props.is_empty() {
                    return Err(error_at(at, "an alias cannot have properties"));
                }
                (value, false)
            }
            Candidate::Flow(_) => {
                return Err(error_at(
                    at,
                    "complex mapping keys (collections as keys) are not supported",
                ));
            }
        };
        let value = self.finish(props.anchor, value);
        Ok(KeyNode {
            key: key_string(value, at)?,
            merge,
        })
    }

    /// Records the node under its anchor, if it has one.
    fn finish(&mut self, anchor: Option<String>, value: Value) -> Value {
        if let Some(name) = anchor {
            self.anchors.insert(name, value.clone());
        }
        value
    }
}

// Properties and aliases.
impl Parser {
    fn parse_props(&mut self, flow: bool) -> Result<Props, Error> {
        let mut props = Props::default();
        loop {
            let start = self.mark();
            match self.peek() {
                Some('&') => {
                    if props.anchor.is_some() {
                        return Err(self.error("a node can have only one anchor"));
                    }
                    self.advance();
                    let name = self.read_anchor_name();
                    if name.is_empty() {
                        return Err(error_at(start, "expected an anchor name after '&'"));
                    }
                    props.anchor = Some(name);
                }
                Some('!') => {
                    if props.tag.is_some() {
                        return Err(self.error("a node can have only one tag"));
                    }
                    let tag = self.read_tag(flow)?;
                    props.tag = Some((tag, start));
                }
                _ => return Ok(props),
            }
            if flow {
                self.skip_flow_ws();
            } else {
                self.skip_inline_ws();
            }
        }
    }

    fn read_anchor_name(&mut self) -> String {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if is_blank_or_end(Some(c))
                || is_flow_indicator(Some(c))
                || (c == ':' && is_blank_or_end(self.peek_at(1)))
            {
                break;
            }
            name.push(c);
            self.advance();
        }
        name
    }

    fn read_tag(&mut self, flow: bool) -> Result<String, Error> {
        let start = self.mark();
        self.advance(); // '!'
        let mut tag = String::from("!");
        if self.peek() == Some('<') {
            loop {
                match self.peek() {
                    None | Some('\n') => {
                        return Err(error_at(start, "unterminated verbatim tag"));
                    }
                    Some('>') => {
                        tag.push('>');
                        self.advance();
                        return Ok(tag);
                    }
                    Some(c) => {
                        tag.push(c);
                        self.advance();
                    }
                }
            }
        }
        while let Some(c) = self.peek() {
            if is_blank_or_end(Some(c)) || (flow && is_flow_indicator(Some(c))) {
                break;
            }
            tag.push(c);
            self.advance();
        }
        Ok(tag)
    }

    fn parse_alias(&mut self) -> Result<Value, Error> {
        let start = self.mark();
        self.advance(); // '*'
        let name = self.read_anchor_name();
        if name.is_empty() {
            return Err(error_at(start, "expected an alias name after '*'"));
        }
        let value = self
            .anchors
            .get(&name)
            .cloned()
            .ok_or_else(|| error_at(start, format!("unknown anchor '{name}'")))?;
        self.alias_nodes = self.alias_nodes.saturating_add(count_nodes(&value));
        if self.alias_nodes > MAX_ALIAS_NODES {
            return Err(error_at(start, "too many nodes expanded through aliases"));
        }
        Ok(value)
    }

    fn resolve_scalar(
        text: String,
        plain: bool,
        tag: Option<&(String, Mark)>,
    ) -> Result<Value, Error> {
        let Some((tag, at)) = tag else {
            return Ok(if plain {
                scalar::resolve_plain(&text)
            } else {
                Value::String(text)
            });
        };
        let invalid = |kind: &str| error_at(*at, format!("invalid {kind} value '{text}'"));
        match normalize_tag(tag).as_str() {
            "!" | "!!str" => Ok(Value::String(text)),
            "!!null" if scalar::is_null(&text) => Ok(Value::Null),
            "!!null" => Err(invalid("!!null")),
            "!!bool" => scalar::parse_bool(&text)
                .map(Value::Bool)
                .ok_or_else(|| invalid("!!bool")),
            "!!int" => match scalar::parse_int(&text) {
                Some(value @ Value::Number(_)) => Ok(value),
                _ => Err(invalid("!!int")),
            },
            "!!float" => scalar::parse_float(&text).ok_or_else(|| invalid("!!float")),
            "!!binary" => Ok(Value::String(
                text.chars().filter(|c| !c.is_whitespace()).collect(),
            )),
            _ if plain => Ok(scalar::resolve_plain(&text)),
            _ => Ok(Value::String(text)),
        }
    }
}

// Scalars.
impl Parser {
    /// Reads one line of a plain scalar, stopping before `: `, ` #`, the end
    /// of the line and (in flow context) flow indicators.
    fn read_plain_line(&mut self, flow: bool) -> String {
        let mut text = String::new();
        while let Some(c) = self.peek() {
            let next = self.peek_at(1);
            let stop = match c {
                '\n' => true,
                ':' => is_blank_or_end(next) || (flow && is_flow_indicator(next)),
                '#' => self.prev_is_blank(),
                ',' | '[' | ']' | '{' | '}' => flow,
                _ => false,
            };
            if stop {
                break;
            }
            text.push(c);
            self.advance();
        }
        let trimmed = text.trim_end_matches([' ', '\t']).len();
        text.truncate(trimmed);
        text
    }

    /// Extends a block plain scalar with continuation lines indented past
    /// `parent`, folding line breaks.
    fn continue_plain(&mut self, first: String, parent: isize) -> String {
        let mut text = first;
        loop {
            let save = self.mark();
            self.skip_inline_ws();
            if self.peek() != Some('\n') {
                self.reset(save);
                return text;
            }
            self.advance();
            let mut empty = 0;
            let line = loop {
                let mut spaces = 0;
                while self.peek_at(spaces) == Some(' ') {
                    spaces += 1;
                }
                let indented = isize::try_from(spaces).unwrap_or(isize::MAX) > parent;
                let line_start = self.mark();
                self.advance_n(spaces);
                self.skip_inline_ws();
                match self.peek() {
                    Some('\n') => {
                        self.advance();
                        empty += 1;
                    }
                    None | Some('#') => break None,
                    Some(_) => {
                        let at_marker = {
                            let here = self.mark();
                            self.reset(line_start);
                            let marker = self.at_marker();
                            self.reset(here);
                            marker
                        };
                        if !indented || at_marker {
                            break None;
                        }
                        let line = self.read_plain_line(false);
                        break if line.is_empty() { None } else { Some(line) };
                    }
                }
            };
            let Some(line) = line else {
                self.reset(save);
                return text;
            };
            if empty == 0 {
                text.push(' ');
            } else {
                text.push_str(&"\n".repeat(empty));
            }
            text.push_str(&line);
        }
    }

    /// Reads a flow plain scalar, which may span lines.
    fn read_plain_flow(&mut self) -> String {
        let mut text = self.read_plain_line(true);
        loop {
            let save = self.mark();
            self.skip_inline_ws();
            if self.peek() != Some('\n') {
                self.reset(save);
                return text;
            }
            let mut breaks = 0;
            while matches!(self.peek(), Some(' ' | '\t' | '\n')) {
                if self.peek() == Some('\n') {
                    breaks += 1;
                }
                self.advance();
            }
            let line = match self.peek() {
                Some(c) if is_plain_start(c, self.peek_at(1), true) || c == '-' => {
                    self.read_plain_line(true)
                }
                _ => String::new(),
            };
            if line.is_empty() {
                self.reset(save);
                return text;
            }
            if breaks == 1 {
                text.push(' ');
            } else {
                text.push_str(&"\n".repeat(breaks - 1));
            }
            text.push_str(&line);
        }
    }

    /// Handles a line break inside a quoted scalar: a single break folds to a
    /// space (nothing if escaped), each empty line becomes `\n`, and leading
    /// whitespace on the continuation line is dropped.
    fn fold_quoted_break(&mut self, out: &mut String, escaped: bool) -> Result<(), Error> {
        self.advance(); // '\n'
        let mut empty = 0;
        loop {
            self.skip_inline_ws();
            if self.peek() == Some('\n') {
                self.advance();
                empty += 1;
            } else {
                break;
            }
        }
        if self.at_marker() {
            return Err(self.error("document marker inside a quoted scalar"));
        }
        if empty > 0 {
            out.push_str(&"\n".repeat(empty));
        } else if !escaped {
            out.push(' ');
        }
        Ok(())
    }

    /// Pushes a run of spaces/tabs unless it ends the line (where folding
    /// trims it).
    fn quoted_whitespace(&mut self, out: &mut String) {
        let mut run = String::new();
        while let Some(c @ (' ' | '\t')) = self.peek() {
            run.push(c);
            self.advance();
        }
        if self.peek() != Some('\n') {
            out.push_str(&run);
        }
    }

    fn parse_single_quoted(&mut self) -> Result<String, Error> {
        let start = self.mark();
        self.advance(); // '\''
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(error_at(start, "unterminated single-quoted scalar")),
                Some('\'') if self.peek_at(1) == Some('\'') => {
                    out.push('\'');
                    self.advance_n(2);
                }
                Some('\'') => {
                    self.advance();
                    return Ok(out);
                }
                Some('\n') => self.fold_quoted_break(&mut out, false)?,
                Some(' ' | '\t') => self.quoted_whitespace(&mut out),
                Some(c) => {
                    out.push(c);
                    self.advance();
                }
            }
        }
    }

    fn parse_double_quoted(&mut self) -> Result<String, Error> {
        let start = self.mark();
        self.advance(); // '"'
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(error_at(start, "unterminated double-quoted scalar")),
                Some('"') => {
                    self.advance();
                    return Ok(out);
                }
                Some('\\') => self.parse_escape(&mut out, start)?,
                Some('\n') => self.fold_quoted_break(&mut out, false)?,
                Some(' ' | '\t') => self.quoted_whitespace(&mut out),
                Some(c) => {
                    out.push(c);
                    self.advance();
                }
            }
        }
    }

    fn parse_escape(&mut self, out: &mut String, start: Mark) -> Result<(), Error> {
        let at = self.mark();
        self.advance(); // '\\'
        let Some(c) = self.peek() else {
            return Err(error_at(start, "unterminated double-quoted scalar"));
        };
        if c == '\n' {
            return self.fold_quoted_break(out, true);
        }
        self.advance();
        let decoded = match c {
            '0' => '\0',
            'a' => '\x07',
            'b' => '\x08',
            't' | '\t' => '\t',
            'n' => '\n',
            'v' => '\x0b',
            'f' => '\x0c',
            'r' => '\r',
            'e' => '\x1b',
            ' ' => ' ',
            '"' => '"',
            '/' => '/',
            '\\' => '\\',
            'N' => '\u{85}',
            '_' => '\u{a0}',
            'L' => '\u{2028}',
            'P' => '\u{2029}',
            'x' => self.parse_hex_escape(2, at)?,
            'u' => self.parse_hex_escape(4, at)?,
            'U' => self.parse_hex_escape(8, at)?,
            _ => return Err(error_at(at, format!("invalid escape sequence '\\{c}'"))),
        };
        out.push(decoded);
        Ok(())
    }

    fn read_hex(&mut self, digits: usize, at: Mark) -> Result<u32, Error> {
        let mut code = 0u32;
        for _ in 0..digits {
            let digit = self
                .peek()
                .and_then(|c| c.to_digit(16))
                .ok_or_else(|| error_at(at, format!("expected {digits} hex digits in escape")))?;
            code = code * 16 + digit;
            self.advance();
        }
        Ok(code)
    }

    fn parse_hex_escape(&mut self, digits: usize, at: Mark) -> Result<char, Error> {
        let mut code = self.read_hex(digits, at)?;
        if digits == 4 && (0xD800..0xDC00).contains(&code) {
            // A UTF-16 surrogate pair spelled as two `\u` escapes.
            if self.peek() == Some('\\') && self.peek_at(1) == Some('u') {
                self.advance_n(2);
                let low = self.read_hex(4, at)?;
                if (0xDC00..0xE000).contains(&low) {
                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                }
            }
        }
        char::from_u32(code).ok_or_else(|| {
            error_at(
                at,
                format!("invalid unicode code point {code:#x} in escape"),
            )
        })
    }

    fn parse_block_scalar(&mut self, parent: isize) -> Result<String, Error> {
        let literal = self.peek() == Some('|');
        self.advance();
        let mut chomp = None;
        let mut explicit: Option<usize> = None;
        loop {
            match self.peek() {
                Some(c @ ('-' | '+')) if chomp.is_none() => {
                    chomp = Some(if c == '-' { Chomp::Strip } else { Chomp::Keep });
                }
                Some(c @ '1'..='9') if explicit.is_none() => {
                    explicit = c.to_digit(10).and_then(|d| usize::try_from(d).ok());
                }
                Some('0') => {
                    return Err(self.error("indentation indicator must be between 1 and 9"));
                }
                _ => break,
            }
            self.advance();
        }
        let chomp = chomp.unwrap_or(Chomp::Clip);
        self.skip_inline_ws();
        self.skip_comment();
        match self.peek() {
            None => {}
            Some('\n') => self.advance(),
            Some(_) => return Err(self.error("unexpected content after block scalar header")),
        }
        let base = usize::try_from(parent).unwrap_or(0);
        let indent = explicit.map(|n| base + n);
        let (lines, last_break) = self.read_block_lines(indent, parent);
        let Some(last) = lines.iter().rposition(Option::is_some) else {
            return Ok(if chomp == Chomp::Keep {
                "\n".repeat(lines.len())
            } else {
                String::new()
            });
        };
        let trailing = lines.len() - last - 1;
        let content = &lines[..=last];
        let mut out = if literal {
            content
                .iter()
                .map(|line| line.as_deref().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            fold_lines(content)
        };
        match chomp {
            Chomp::Strip => {}
            Chomp::Clip => {
                if last_break {
                    out.push('\n');
                }
            }
            Chomp::Keep => {
                if last_break {
                    out.push('\n');
                }
                out.push_str(&"\n".repeat(trailing));
            }
        }
        Ok(out)
    }

    /// Reads a block scalar's lines (`None` for empty lines) and whether the
    /// last content line ended with a line break.
    fn read_block_lines(
        &mut self,
        mut indent: Option<usize>,
        parent: isize,
    ) -> (Vec<Option<String>>, bool) {
        let mut lines = Vec::new();
        let mut last_break = true;
        while self.peek().is_some() && !self.at_marker() {
            let mut spaces = 0;
            while self.peek_at(spaces) == Some(' ') {
                spaces += 1;
            }
            let blank = matches!(self.peek_at(spaces), None | Some('\n'));
            let ind = match indent {
                Some(ind) => ind,
                None if blank => spaces,
                None => {
                    if isize::try_from(spaces).unwrap_or(isize::MAX) <= parent {
                        break;
                    }
                    indent = Some(spaces);
                    spaces
                }
            };
            if blank && (spaces <= ind || indent.is_none()) {
                self.advance_n(spaces);
                self.advance();
                lines.push(None);
                continue;
            }
            if spaces < ind {
                break;
            }
            self.advance_n(ind);
            let mut text = String::new();
            while let Some(c) = self.peek() {
                if c == '\n' {
                    break;
                }
                text.push(c);
                self.advance();
            }
            last_break = self.peek() == Some('\n');
            self.advance();
            lines.push(Some(text));
        }
        (lines, last_break)
    }
}

// Flow collections.
impl Parser {
    fn parse_flow_collection(&mut self) -> Result<Value, Error> {
        let start = self.mark();
        let open = self.peek();
        self.advance();
        if open == Some('[') {
            self.parse_flow_seq(start)
        } else {
            self.parse_flow_map(start)
        }
    }

    fn parse_flow_node(&mut self) -> Result<FlowNode, Error> {
        self.descend()?;
        let result = self.parse_flow_node_inner();
        self.depth -= 1;
        result
    }

    fn parse_flow_node_inner(&mut self) -> Result<FlowNode, Error> {
        self.skip_flow_ws();
        let props = self.parse_props(true)?;
        let start = self.mark();
        let tag = props.tag.as_ref();
        let (value, json_like, merge) = match self.peek() {
            None => return Err(self.error("unexpected end of input in a flow collection")),
            Some('[' | '{') => (self.parse_flow_collection()?, true, false),
            Some('"') => {
                let text = self.parse_double_quoted()?;
                (Self::resolve_scalar(text, false, tag)?, true, false)
            }
            Some('\'') => {
                let text = self.parse_single_quoted()?;
                (Self::resolve_scalar(text, false, tag)?, true, false)
            }
            Some('*') => {
                if !props.is_empty() {
                    return Err(error_at(start, "an alias cannot have properties"));
                }
                (self.parse_alias()?, false, false)
            }
            Some(',' | ']' | '}') if !props.is_empty() => (
                Self::resolve_scalar(String::new(), true, tag)?,
                false,
                false,
            ),
            Some(':') if !props.is_empty() && self.at_flow_colon(false) => (
                Self::resolve_scalar(String::new(), true, tag)?,
                false,
                false,
            ),
            Some(c) if is_plain_start(c, self.peek_at(1), true) => {
                let text = self.read_plain_flow();
                let merge = text == "<<" && tag.is_none();
                (Self::resolve_scalar(text, true, tag)?, false, merge)
            }
            Some(c) => {
                return Err(self.error(format!("unexpected character '{c}' in a flow collection")));
            }
        };
        let value = self.finish(props.anchor, value);
        Ok(FlowNode {
            value,
            json_like,
            merge,
        })
    }

    fn parse_flow_seq(&mut self, start: Mark) -> Result<Value, Error> {
        let mut items = Vec::new();
        loop {
            self.skip_flow_ws();
            match self.peek() {
                None => return Err(error_at(start, "unterminated flow sequence")),
                Some(']') => {
                    self.advance();
                    return Ok(Value::Array(items));
                }
                _ => {}
            }
            self.reject_complex_key()?;
            let key_at = self.mark();
            let node = self.parse_flow_node()?;
            self.skip_flow_ws();
            if self.at_flow_colon(node.json_like) {
                // A single-pair mapping: `[key: value]`.
                self.advance();
                self.skip_flow_ws();
                let value = if matches!(self.peek(), Some(',' | ']')) {
                    Value::Null
                } else {
                    self.parse_flow_node()?.value
                };
                let mut pair = Map::new();
                pair.insert(key_string(node.value, key_at)?, value);
                items.push(Value::Object(pair));
                self.skip_flow_ws();
            } else {
                items.push(node.value);
            }
            match self.peek() {
                Some(',') => self.advance(),
                Some(']') => {}
                None => return Err(error_at(start, "unterminated flow sequence")),
                Some(_) => return Err(self.error("expected ',' or ']' in a flow sequence")),
            }
        }
    }

    fn parse_flow_map(&mut self, start: Mark) -> Result<Value, Error> {
        let mut map = MapBuilder::default();
        loop {
            self.skip_flow_ws();
            match self.peek() {
                None => return Err(error_at(start, "unterminated flow mapping")),
                Some('}') => {
                    self.advance();
                    return Ok(map.finish());
                }
                _ => {}
            }
            self.reject_complex_key()?;
            let key_at = self.mark();
            let node = self.parse_flow_node()?;
            self.skip_flow_ws();
            let colon = self.mark();
            let value = if self.at_flow_colon(node.json_like) {
                self.advance();
                self.skip_flow_ws();
                if matches!(self.peek(), Some(',' | '}')) {
                    Value::Null
                } else {
                    self.parse_flow_node()?.value
                }
            } else {
                Value::Null
            };
            let key = KeyNode {
                key: key_string(node.value, key_at)?,
                merge: node.merge,
            };
            map.insert(key, value, colon)?;
            self.skip_flow_ws();
            match self.peek() {
                Some(',') => self.advance(),
                Some('}') => {}
                None => return Err(error_at(start, "unterminated flow mapping")),
                Some(_) => return Err(self.error("expected ',' or '}' in a flow mapping")),
            }
        }
    }
}
