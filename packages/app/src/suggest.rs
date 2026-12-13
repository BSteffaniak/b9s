//! Filter help: completions for the word at the cursor.
//!
//! They are drawn from the rows listed (namespaces, statuses, nodes,
//! labels, reasons, kinds, with how many rows have each), plus examples
//! when the box is empty. Pure: the caller passes what is loaded.
//!
//! Adapted from bdag's `suggest.rs`, with a Kubernetes vocabulary.

use std::collections::BTreeMap;

use crate::commands::fuzzy_score;
use crate::filter::{self, Scope};

/// Most suggestions shown.
pub const MAX: usize = 8;

/// One suggestion: what to show and the edit that applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// What is shown (usually the text inserted).
    pub label: String,
    /// What it means or how many it matches.
    pub detail: String,
    /// The characters it replaces, `[start, end)`.
    pub start: usize,
    /// End of the replaced characters.
    pub end: usize,
    /// The replacement.
    pub text: String,
}

/// The help for the filter as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Help {
    /// What the list is (`Fields`, `Namespaces`).
    pub title: String,
    /// The suggestions, best first.
    pub items: Vec<Suggestion>,
}

/// What suggestions are drawn from: per field, each value and how many
/// rows have it; and the saved filters' labels.
#[derive(Debug, Clone, Default)]
pub struct Sources {
    /// `field` (without the colon) → value → rows (shared: the table's are
    /// read once per snapshot).
    pub values: std::sync::Arc<BTreeMap<&'static str, BTreeMap<String, usize>>>,
    /// Saved filters: `(label, filter)`.
    pub saved: Vec<(String, String)>,
    /// What a row is called (`pod`, `event`).
    pub noun: String,
}

impl Sources {
    /// Count one row's `value` for `field`.
    pub fn add(&mut self, field: &'static str, value: &str) {
        if value.is_empty() {
            return;
        }
        *std::sync::Arc::make_mut(&mut self.values)
            .entry(field)
            .or_default()
            .entry(value.to_owned())
            .or_default() += 1;
    }
}

/// Apply `s` to `text`: the new text and cursor (characters).
#[must_use]
pub fn apply(text: &str, s: &Suggestion) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let start = s.start.min(chars.len());
    let end = s.end.clamp(start, chars.len());
    let mut out: String = chars[..start].iter().collect();
    out.push_str(&s.text);
    let cursor = out.chars().count();
    out.extend(&chars[end..]);
    (out, cursor)
}

/// The word around the cursor: `(start, cursor, end)` in characters.
fn word_at(text: &str, cursor: usize) -> (usize, usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in chars[..cursor].iter().enumerate() {
        match c {
            '"' => quoted = !quoted,
            c if !quoted && c.is_whitespace() => start = i + 1,
            _ => {}
        }
    }
    let mut end = cursor;
    while end < chars.len() && (quoted || !chars[end].is_whitespace()) {
        if chars[end] == '"' {
            quoted = !quoted;
        }
        end += 1;
    }
    (start, cursor, end)
}

/// Quote a value that would not survive as one word.
fn quote(value: &str) -> String {
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", value.replace('"', ""))
    } else {
        value.to_owned()
    }
}

/// Values ranked against a partial: fuzzy score, then how often they occur.
fn rank<'a>(values: &'a BTreeMap<String, usize>, partial: &str) -> Vec<(&'a str, usize)> {
    let partial = partial.trim_matches('"');
    let mut scored: Vec<(i64, &str, usize)> = values
        .iter()
        .filter_map(|(v, n)| fuzzy_score(partial, v).map(|s| (s, v.as_str(), *n)))
        .collect();
    if partial.is_empty() {
        scored.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(b.1)));
    } else {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.2.cmp(&a.2)));
    }
    scored.into_iter().map(|(_, v, n)| (v, n)).collect()
}

fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// Fixed values of the fields that take a comparison.
const AGES: &[(&str, &str)] = &[
    ("<10m", "in the last ten minutes"),
    ("<1h", "in the last hour"),
    ("<1d", "in the last day"),
    (">1d", "more than a day ago"),
    (">7d", "more than a week ago"),
];

