#![allow(clippy::unwrap_used)] // Tests unwrap known-good parses.

use b9s_yaml::{Error, from_str, from_str_multi};
use serde_json::{Value, json};

fn parse(input: &str) -> Value {
    match from_str(input) {
        Ok(value) => value,
        Err(err) => panic!("parse failed: {err}\n---\n{input}"),
    }
}

fn parse_err(input: &str) -> Error {
    match from_str(input) {
        Ok(value) => panic!("expected an error, got {value}\n---\n{input}"),
        Err(err) => err,
    }
}

const EKS_KUBECONFIG: &str = r#"apiVersion: v1
clusters:
- cluster:
    certificate-authority-data: LS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0tCk1JSUM=
    server: https://0123456789ABCDEF.gr7.us-west-2.eks.example.com
  name: arn:aws:eks:us-west-2:123456789012:cluster/demo
- cluster:
    server: "https://staging.example.com:6443"
    insecure-skip-tls-verify: true
  name: staging
contexts:
- context:
    cluster: arn:aws:eks:us-west-2:123456789012:cluster/demo
    user: arn:aws:eks:us-west-2:123456789012:cluster/demo
    namespace: default
  name: demo
- context:
    cluster: staging
    user: staging-admin
  name: staging
current-context: demo # the one we use most
kind: Config
preferences: {}
users:
- name: arn:aws:eks:us-west-2:123456789012:cluster/demo
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      args:
      - --region
      - us-west-2
      - eks
      - get-token
      - --cluster-name
      - demo
      command: aws
      env: null
      interactiveMode: IfAvailable
      provideClusterInfo: false
- name: staging-admin
  user:
    token: 'abc.def'
"#;

#[test]
fn eks_kubeconfig() {
    let value = parse(EKS_KUBECONFIG);
    let demo = "arn:aws:eks:us-west-2:123456789012:cluster/demo";
    assert_eq!(
        value,
        json!({
            "apiVersion": "v1",
            "kind": "Config",
            "current-context": "demo",
            "preferences": {},
            "clusters": [
                {
                    "cluster": {
                        "certificate-authority-data": "LS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0tCk1JSUM=",
                        "server": "https://0123456789ABCDEF.gr7.us-west-2.eks.example.com"
                    },
                    "name": demo
                },
                {
                    "cluster": {
                        "server": "https://staging.example.com:6443",
                        "insecure-skip-tls-verify": true
                    },
                    "name": "staging"
                }
            ],
            "contexts": [
                {"context": {"cluster": demo, "user": demo, "namespace": "default"}, "name": "demo"},
                {"context": {"cluster": "staging", "user": "staging-admin"}, "name": "staging"}
            ],
            "users": [
                {
                    "name": demo,
                    "user": {"exec": {
                        "apiVersion": "client.authentication.k8s.io/v1beta1",
                        "args": ["--region", "us-west-2", "eks", "get-token", "--cluster-name", "demo"],
                        "command": "aws",
                        "env": null,
                        "interactiveMode": "IfAvailable",
                        "provideClusterInfo": false
                    }}
                },
                {"name": "staging-admin", "user": {"token": "abc.def"}}
            ]
        })
    );
}

const DEPLOYMENT: &str = r#"apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
  namespace: shop
  labels:
    app.kubernetes.io/name: web
  annotations:
    example.com/checksum: "0123abcd"
spec:
  replicas: 3
  selector:
    matchLabels:
      app.kubernetes.io/name: web
  strategy:
    type: RollingUpdate
    rollingUpdate: {maxSurge: 25%, maxUnavailable: 0}
  template:
    metadata:
      labels:
        app.kubernetes.io/name: web
    spec:
      containers:
        - name: web
          image: registry.example.com/web:1.25
          args: ["--port", "8080", --verbose]
          ports:
            - containerPort: 8080
              protocol: TCP
          env:
            - name: GREETING
              value: |
                hello
                world
            - name: EMPTY
              value: ""
          resources:
            limits: {cpu: 500m, memory: 128Mi}
          readinessProbe:
            httpGet:
              path: /healthz
              port: 8080
            initialDelaySeconds: 5
      nodeSelector:
        kubernetes.io/os: linux
"#;

