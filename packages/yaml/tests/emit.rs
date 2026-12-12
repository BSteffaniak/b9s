use b9s_yaml::{from_str, to_string};
use serde_json::{Value, json};

fn round_trips(value: &Value) {
    let text = to_string(value);
    match from_str(&text) {
        Ok(parsed) => assert_eq!(&parsed, value, "round trip changed the value:\n{text}"),
        Err(err) => panic!("emitted YAML does not parse: {err}\n{text}"),
    }
}

#[test]
fn kubernetes_object_layout() {
    let value = json!({
        "status": {"replicas": 1},
        "spec": {
            "template": {
                "metadata": {"labels": {"app": "web"}, "name": "tpl"},
                "spec": {"containers": [
                    {"name": "web", "image": "registry.example.com/web:1.25", "args": ["--port", "8080"]}
                ]}
            }
        },
        "metadata": {"labels": {"b": "2", "a": "1"}, "namespace": "shop", "name": "web", "annotations": {}},
        "kind": "Deployment",
        "apiVersion": "apps/v1",
        "zzz": [],
        "data": {"key": "value"}
    });
    let expected = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
  namespace: shop
  annotations: {}
  labels:
    a: \"1\"
    b: \"2\"
spec:
  template:
    metadata:
      name: tpl
      labels:
        app: web
    spec:
      containers:
      - args:
        - --port
        - \"8080\"
        image: registry.example.com/web:1.25
        name: web
status:
  replicas: 1
data:
  key: value
zzz: []
";
    assert_eq!(to_string(&value), expected);
    round_trips(&value);
}

#[test]
fn list_items_use_object_order() {
    let value = json!({
        "apiVersion": "v1",
        "kind": "List",
        "items": [{"metadata": {"namespace": "a", "name": "b"}, "kind": "Pod", "apiVersion": "v1"}]
    });
    assert_eq!(
        to_string(&value),
        "apiVersion: v1\nkind: List\nitems:\n- apiVersion: v1\n  kind: Pod\n  metadata:\n    name: b\n    namespace: a\n"
    );
}

#[test]
fn scalars_and_root_values() {
    assert_eq!(to_string(&json!(null)), "null\n");
    assert_eq!(to_string(&json!(true)), "true\n");
    assert_eq!(to_string(&json!(42)), "42\n");
    assert_eq!(to_string(&json!(-1.5)), "-1.5\n");
    assert_eq!(to_string(&json!(2.0)), "2.0\n");
    assert_eq!(to_string(&json!("plain")), "plain\n");
    assert_eq!(to_string(&json!({})), "{}\n");
    assert_eq!(to_string(&json!([])), "[]\n");
    assert_eq!(
        to_string(&json!([1, [2, 3], {"a": 1, "b": 2}, [], {}])),
        "- 1\n- - 2\n  - 3\n- a: 1\n  b: 2\n- []\n- {}\n"
    );
    for value in [
        json!(null),
        json!(1e300),
        json!(u64::MAX),
        json!(i64::MIN),
        json!(-0.0),
        json!(1.5e-7),
    ] {
        round_trips(&value);
    }
}