const RESTARTS: &[(&str, &str)] = &[
    (">0", "restarted at least once"),
    (">3", "more than three times"),
    ("=0", "never restarted"),
];

/// Examples for an empty box.
fn examples(scope: Scope, src: &Sources) -> Vec<(String, String)> {
    let top = |field: &str| {
        src.values.get(field).and_then(|values| {
            values
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(v, _)| v.clone())
        })
    };
    let mut out = Vec::new();
    match scope {
        Scope::Resources => {
            out.push((
                "!status:running".to_owned(),
                "everything that is not running".to_owned(),
            ));
            out.push(("restarts:>3".to_owned(), "restarted often".to_owned()));
            out.push(("age:<1h".to_owned(), "created in the last hour".to_owned()));
            if let Some(label) = top("label") {
                out.push((format!("label:{}", quote(&label)), "a label".to_owned()));
            }
            if let Some(ns) = top("ns") {
                out.push((format!("ns:{}", quote(&ns)), "one namespace".to_owned()));
            }
        }
        Scope::Logs => {}
        Scope::Events => {
            out.push(("type:warning".to_owned(), "warnings only".to_owned()));
            if let Some(reason) = top("reason") {
                out.push((
                    format!("reason:{}", quote(&reason)),
                    "one reason".to_owned(),
                ));
            }
            if let Some(kind) = top("kind") {
                out.push((
                    format!("kind:{}", quote(&kind)),
                    "about one kind".to_owned(),
                ));
            }
            out.push((
                "age:<10m".to_owned(),
                "seen in the last ten minutes".to_owned(),
            ));
        }
    }
    out
}

/// Help for a filter with the cursor at `cursor` (characters).
#[must_use]
#[allow(clippy::too_many_lines)] // one table of what each kind of word completes to
pub fn help(scope: Scope, text: &str, cursor: usize, src: &Sources) -> Help {
    let len = text.chars().count();
    if text.trim().is_empty() {
        let mut items: Vec<Suggestion> = src
            .saved
            .iter()
            .map(|(label, filter)| Suggestion {
                label: format!("★ {label}"),
                detail: filter.clone(),
                start: 0,
                end: len,
                text: filter.clone(),
            })
            .collect();
        items.extend(examples(scope, src).into_iter().map(|(t, d)| Suggestion {
            label: t.clone(),
            detail: d,
            start: 0,
            end: len,
            text: format!("{t} "),
        }));
        items.truncate(MAX);
        return Help {
            title: if src.saved.is_empty() {
                "Examples".to_owned()
            } else {
                "Saved and examples".to_owned()
            },
            items,
        };
    }
    let (start, cursor, end) = word_at(text, cursor);
    let word: String = text.chars().skip(start).take(cursor - start).collect();
    let negated = word.starts_with('!');
    let rest = word.trim_start_matches('!');
    let at = start + usize::from(negated);
    let item = |label: String, detail: String, insert: String| Suggestion {
        label,
        detail,
        start: at,
        end,
        text: insert,
    };
    if let Some(needle) = rest.strip_prefix('@') {
        let mut scored: Vec<(i64, &(String, String))> = src
            .saved
            .iter()
            .filter_map(|f| fuzzy_score(needle.trim_matches('"'), &f.0).map(|s| (s, f)))
            .collect();
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        return Help {
            title: "Saved filters".to_owned(),
            items: scored
                .into_iter()
                .take(MAX)
                .map(|(_, (label, filter))| {
                    let reference = b9s_config::filters::reference(label);
                    item(reference.clone(), filter.clone(), format!("{reference} "))
                })
                .collect(),
        };
    }
    if let Some((field, partial)) = rest.split_once(':') {
        let field_lc = field.to_ascii_lowercase();
        let fixed = |list: &[(&str, &str)]| -> Vec<Suggestion> {
            list.iter()
                .filter(|(v, _)| v.starts_with(partial) || partial.is_empty())
                .map(|(v, d)| {
                    item(
                        format!("{field}:{v}"),
                        (*d).to_owned(),
                        format!("{field}:{v} "),
                    )
                })
                .collect()
        };
        let (title, items) = match field_lc.as_str() {
            "age" => ("Ages", fixed(AGES)),
            "restarts" => ("Restarts", fixed(RESTARTS)),
            _ => {
                let key = match field_lc.as_str() {
                    "namespace" => "ns",
                    "object" | "involved" => "obj",
                    other => other,
                };
                let items = src.values.get(key).map_or_else(Vec::new, |values| {
                    rank(values, partial)
                        .into_iter()
                        .take(MAX)
                        .map(|(v, n)| {
                            let v = if key == "label" {
                                v.split_once('=').map_or_else(
                                    || quote(v),
                                    |(k, val)| format!("{}={}", quote(k), quote(val)),
                                )
                            } else {
                                quote(v)
                            };
                            item(
                                format!("{field}:{v}"),
                                count(n, &src.noun),
                                format!("{field}:{v} "),
                            )
                        })
                        .collect()
                });
                ("Values", items)
            }
        };
        return Help {
            title: title.to_owned(),
            items: items.into_iter().take(MAX).collect(),
        };
    }
    // A plain word: the fields it starts, then values that contain it.
    let lower = rest.to_ascii_lowercase();
    let mut items: Vec<Suggestion> = filter::fields(scope)
        .iter()
        .filter(|(name, _)| name.starts_with(&lower))
        .map(|(name, detail)| item((*name).to_owned(), (*detail).to_owned(), (*name).to_owned()))
        .collect();
    if !lower.is_empty() {
        for (field, values) in src.values.iter() {
            if *field == "name" {
                continue;
            }
            for (v, n) in values
                .iter()
                .filter(|(v, _)| v.to_ascii_lowercase().contains(&lower))
                .take(2)
            {
                let label = format!("{field}:{}", quote(v));
                items.push(item(
                    label.clone(),
                    count(*n, &src.noun),
                    format!("{label} "),
                ));
            }
        }
    }
    items.truncate(MAX);
    Help {
        title: if lower.is_empty() {
            "Fields".to_owned()
        } else {
            format!("Matching “{rest}”")
        },
        items,
    }
}