#[test]
fn deployment_manifest() {
    let value = parse(DEPLOYMENT);
    assert_eq!(
        value["metadata"]["annotations"]["example.com/checksum"],
        json!("0123abcd")
    );
    assert_eq!(value["spec"]["replicas"], json!(3));
    assert_eq!(
        value["spec"]["strategy"]["rollingUpdate"],
        json!({"maxSurge": "25%", "maxUnavailable": 0})
    );
    let container = &value["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(container["image"], json!("registry.example.com/web:1.25"));
    assert_eq!(container["args"], json!(["--port", "8080", "--verbose"]));
    assert_eq!(
        container["ports"],
        json!([{"containerPort": 8080, "protocol": "TCP"}])
    );
    assert_eq!(
        container["env"],
        json!([
            {"name": "GREETING", "value": "hello\nworld\n"},
            {"name": "EMPTY", "value": ""}
        ])
    );
    assert_eq!(
        container["resources"]["limits"],
        json!({"cpu": "500m", "memory": "128Mi"})
    );
    assert_eq!(container["readinessProbe"]["httpGet"]["port"], json!(8080));
    assert_eq!(
        value["spec"]["template"]["spec"]["nodeSelector"],
        json!({"kubernetes.io/os": "linux"})
    );
}

#[test]
fn multi_document_stream() {
    let input = "%YAML 1.2\n%TAG ! tag:example.com,2000:\n---\na: 1\n---\n# just a comment\nb: 2\n...\n---\n--- [x]\n---\n- c\n";
    assert_eq!(
        from_str_multi(input).unwrap(),
        vec![
            json!({"a": 1}),
            json!({"b": 2}),
            Value::Null,
            json!(["x"]),
            json!(["c"])
        ]
    );
    assert_eq!(from_str_multi("").unwrap(), Vec::<Value>::new());
    assert_eq!(from_str_multi("# nothing\n").unwrap(), Vec::<Value>::new());
    assert_eq!(from_str_multi("a: 1\n").unwrap(), vec![json!({"a": 1})]);
    assert_eq!(
        from_str_multi("---\na: 1\n---\nb: 2\n").unwrap(),
        vec![json!({"a": 1}), json!({"b": 2})]
    );
    assert_eq!(
        from_str_multi("a\n...\nb\n").unwrap(),
        vec![json!("a"), json!("b")]
    );
    assert_eq!(
        from_str_multi("--- |\n  text\n--- >-\n  folded\n  text\n").unwrap(),
        vec![json!("text\n"), json!("folded text")]
    );
}

#[test]
fn single_document_api() {
    assert_eq!(parse(""), Value::Null);
    assert_eq!(parse("# comment only\n"), Value::Null);
    assert_eq!(parse("---\n"), Value::Null);
    assert_eq!(parse("--- 42\n"), json!(42));
    let err = parse_err("a: 1\n---\nb: 2\n");
    assert_eq!((err.line, err.column), (2, 1));
}

#[test]
fn plain_scalars() {
    assert_eq!(
        parse(
            "null: ~\nempty:\nt: true\nf: False\ni: 42\nneg: -7\nhex: 0x1F\noct: 0o17\n\
             float: 1.5\nexp: 6.02e23\ninf: .inf\nnan: .NaN\nstr: hello world\n\
             yes: yes\nver: 1.2.3\nurl: http://example.com/a#b\ncolon: a:b\n"
        ),
        json!({
            "null": null, "empty": null, "t": true, "f": false, "i": 42, "neg": -7,
            "hex": 31, "oct": 15, "float": 1.5, "exp": 6.02e23, "inf": ".inf", "nan": ".NaN",
            "str": "hello world", "yes": "yes", "ver": "1.2.3",
            "url": "http://example.com/a#b", "colon": "a:b"
        })
    );
}

#[test]
fn multi_line_plain_scalars() {
    assert_eq!(
        parse("key: one\n  two\n\n  three\nnext: x\n"),
        json!({"key": "one two\nthree", "next": "x"})
    );
    assert_eq!(parse("- a\n  b\n- c\n"), json!(["a b", "c"]));
    assert_eq!(
        parse("plain text\nacross lines\n"),
        json!("plain text across lines")
    );
}

#[test]
fn single_quoted_scalars() {
    assert_eq!(parse("'it''s'"), json!("it's"));
    assert_eq!(parse("'a \\n b'"), json!("a \\n b"));
    assert_eq!(parse("'#not a comment'"), json!("#not a comment"));
    assert_eq!(
        parse("k: 'folded\n  line\n\n  para  '\n"),
        json!({"k": "folded line\npara  "})
    );
    assert_eq!(parse("'true'"), json!("true"));
}

#[test]
fn double_quoted_scalars() {
    assert_eq!(
        parse(r#""tab\tnl\nquote\"slash\/back\\ bell\a nul\0 esc\e""#),
        json!("tab\tnl\nquote\"slash/back\\ bell\x07 nul\0 esc\x1b")
    );
    assert_eq!(parse(r#""\x41\u00e9\U0001F600""#), json!("Aé😀"));
    assert_eq!(parse(r#""\ud83d\ude00""#), json!("😀"));
    assert_eq!(
        parse(r#""\N\_\L\P\ \v\f\r\b""#),
        json!("\u{85}\u{a0}\u{2028}\u{2029} \x0b\x0c\r\x08")
    );
    assert_eq!(
        parse("\"folded\n  line\n\n  para\""),
        json!("folded line\npara")
    );
    assert_eq!(parse("\"escaped \\\n  break\""), json!("escaped break"));
    assert_eq!(parse("\"trailing   \n  space\""), json!("trailing space"));
    assert_eq!(parse("\"123\""), json!("123"));
    assert_eq!(parse("{\"a\":1, \"b\":[2]}"), json!({"a": 1, "b": [2]}));
}

#[test]
fn block_scalar_chomping_matrix() {
    let body = "  line one\n  line two\n\n\n";
    let cases = [
        ("|", "line one\nline two\n"),
        ("|-", "line one\nline two"),
        ("|+", "line one\nline two\n\n\n"),
        (">", "line one line two\n"),
        (">-", "line one line two"),
        (">+", "line one line two\n\n\n"),
    ];
    for (header, expected) in cases {
        let input = format!("k: {header}\n{body}next: 1\n");
        assert_eq!(
            parse(&input),
            json!({"k": expected, "next": 1}),
            "header {header}"
        );
    }
}

#[test]
fn block_scalar_details() {
    // Explicit indentation indicator keeps leading spaces.
    assert_eq!(
        parse("k: |2\n    indented\n  base\n"),
        json!({"k": "  indented\nbase\n"})
    );
    assert_eq!(parse("k: |-2\n    x\n"), json!({"k": "  x"}));
    assert_eq!(parse("k: >+1\n  x\n\n"), json!({"k": " x\n\n"}));
    // Folding keeps more-indented lines and empty lines.
    assert_eq!(
        parse(">\n folded\n line\n\n next\n   * bullet\n   * list\n last\n"),
        json!("folded line\nnext\n  * bullet\n  * list\nlast\n")
    );
    // Comments inside literal content are content; header comments are not.
    assert_eq!(
        parse("k: | # header comment\n  # not a comment\n  x: y\n# real comment\nz: 1\n"),
        json!({"k": "# not a comment\nx: y\n", "z": 1})
    );
    // Leading empty lines are kept.
    assert_eq!(parse("k: |\n\n  a\n"), json!({"k": "\na\n"}));
    // Empty block scalars.
    assert_eq!(parse("k: |\nz: 1\n"), json!({"k": "", "z": 1}));
    // Sequence entries and end of input without a final break.
    assert_eq!(parse("- |\n  a\n- >-\n  b\n  c"), json!(["a\n", "b c"]));
    assert_eq!(
        parse("k: |\n  no final break"),
        json!({"k": "no final break"})
    );
    // Tabs inside content are fine.
    assert_eq!(parse("k: |\n  \ttabbed\n"), json!({"k": "\ttabbed\n"}));
}

#[test]
fn sequences_and_mappings() {
    assert_eq!(
        parse("a:\n- 1\n- 2\nb:\n  - 3\nc: []\nd: {}\n"),
        json!({"a": [1, 2], "b": [3], "c": [], "d": {}})
    );
    assert_eq!(
        parse("- - a\n  - b\n- - c\n-\n- k: v\n  k2: v2\n-   x: 1\n    y: 2\n"),
        json!([["a", "b"], ["c"], null, {"k": "v", "k2": "v2"}, {"x": 1, "y": 2}])
    );
    assert_eq!(
        parse("- name: a\n  items:\n  - x\n  - y\n- name: b\n"),
        json!([{"name": "a", "items": ["x", "y"]}, {"name": "b"}])
    );
    assert_eq!(
        parse("a:\n  b:\n    c: d\ne: f\n"),
        json!({"a": {"b": {"c": "d"}}, "e": "f"})
    );
    assert_eq!(parse("key :  value\n"), json!({"key": "value"}));
    assert_eq!(
        parse("\"quoted key\": 1\n'single': 2\n"),
        json!({"quoted key": 1, "single": 2})
    );
}

#[test]
fn non_string_keys_are_stringified() {
    assert_eq!(
        parse("1: one\ntrue: yes\n~: nothing\n1.5: float\n0x10: hex\n"),
        json!({"1": "one", "true": "yes", "null": "nothing", "1.5": "float", "16": "hex"})
    );
    assert_eq!(parse("{1: a, false: b}"), json!({"1": "a", "false": "b"}));
}

#[test]
fn duplicate_keys_last_wins() {
    assert_eq!(parse("a: 1\nb: 2\na: 3\n"), json!({"a": 3, "b": 2}));
    assert_eq!(parse("{a: 1, a: 2}"), json!({"a": 2}));
}

#[test]
fn comments_everywhere() {
    let input = "# leading\nkey: # after key\n  # own line\n  value # trailing\nlist: # c\n# between\n- a # c\n\n   # indented comment\n- b\nflow: [ # c\n  1, # c\n  2 # c\n]\nhash: a#b\n# final";
    assert_eq!(
        parse(input),
        json!({"key": "value", "list": ["a", "b"], "flow": [1, 2], "hash": "a#b"})
    );
}

#[test]
fn anchors_aliases_and_merge_keys() {
    let input = "\
base: &base
  image: nginx
  replicas: 1
  labels: &labels {app: web}
other: &other
  zone: a
  replicas: 9
one:
  <<: *base
  replicas: 3
two:
  replicas: 5
  <<: [*base, *other]
labels: *labels
scalar: &s hello
again: *s
list:
- &item {x: 1}
- *item
quoted:
  \"<<\": not a merge
";
    assert_eq!(
        parse(input),
        json!({
            "base": {"image": "nginx", "replicas": 1, "labels": {"app": "web"}},
            "other": {"zone": "a", "replicas": 9},
            "one": {"image": "nginx", "replicas": 3, "labels": {"app": "web"}},
            "two": {"image": "nginx", "replicas": 5, "labels": {"app": "web"}, "zone": "a"},
            "labels": {"app": "web"},
            "scalar": "hello",
            "again": "hello",
            "list": [{"x": 1}, {"x": 1}],
            "quoted": {"<<": "not a merge"}
        })
    );
    assert_eq!(
        parse("- &a\n  k: v\n- *a\n"),
        json!([{"k": "v"}, {"k": "v"}])
    );
    assert_eq!(
        parse("{a: &x 1, <<: {b: 2}, c: *x}"),
        json!({"a": 1, "b": 2, "c": 1})
    );
}

#[test]
fn flow_collections() {
    assert_eq!(
        parse("[1, two, \"three\", 'four', [5, [6]], {a: b}, ]"),
        json!([1, "two", "three", "four", [5, [6]], {"a": "b"}])
    );
    assert_eq!(
        parse("{a: 1, b: [x, y], c: {d: e}, empty:, f}"),
        json!({"a": 1, "b": ["x", "y"], "c": {"d": "e"}, "empty": null, "f": null})
    );
    assert_eq!(
        parse("k: {\n  a: 1,\n  b: [\n    2,\n    3\n  ]\n}\nnext: [a: b, c]\n"),
        json!({"k": {"a": 1, "b": [2, 3]}, "next": [{"a": "b"}, "c"]})
    );
    assert_eq!(
        parse("[http://example.com:80/x, a:b]"),
        json!(["http://example.com:80/x", "a:b"])
    );
    assert_eq!(
        parse("[multi\n  word, plain]"),
        json!(["multi word", "plain"])
    );
    assert_eq!(
        parse("[!!str 1, !!int '2', &a 3, *a]"),
        json!(["1", 2, 3, 3])
    );
}

#[test]
fn tags() {
    assert_eq!(
        parse(
            "s: !!str 123\ni: !!int \"42\"\nf: !!float 1\nb: !!bool 'true'\nn: !!null ''\n\
             custom: !example.com/thing 7\nbang: ! 12\nverbatim: !<tag:yaml.org,2002:str> 5\n\
             bin: !!binary |\n  R0lG\n  ODlh\nmap: !!map\n  a: 1\nemptystr: !!str\n"
        ),
        json!({
            "s": "123", "i": 42, "f": 1.0, "b": true, "n": null, "custom": 7, "bang": "12",
            "verbatim": "5", "bin": "R0lGODlh", "map": {"a": 1}, "emptystr": ""
        })
    );
    let err = parse_err("a: !!int abc\n");
    assert_eq!((err.line, err.column), (1, 4));
}

#[test]
fn windows_line_endings_and_bom() {
    assert_eq!(
        parse("\u{feff}a: 1\r\nb:\r\n- x\r\n"),
        json!({"a": 1, "b": ["x"]})
    );
}

#[test]
fn error_positions() {
    let cases: &[(&str, usize, usize, &str)] = &[
        ("a: 1\n\tb: 2\n", 2, 1, "tabs"),
        ("a: [1, 2\n", 1, 4, "unterminated flow sequence"),
        ("a: {x: 1\n", 1, 4, "unterminated flow mapping"),
        ("a: \"abc\n", 1, 4, "unterminated double-quoted"),
        ("a: 'abc\n", 1, 4, "unterminated single-quoted"),
        ("a: *nope\n", 1, 4, "unknown anchor 'nope'"),
        ("a:\n  b: \"1\"\n   c: 2\n", 3, 4, "bad indentation"),
        ("a:\n  b: 1\n   c: 2\n", 3, 5, "unexpected content"),
        ("- \"a\"\n - b\n", 2, 2, "bad indentation"),
        ("a: b: c\n", 1, 5, "mapping values are not allowed"),
        ("a: - b\n", 1, 4, "block sequence entries are not allowed"),
        ("? complex\n: key\n", 1, 1, "complex mapping keys"),
        ("[a, b]: c\n", 1, 1, "complex mapping keys"),
        ("a: \"bad \\q escape\"\n", 1, 9, "invalid escape"),
        ("a: 1\nb\n", 2, 2, "expected ':'"),
        ("a: [\"1\" 2]\n", 1, 9, "expected ',' or ']'"),
        ("a: \"x\" y\n", 1, 8, "unexpected content"),
        ("- a\nb: 1\n", 2, 1, "unexpected content"),
        ("<<: 1\n", 1, 3, "merge key"),
        ("a: |0\n  x\n", 1, 5, "indentation indicator"),
        ("%YAML 1.2\na: 1\n", 2, 1, "expected '---'"),
        ("a: &x\n  b: *x\n", 2, 6, "unknown anchor"),
    ];
    for (input, line, column, message) in cases {
        let err = parse_err(input);
        assert!(
            err.message.contains(message) && err.line == *line && err.column == *column,
            "input {input:?}: got {err} ({}:{}), expected {line}:{column} {message:?}",
            err.line,
            err.column,
        );
    }
    let err = parse_err("a: [1, 2\n");
    assert_eq!(
        err.to_string(),
        "line 1, column 4: unterminated flow sequence"
    );
}

#[test]
fn deep_nesting_is_rejected_not_overflowed() {
    let input = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let err = parse_err(&input);
    assert!(err.message.contains("nesting"), "{err}");
}

#[test]
fn alias_bombs_are_rejected() {
    let mut input = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
    for i in 1..12 {
        let prev = i - 1;
        input.push_str(&format!(
            "a{i}: &a{i} [*a{prev}, *a{prev}, *a{prev}, *a{prev}, *a{prev}, *a{prev}, *a{prev}, *a{prev}, *a{prev}, *a{prev}]\n"
        ));
    }
    let err = parse_err(&input);
    assert!(err.message.contains("alias"), "{err}");
}
