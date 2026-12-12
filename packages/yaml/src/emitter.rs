//! A block-style YAML emitter that lays documents out the way kubectl does.

use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::scalar;

/// How a mapping's keys are ordered.
#[derive(Clone, Copy)]
enum Order {
    /// A Kubernetes object: `apiVersion`, `kind`, `metadata`, `spec`,
    /// `status`, `data`, then the rest sorted.
    Object,
    /// An object's `metadata`: `name`, `namespace`, then the rest sorted.
    Metadata,
    Sorted,
}

const OBJECT_KEYS: &[&str] = &["apiVersion", "kind", "metadata", "spec", "status", "data"];
const METADATA_KEYS: &[&str] = &["name", "namespace"];

pub fn to_string(value: &Value) -> String {
    let mut out = String::new();
    match value {
        Value::Object(map) if !map.is_empty() => emit_map(&mut out, map, 0, false, Order::Object),
        Value::Array(items) if !items.is_empty() => emit_seq(&mut out, items, 0, false),
        _ => emit_scalar(&mut out, value, 2),
    }
    out
}

fn ordered(map: &Map<String, Value>, order: Order) -> Vec<(&String, &Value)> {
    let first = match order {
        Order::Object => OBJECT_KEYS,
        Order::Metadata => METADATA_KEYS,
        Order::Sorted => &[],
    };
    let mut entries: Vec<_> = first
        .iter()
        .filter_map(|key| map.get_key_value(*key))
        .collect();
    entries.extend(map.iter().filter(|(key, _)| !first.contains(&key.as_str())));
    entries
}

/// Mappings that look like Kubernetes objects (list items, embedded
/// objects) get object order; everything else is sorted.
fn order_of(map: &Map<String, Value>) -> Order {
    if map.contains_key("apiVersion") && map.contains_key("kind") {
        Order::Object
    } else {
        Order::Sorted
    }
}

fn push_indent(out: &mut String, indent: usize) {
    out.extend(std::iter::repeat_n(' ', indent));
}

/// Writes a mapping at `indent`. With `inline_first`, the first entry
/// continues the current line (after a sequence's `- `).
fn emit_map(
    out: &mut String,
    map: &Map<String, Value>,
    indent: usize,
    inline_first: bool,
    order: Order,
) {
    for (i, (key, value)) in ordered(map, order).into_iter().enumerate() {
        if i > 0 || !inline_first {
            push_indent(out, indent);
        }
        if needs_quotes(key, true) {
            push_double_quoted(out, key);
        } else {
            out.push_str(key);
        }
        out.push(':');
        match value {
            Value::Object(child) if !child.is_empty() => {
                out.push('\n');
                let order = if key == "metadata" {
                    Order::Metadata
                } else {
                    order_of(child)
                };
                emit_map(out, child, indent + 2, false, order);
            }
            Value::Array(items) if !items.is_empty() => {
                // kubectl style: the sequence's dashes line up with the key.
                out.push('\n');
                emit_seq(out, items, indent, false);
            }
            _ => {
                out.push(' ');
                emit_scalar(out, value, indent + 2);
            }
        }
    }
}

fn emit_seq(out: &mut String, items: &[Value], indent: usize, inline_first: bool) {
    for (i, item) in items.iter().enumerate() {
        if i > 0 || !inline_first {
            push_indent(out, indent);
        }
        out.push_str("- ");
        match item {
            Value::Object(map) if !map.is_empty() => {
                emit_map(out, map, indent + 2, true, order_of(map));
            }
            Value::Array(inner) if !inner.is_empty() => emit_seq(out, inner, indent + 2, true),
            _ => emit_scalar(out, item, indent + 2),
        }
    }
}

/// Writes a scalar (or empty collection) and its line break. Literal block
/// content goes at `block_indent`.
fn emit_scalar(out: &mut String, value: &Value, block_indent: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let _ = write!(out, "{n}");
        }
        Value::String(s) => {
            if push_literal(out, s, block_indent) {
                return;
            }
            if needs_quotes(s, false) {
                push_double_quoted(out, s);
            } else {
                out.push_str(s);
            }
        }
        Value::Array(_) => out.push_str("[]"),
        Value::Object(_) => out.push_str("{}"),
    }
    out.push('\n');
}

/// Characters YAML cannot hold unescaped (tabs included, to keep plain and
/// literal scalars unambiguous).
const fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
        )
}

/// Writes `s` as a `|` literal block scalar if it is multi-line and safe to
/// represent that way.
fn push_literal(out: &mut String, s: &str, indent: usize) -> bool {
    if !s.contains('\n') {
        return false;
    }
    let body = s.trim_end_matches('\n');
    let trailing = s.len() - body.len();
    let safe = !body.is_empty()
        && !body.chars().any(|c| c != '\n' && is_unsafe_char(c))
        && !body.split('\n').any(|line| line.ends_with(' '))
        && body
            .split('\n')
            .find(|line| !line.is_empty())
            .is_some_and(|line| !line.starts_with(' '));
    if !safe {
        return false;
    }
    out.push_str(match trailing {
        0 => "|-",
        1 => "|",
        _ => "|+",
    });
    out.push('\n');
    for line in body.split('\n') {
        if !line.is_empty() {
            push_indent(out, indent);
            out.push_str(line);
        }
        out.push('\n');
    }
    for _ in 1..trailing {
        out.push('\n');
    }
    true
}

/// Words and number-like strings that other (YAML 1.1) readers would not
/// take as strings.
fn is_ambiguous(s: &str) -> bool {
    matches!(
        s,
        "y" | "Y"
            | "yes"
            | "Yes"
            | "YES"
            | "n"
            | "N"
            | "no"
            | "No"
            | "NO"
            | "on"
            | "On"
            | "ON"
            | "off"
            | "Off"
            | "OFF"
    ) || (s.bytes().any(|b| b.is_ascii_digit())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'+' | b'-')))
}

/// Whether `s` must be double-quoted to read back as the same string.
fn needs_quotes(s: &str, is_key: bool) -> bool {
    let Some(first) = s.chars().next() else {
        return true;
    };
    if (is_key && s == "<<")
        || s.chars().any(|c| c == '\n' || is_unsafe_char(c))
        || scalar::plain_is_non_string(s)
        || is_ambiguous(s)
    {
        return true;
    }
    if "?:,[]{}#&*!|>'\"%@`".contains(first) {
        return true;
    }
    let second = s.chars().nth(1);
    if first == '-' && matches!(second, None | Some(' ')) {
        return true;
    }
    s.starts_with("---")
        || s.starts_with("...")
        || s.starts_with(' ')
        || s.ends_with(' ')
        || s.ends_with(':')
        || s.contains(": ")
        || s.contains(" #")
}

fn push_double_quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\0' => out.push_str("\\0"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\x0b' => out.push_str("\\v"),
            '\x0c' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\x1b' => out.push_str("\\e"),
            '\u{85}' => out.push_str("\\N"),
            '\u{2028}' => out.push_str("\\L"),
            '\u{2029}' => out.push_str("\\P"),
            c if is_unsafe_char(c) => {
                let code = u32::from(c);
                let _ = if code <= 0xFF {
                    write!(out, "\\x{code:02X}")
                } else {
                    write!(out, "\\u{code:04X}")
                };
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