/// Help for a logs query with the cursor at `cursor` (characters).
///
/// It offers the query's fields, the levels, pods, containers, field keys
/// and values the buffer has seen (with how many lines had each), and
/// `saved` queries (`(label, query)`).
#[must_use]
#[allow(clippy::too_many_lines)] // one table of what each kind of word completes to
pub fn logs_help(
    text: &str,
    cursor: usize,
    vocab: &crate::logs::Vocabulary,
    saved: &[(String, String)],
) -> Help {
    let len = text.chars().count();
    let lines = |n: usize| count(n, "line");
    if text.trim().is_empty() {
        let mut items: Vec<Suggestion> = saved
            .iter()
            .map(|(label, query)| Suggestion {
                label: format!("★ {label}"),
                detail: query.clone(),
                start: 0,
                end: len,
                text: query.clone(),
            })
            .collect();
        let mut examples = vec![
            ("level:warn".to_owned(), "warnings and worse".to_owned()),
            ("level:error".to_owned(), "errors and fatal".to_owned()),
            ("!level:debug".to_owned(), "everything but debug".to_owned()),
            ("/5\\d\\d/".to_owned(), "a regex".to_owned()),
        ];
        if let Some((key, _)) = vocab
            .keys
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        {
            examples.push((format!("f.{key}:"), "a field".to_owned()));
        }
        if vocab.pods.len() > 1
            && let Some(pod) = vocab.pods.keys().next()
        {
            examples.push((format!("pod:{}", quote(pod)), "one pod".to_owned()));
        }
        items.extend(examples.into_iter().map(|(t, d)| Suggestion {
            label: t.clone(),
            detail: d,
            start: 0,
            end: len,
            text: if t.ends_with(':') { t } else { format!("{t} ") },
        }));
        items.truncate(MAX);
        return Help {
            title: if saved.is_empty() {
                "Examples".to_owned()
            } else {
                "Saved and examples".to_owned()
            },
            items,
        };
    }
    let (start, cursor, end) = word_at(text, cursor);
    let word: String = text.chars().skip(start).take(cursor - start).collect();
    let negated = word.starts_with('!');
    let rest = word.trim_start_matches('!');
    let at = start + usize::from(negated);
    let item = |label: String, detail: String, insert: String| Suggestion {
        label,
        detail,
        start: at,
        end,
        text: insert,
    };
    if let Some(needle) = rest.strip_prefix('@') {
        let mut scored: Vec<(i64, &(String, String))> = saved
            .iter()
            .filter_map(|f| fuzzy_score(needle.trim_matches('"'), &f.0).map(|s| (s, f)))
            .collect();
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        return Help {
            title: "Saved queries".to_owned(),
            items: scored
                .into_iter()
                .take(MAX)
                .map(|(_, (label, query))| {
                    let reference = b9s_config::filters::reference(label);
                    item(reference.clone(), query.clone(), format!("{reference} "))
                })
                .collect(),
        };
    }
    let values = |field: &str, map: &BTreeMap<String, usize>, partial: &str| -> Vec<Suggestion> {
        rank(map, partial)
            .into_iter()
            .take(MAX)
            .map(|(v, n)| {
                let label = format!("{field}:{}", quote(v));
                item(label.clone(), lines(n), format!("{label} "))
            })
            .collect()
    };
    if let Some((field, partial)) = rest.split_once(':') {
        let lower = field.to_ascii_lowercase();
        let (title, items) = match lower.as_str() {
            "level" => {
                let bare = partial.trim_start_matches(['=', '<', '>']);
                let prefix = &partial[..partial.len() - bare.len()];
                let items = b9s_logs::Level::ALL
                    .iter()
                    .rev()
                    .filter(|l| l.name().starts_with(&bare.to_ascii_lowercase()))
                    .map(|l| {
                        let seen = vocab.levels.get(l.name()).copied().unwrap_or(0);
                        let detail = if prefix.is_empty() {
                            format!("{} and above · {}", l.name(), lines(seen))
                        } else {
                            lines(seen)
                        };
                        item(
                            format!("level:{prefix}{}", l.name()),
                            detail,
                            format!("level:{prefix}{} ", l.name()),
                        )
                    })
                    .collect();
                ("Levels", items)
            }
            "pod" => ("Pods", values(field, &vocab.pods, partial)),
            "container" => ("Containers", values(field, &vocab.containers, partial)),
            _ if lower.starts_with("f.") => {
                let key = &field[2..];
                let items = vocab
                    .fields
                    .get(key)
                    .map_or_else(Vec::new, |map| values(field, map, partial));
                ("Values", items)
            }
            _ => ("Values", Vec::new()),
        };
        return Help {
            title: title.to_owned(),
            items,
        };
    }
    if let Some(partial) = rest.strip_prefix("f.") {
        let items = rank(&vocab.keys, partial)
            .into_iter()
            .take(MAX)
            .map(|(k, n)| {
                let label = format!("f.{k}:");
                item(label.clone(), lines(n), label)
            })
            .collect();
        return Help {
            title: "Fields".to_owned(),
            items,
        };
    }
    // A plain word: the query's fields it starts, then field keys that
    // contain it.
    let lower = rest.to_ascii_lowercase();
    let mut items: Vec<Suggestion> = b9s_logs::query::FIELDS
        .iter()
        .filter(|(name, _)| name.starts_with(&lower))
        .map(|(name, detail)| item((*name).to_owned(), (*detail).to_owned(), (*name).to_owned()))
        .collect();
    if !lower.is_empty() {
        for (key, n) in vocab
            .keys
            .iter()
            .filter(|(k, _)| k.to_ascii_lowercase().contains(&lower))
            .take(MAX)
        {
            let label = format!("f.{key}:");
            items.push(item(label.clone(), lines(*n), label));
        }
    }
    items.truncate(MAX);
    Help {
        title: if lower.is_empty() {
            "Fields".to_owned()
        } else {
            format!("Matching “{rest}”")
        },
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources() -> Sources {
        let mut src = Sources {
            noun: "pod".to_owned(),
            ..Sources::default()
        };
        for ns in ["shop", "shop", "payments"] {
            src.add("ns", ns);
        }
        src.add("status", "Running");
        src.add("status", "CrashLoopBackOff");
        src.add("label", "app=web");
        src
    }

    #[test]
    fn field_values_come_with_counts() {
        let help = help(Scope::Resources, "ns:", 3, &sources());
        assert_eq!(help.items[0].label, "ns:shop");
        assert_eq!(help.items[0].detail, "2 pods");
        let (text, cursor) = apply("ns:", &help.items[0]);
        assert_eq!((text.as_str(), cursor), ("ns:shop ", 8));
    }

    #[test]
    fn plain_words_complete_fields_and_values() {
        let help = help(Scope::Resources, "sta", 3, &sources());
        assert_eq!(help.items[0].label, "status:");
        let help = self::help(Scope::Resources, "!crash", 6, &sources());
        assert!(
            help.items
                .iter()
                .any(|s| s.label == "status:CrashLoopBackOff"),
            "{help:?}"
        );
        let (text, _) = apply("!crash", &help.items[0]);
        assert!(text.starts_with('!'), "{text}");
    }

    fn vocabulary() -> crate::logs::Vocabulary {
        let mut v = crate::logs::Vocabulary::default();
        v.levels.insert("warn".to_owned(), 12);
        v.levels.insert("error".to_owned(), 3);
        v.pods.insert("web-1".to_owned(), 40);
        v.pods.insert("web-2".to_owned(), 30);
        v.keys.insert("status".to_owned(), 20);
        v.keys.insert("route".to_owned(), 5);
        v.fields.insert(
            "status".to_owned(),
            BTreeMap::from([("200".to_owned(), 15), ("504".to_owned(), 5)]),
        );
        v
    }

    #[test]
    fn logs_queries_complete_levels_pods_fields_and_values() {
        let v = vocabulary();
        let help = logs_help("level:", 6, &v, &[]);
        assert_eq!(help.items[0].label, "level:fatal");
        let warn = help.items.iter().find(|s| s.label == "level:warn").unwrap();
        assert_eq!(warn.detail, "warn and above · 12 lines");
        let help = logs_help("level:=e", 8, &v, &[]);
        assert_eq!(help.items[0].text, "level:=error ");
        let help = logs_help("pod:", 4, &v, &[]);
        assert_eq!(help.items[0].label, "pod:web-1");
        let help = logs_help("f.st", 4, &v, &[]);
        assert_eq!(help.items[0].text, "f.status:");
        let help = logs_help("!f.status:", 10, &v, &[]);
        assert_eq!(help.items[0].label, "f.status:200");
        assert_eq!(help.items[0].detail, "15 lines");
        let (text, _) = apply("!f.status:", &help.items[0]);
        assert_eq!(text, "!f.status:200 ");
        let help = logs_help("stat", 4, &v, &[]);
        assert!(
            help.items.iter().any(|s| s.label == "f.status:"),
            "{help:?}"
        );
        let saved = [("slow".to_owned(), "f.ms:>500".to_owned())];
        assert_eq!(logs_help("", 0, &v, &saved).items[0].label, "★ slow");
        assert_eq!(logs_help("@s", 2, &v, &saved).items[0].label, "@slow");
    }

    #[test]
    fn an_empty_box_offers_examples_and_saved_filters() {
        let mut src = sources();
        src.saved
            .push(("broken".to_owned(), "status:crash".to_owned()));
        let help = help(Scope::Resources, "", 0, &src);
        assert_eq!(help.items[0].label, "★ broken");
        let help = self::help(Scope::Resources, "@b", 2, &src);
        assert_eq!(help.items[0].label, "@broken");
    }
}