#[test]
fn quoting() {
    let cases = [
        ("", "\"\""),
        ("true", "\"true\""),
        ("False", "\"False\""),
        ("null", "\"null\""),
        ("~", "\"~\""),
        ("yes", "\"yes\""),
        ("off", "\"off\""),
        ("123", "\"123\""),
        ("0x1F", "\"0x1F\""),
        ("1.5", "\"1.5\""),
        ("1e3", "\"1e3\""),
        (".inf", "\".inf\""),
        ("-.inf", "\"-.inf\""),
        (".nan", "\".nan\""),
        ("1.2.3", "\"1.2.3\""),
        ("2024-01-01", "\"2024-01-01\""),
        ("012", "\"012\""),
        (" lead", "\" lead\""),
        ("trail ", "\"trail \""),
        ("a: b", "\"a: b\""),
        ("a #b", "\"a #b\""),
        ("ends:", "\"ends:\""),
        ("- item", "\"- item\""),
        ("-", "\"-\""),
        ("---", "\"---\""),
        ("...", "\"...\""),
        ("?", "\"?\""),
        (":x", "\":x\""),
        ("#x", "\"#x\""),
        ("{x", "\"{x\""),
        ("[x", "\"[x\""),
        (",x", "\",x\""),
        ("&x", "\"&x\""),
        ("*x", "\"*x\""),
        ("!x", "\"!x\""),
        ("|x", "\"|x\""),
        (">x", "\">x\""),
        ("'x", "\"'x\""),
        ("\"x", "\"\\\"x\""),
        ("%x", "\"%x\""),
        ("@x", "\"@x\""),
        ("`x", "\"`x\""),
        ("tab\there", "\"tab\\there\""),
        ("back\\slash", "back\\slash"),
        ("bell\x07", "\"bell\\a\""),
        ("del\x7f", "\"del\\x7F\""),
        ("bom\u{feff}", "\"bom\\uFEFF\""),
        ("nel\u{85}", "\"nel\\N\""),
        ("ls\u{2028}", "\"ls\\L\""),
        ("cr\rlf", "\"cr\\rlf\""),
        ("-dash", "-dash"),
        ("a:b", "a:b"),
        ("a#b", "a#b"),
        ("it's", "it's"),
        ("say \"hi\"", "say \"hi\""),
        ("http://example.com/x?y=1&z", "http://example.com/x?y=1&z"),
        ("25%", "25%"),
        ("<<", "<<"),
        ("héllo wörld 😀", "héllo wörld 😀"),
        ("a, b", "a, b"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            to_string(&json!(input)),
            format!("{expected}\n"),
            "input {input:?}"
        );
        round_trips(&json!(input));
        round_trips(&json!({"k": input, "seq": [input]}));
    }
}

#[test]
fn quoted_keys() {
    let value =
        json!({"<<": 1, "": 2, "1": 3, "a: b": 4, "multi\nline": 5, "plain key": 6, "true": 7});
    assert_eq!(
        to_string(&value),
        "\"\": 2\n\"1\": 3\n\"<<\": 1\n\"a: b\": 4\n\"multi\\nline\": 5\nplain key: 6\n\"true\": 7\n"
    );
    round_trips(&value);
}

#[test]
fn multi_line_strings() {
    let cases = [
        ("a\nb", "k: |-\n  a\n  b\n"),
        ("a\nb\n", "k: |\n  a\n  b\n"),
        ("a\nb\n\n", "k: |+\n  a\n  b\n\n"),
        ("\na", "k: |-\n\n  a\n"),
        ("a\n\nb", "k: |-\n  a\n\n  b\n"),
        (
            "# not a comment\nkey: value\n",
            "k: |\n  # not a comment\n  key: value\n",
        ),
        ("a\n  indented", "k: |-\n  a\n    indented\n"),
        // Not representable as literal blocks: double-quoted instead.
        ("trailing \nspace", "k: \"trailing \\nspace\"\n"),
        (" leading\nspace", "k: \" leading\\nspace\"\n"),
        ("tab\t\nx", "k: \"tab\\t\\nx\"\n"),
        ("\n", "k: \"\\n\"\n"),
        ("\n\n", "k: \"\\n\\n\"\n"),
        ("a\r\nb", "k: \"a\\r\\nb\"\n"),
    ];
    for (input, expected) in cases {
        let value = json!({"k": input});
        assert_eq!(to_string(&value), expected, "input {input:?}");
        round_trips(&value);
    }
    let nested = json!({"a": [{"script": "set -e\necho hi\n", "x": 1}], "b": {"c": "x\ny"}});
    assert_eq!(
        to_string(&nested),
        "a:\n- script: |\n    set -e\n    echo hi\n  x: 1\nb:\n  c: |-\n    x\n    y\n"
    );
    round_trips(&nested);
    assert_eq!(to_string(&json!("one\ntwo\n")), "|\n  one\n  two\n");
    round_trips(&json!("one\ntwo\n"));
    round_trips(&json!(["a\nb", ["c\nd\n\n"], "e"]));
}
