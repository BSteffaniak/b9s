//! `from_str(&to_string(v)) == v` over a deterministic corpus of generated
//! JSON values.

use b9s_yaml::{from_str, from_str_multi, to_string};
use serde_json::{Map, Number, Value, json};

/// xorshift64*: tiny, deterministic, good enough for fuzzing inputs.
struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap_or(1)).unwrap_or(0)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const PIECES: &[&str] = &[
    "a",
    "b",
    "z",
    "Key",
    " ",
    "  ",
    ":",
    ": ",
    "#",
    " #",
    "-",
    "- ",
    "--",
    "---",
    "...",
    "?",
    ",",
    "[",
    "]",
    "{",
    "}",
    "&",
    "*",
    "!",
    "|",
    ">",
    "'",
    "\"",
    "%",
    "@",
    "`",
    "\\",
    "\n",
    "\n\n",
    "\t",
    "\r",
    "\0",
    "\x07",
    "\x1b",
    "\u{7f}",
    "\u{85}",
    "\u{a0}",
    "\u{2028}",
    "\u{feff}",
    "é",
    "😀",
    "0",
    "1",
    "42",
    "0x1F",
    "0o7",
    "1.5",
    "1e3",
    ".inf",
    ".nan",
    "-1",
    "+1",
    "true",
    "False",
    "null",
    "~",
    "yes",
    "no",
    "on",
    "<<",
    "=",
    "2024-01-01",
    "http://example.com/x",
    "example.com",
    "a: b",
    "x\ny",
    "\\n",
    "\\u0041",
];

fn gen_string(rng: &mut Rng) -> String {
    let len = rng.below(5);
    (0..len).map(|_| *rng.pick(PIECES)).collect()
}

fn gen_number(rng: &mut Rng) -> Value {
    match rng.below(6) {
        0 => json!(rng.below(1000)),
        1 => json!(-i64::try_from(rng.below(1_000_000)).unwrap_or(0)),
        2 => json!(rng.next()),
        3 => json!(i64::MIN + i64::try_from(rng.below(10)).unwrap_or(0)),
        _ => {
            #[allow(clippy::cast_precision_loss)] // Any finite float will do.
            let raw = (rng.next() as f64) / (rng.next().max(1) as f64);
            let scaled = raw * 10f64.powi(i32::try_from(rng.below(40)).unwrap_or(0) - 20);
            let signed = if rng.below(2) == 0 { scaled } else { -scaled };
            Number::from_f64(signed).map_or(Value::Null, Value::Number)
        }
    }
}

fn gen_value(rng: &mut Rng, depth: usize) -> Value {
    let leaf = depth >= 4 || rng.below(3) == 0;
    let choice = if leaf { rng.below(5) } else { 5 + rng.below(2) };
    match choice {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) == 0),
        2 => gen_number(rng),
        3 | 4 => Value::String(gen_string(rng)),
        5 => Value::Array(
            (0..rng.below(4))
                .map(|_| gen_value(rng, depth + 1))
                .collect(),
        ),
        _ => {
            let mut map = Map::new();
            for _ in 0..rng.below(4) {
                let key = if rng.below(3) == 0 {
                    rng.pick(&[
                        "apiVersion",
                        "kind",
                        "metadata",
                        "name",
                        "namespace",
                        "spec",
                    ])
                    .to_string()
                } else {
                    gen_string(rng)
                };
                map.insert(key, gen_value(rng, depth + 1));
            }
            Value::Object(map)
        }
    }
}

#[test]
fn generated_corpus_round_trips() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut literals, mut quoted, mut plain_keys) = (0, 0, 0);
    for case in 0..5000 {
        let value = gen_value(&mut rng, 0);
        let text = to_string(&value);
        literals +=
            usize::from(text.contains("|-\n") || text.contains("|\n") || text.contains("|+\n"));
        quoted += usize::from(text.contains('"'));
        plain_keys += usize::from(
            text.lines()
                .any(|l| l.starts_with(|c: char| c.is_ascii_alphabetic()) && l.contains(": ")),
        );
        match from_str(&text) {
            Ok(parsed) => assert_eq!(parsed, value, "case {case} changed:\n{text}"),
            Err(err) => panic!("case {case} does not parse: {err}\n{text}\nvalue: {value}"),
        }
    }
    // The corpus exercises every emitter path.
    assert!(
        literals > 100 && quoted > 1000 && plain_keys > 100,
        "{literals} {quoted} {plain_keys}"
    );
}

#[test]
fn generated_documents_join_into_a_stream() {
    let mut rng = Rng(42);
    let docs: Vec<Value> = (0..50).map(|_| gen_value(&mut rng, 0)).collect();
    let stream = docs
        .iter()
        .map(|doc| format!("---\n{}", to_string(doc)))
        .collect::<String>();
    assert_eq!(from_str_multi(&stream).ok(), Some(docs));
}
