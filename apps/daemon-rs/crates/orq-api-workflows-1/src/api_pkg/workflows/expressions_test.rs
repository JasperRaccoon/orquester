use super::*;
use serde_json::json;

fn state(status: &str, output: Option<Value>, error: Option<Value>) -> ExpressionNodeState {
    ExpressionNodeState { output, status: status.into(), error }
}

fn ctx() -> ExpressionContext {
    let fetch = json!({"tickets": [{"key": "A-1"}, {"key": "A-2"}], "count": 2, "empty": "", "nil": null});
    ExpressionContext {
        nodes: [
            ("Fetch".to_owned(), state("succeeded", Some(fetch), None)),
            ("Review".to_owned(), state("succeeded", Some(json!({"text": "Looks good\nline two\nline three"})), None)),
            ("Broken".to_owned(), state("failed", None, Some(json!({"kind": "exit_code", "message": "exit 1"})))),
        ]
        .into(),
        input: Some(json!({"a": 1, "list": [1, 2, 3], "nested": {"deep": {"value": "x"}}, "odd key": true})),
        trigger: Some(json!({"kind": "manual", "input": {"n": 5}})),
        run: Some(json!({"id": "r1", "attempt": 1})),
        project: Some(json!({"name": "app", "path": "/w/ws/app"})),
        secrets: [("TOKEN".to_owned(), "s3cret-value".to_owned()), ("SHORT".to_owned(), "ab".to_owned())].into(),
        ..Default::default()
    }
}

fn with_input(input: Value) -> ExpressionContext {
    ExpressionContext { input: Some(input), ..ctx() }
}

fn render_in(src: &str, context: &ExpressionContext) -> RenderResult {
    render_template(src, context, RenderOptions::default())
}

fn render(src: &str) -> RenderResult {
    render_in(src, &ctx())
}

fn text(src: &str) -> String {
    render(src).text
}

fn value(src: &str) -> Option<Value> {
    render_template_value(src, &ctx(), RenderValueOptions::default()).value
}

// --- parseTemplate ---

/// parses dot, index and quoted keys, and filters with arguments
#[test]
fn parses_keys_and_filters() {
    assert_eq!(text(r#"{{nodes.Fetch.output.tickets[0]["key"] | default("none") | lines(2) | upper}}"#), "A-1");
}

/// accepts literal kinds in filter arguments
#[test]
fn accepts_literal_kinds() {
    for (arg, expected) in [
        (r#""x""#, json!("x")),
        ("'y'", json!("y")),
        ("42", json!(42)),
        ("-1.5", json!(-1.5)),
        ("true", json!(true)),
        ("false", json!(false)),
        ("null", json!(null)),
    ] {
        assert_eq!(value(&format!("{{{{ input.x | default({arg}) }}}}")), Some(expected));
    }
}

/// reports syntax errors and keeps the broken text literal
#[test]
fn reports_syntax_errors() {
    for src in [
        "{{ }}",
        "{{ foo.bar }}",
        "{{ input. }}",
        "{{ input.list.0 }}",
        "{{ input[-1] }}",
        "{{ input[1.5] }}",
        "{{ input | nope }}",
        "{{ input | default }}",
        "{{ input | json(1) }}",
        "{{ input | lines(\"a\") }}",
        "{{ input input }}",
        "{{ input | default(\"a) }}",
        "{{ input.__proto__ }}",
        "{{ input[\"constructor\"] }}",
        "{{ input.prototype }}",
        "{{ input { }}",
        "{{ 12 }}",
        "{{ input[\"a\" }}",
        "{{ input | default(input) }}",
    ] {
        let whole = format!("a {src} b");
        assert_eq!(parse_template(&whole).errors.len(), 1, "{src}");
        assert_eq!(text(&whole), whole, "{src}");
    }
}

/// an unclosed {{ is an error and the rest is text
#[test]
fn unclosed_braces_are_text() {
    assert_eq!(parse_template("x {{ nodes.A.output").errors.len(), 1);
    assert_eq!(text("x {{ nodes.A.output"), "x {{ nodes.A.output");
}

/// finds the closing braces past quoted }}
#[test]
fn closes_past_quoted_braces() {
    assert_eq!(text(r#"{{ input.nope | default("}}") }}"#), "}}");
}

/// \{{ is a literal
#[test]
fn escaped_braces_are_literal() {
    assert_eq!(text(r"a \{{ input.a }} b"), "a {{ input.a }} b");
    assert_eq!(text(r"\{{x}} and {{ input.a }}"), "{{x}} and 1");
}

/// caps path depth
#[test]
fn caps_path_depth() {
    assert_eq!(parse_template(&format!("{{{{ input{} }}}}", ".a".repeat(32))).errors, []);
    assert_eq!(parse_template(&format!("{{{{ input{} }}}}", ".a".repeat(33))).errors.len(), 1);
}

/// does not parse a template over the length cap
#[test]
fn does_not_parse_past_the_length_cap() {
    let huge = format!("{{{{ input.a }}}}{}", "x".repeat(1024 * 1024));
    assert_eq!(parse_template(&huge).errors.len(), 1);
    assert_eq!(text(&huge), huge);
}

/// handles many expressions and hostile input without blowing up
#[test]
fn handles_hostile_input() {
    assert_eq!(text(&"{{ input.a }}".repeat(20_000)), "1".repeat(20_000));
    let braces = format!("{}{}", "{".repeat(50_000), "}".repeat(50_000));
    assert!(!render(&braces).warnings.is_empty());
    let quotes = format!("{{{{ input.nope | default(\"{}\") }}}}", "\\".repeat(5000));
    assert_eq!(text(&quotes), "\\".repeat(2500));
    assert_eq!(parse_template(&format!("{{{{ input | default(\"{}\") }}}}", "a".repeat(5000))).errors.len(), 1);
}

// --- renderTemplate ---

/// inserts strings as they are and anything else as pretty JSON
#[test]
fn inserts_strings_and_pretty_json() {
    assert_eq!(text("{{ nodes.Review.output.text | lines(1) }}"), "Looks good");
    assert_eq!(text("n={{ input.a }}"), "n=1");
    assert_eq!(text("{{ input.list }}"), "[\n  1,\n  2,\n  3\n]");
    assert_eq!(text("{{ input.nested }}"), json::stringify_pretty(&json!({"deep": {"value": "x"}}), 2));
    assert_eq!(text("{{ nodes.Fetch.output.nil }}"), "null");
    assert_eq!(text(r#"{{ input["odd key"] }}"#), "true");
}

/// reads node status and error
#[test]
fn reads_node_status_and_error() {
    assert_eq!(text("{{ nodes.Broken.status }}: {{ nodes.Broken.error.message }}"), "failed: exit 1");
}

/// a missing path renders empty and warns with the expression
#[test]
fn a_missing_path_warns() {
    let result = render("[{{ nodes.Fetch.output.nope.deeper }}]");
    assert_eq!(result.text, "[]");
    assert_eq!(result.warnings.len(), 1);
    assert!(result.warnings[0].contains("nodes.Fetch.output.nope.deeper"));
    assert_eq!(render("{{ nodes.Unknown.output }}").warnings.len(), 1);
    assert_eq!(text("{{ input.list[9] }}"), "");
    assert_eq!(render("{{ workflow.name }}").warnings.len(), 1);
}

/// default() fills a missing, null or empty value and silences the warning
#[test]
fn default_fills_missing_values() {
    assert_eq!(render(r#"{{ input.nope | default("none") }}"#), RenderResult { text: "none".into(), ..Default::default() });
    assert_eq!(text(r#"{{ nodes.Fetch.output.nil | default("x") }}"#), "x");
    assert_eq!(text(r#"{{ nodes.Fetch.output.empty | default("x") }}"#), "x");
    assert_eq!(text(r#"{{ input.a | default("x") }}"#), "1");
    assert_eq!(text("{{ input.nope | default(3) }}"), "3");
    assert_eq!(text(r#"{{ input.nope | upper | default("later") }}"#), "later");
}

/// filters
#[test]
fn filters() {
    assert_eq!(text("{{ input | compact }}"), json::stringify(&ctx().input));
    for (src, expected) in [
        ("{{ input.list | json }}", "[\n  1,\n  2,\n  3\n]"),
        ("{{ nodes.Review.output.text | json }}", r#""Looks good\nline two\nline three""#),
        ("{{ input.nested.deep.value | upper }}", "X"),
        ("{{ project.name | upper | lower }}", "app"),
        (r#"{{ input.nope | default("  pad  ") | trim }}"#, "pad"),
        ("{{ nodes.Review.output.text | lines(2) }}", "Looks good\nline two"),
        ("{{ nodes.Review.output.text | lines(0) }}", ""),
        ("{{ input.list | first }}", "1"),
        ("{{ input.list | last }}", "3"),
        ("{{ nodes.Fetch.output.tickets | last }}", "{\n  \"key\": \"A-2\"\n}"),
        ("{{ project.name | first }}", "a"),
        ("{{ input.list | length }}", "3"),
        ("{{ project.name | length }}", "3"),
        ("{{ input.nested | length }}", "1"),
        ("{{ input.list.length }}", "3"),
    ] {
        assert_eq!(text(src), expected, "{src}");
    }
}

/// filter misuse warns and renders empty
#[test]
fn filter_misuse_warns() {
    let first = render("{{ input.a | first }}");
    assert_eq!(first.text, "");
    assert_eq!(first.warnings.len(), 1);
    assert_eq!(render("{{ input.a | length }}").warnings.len(), 1);
    assert_eq!(text(r#"{{ nodes.Fetch.output.empty | first | default("-") }}"#), "-");
}

/// a cyclic value warns rather than throwing. A `Value` cannot hold a cycle: one nested too deep to be written stands in.
#[test]
fn an_unserializable_value_warns() {
    let deep = with_input((0..600).fold(json!({}), |inner, _| json!({"self": inner})));
    let result = render_in("{{ input | json }}", &deep);
    assert_eq!(result.text, "");
    assert_eq!(result.warnings.len(), 1);
    assert_eq!(render_in("{{ input }}", &deep).text, "");
}

/// broken expressions stay as written and warn
#[test]
fn broken_expressions_stay_as_written() {
    let result = render("a {{ oops }} b {{ input.a }}");
    assert_eq!(result.text, "a {{ oops }} b 1");
    assert_eq!(result.warnings.len(), 1);
}

/// escapeValue applies to inserted values only
#[test]
fn escape_value_applies_to_inserted_values() {
    let opts = RenderOptions { escape_value: Some(Box::new(|text| text.replace('{', "{{").replace('}', "}}"))), ..Default::default() };
    assert_eq!(render_template("{date} {{ input.v }}", &with_input(json!({"v": "{diff}"})), opts).text, "{date} {{diff}}");
}

// --- safety ---

/// never reads inherited properties
#[test]
fn never_reads_inherited_properties() {
    for src in [
        "{{ input.toString }}",
        "{{ input.hasOwnProperty }}",
        "{{ input.valueOf }}",
        "{{ input.list.map }}",
        "{{ project.name.length }}",
        "{{ input.a.toFixed }}",
        "{{ run.__defineGetter__ }}",
    ] {
        let result = render(src);
        assert_eq!(result.text, "", "{src}");
        assert_eq!(result.warnings.len(), 1, "{src}");
    }
}

/// does not traverse non-plain objects. A `Value` holds none (no Date, no class instance), so only the plain one is left.
#[test]
fn traverses_plain_objects() {
    assert_eq!(render_in("{{ input.b.k }}", &with_input(json!({"b": {"k": "v"}}))).text, "v");
}

/// own JSON keys that look dangerous are refused at parse time
#[test]
fn dangerous_keys_are_refused() {
    let result = render_in(r#"{{ input["__proto__"].x }}"#, &with_input(json!({"__proto__": {"x": 1}})));
    assert_eq!(result.text, r#"{{ input["__proto__"].x }}"#);
    assert_eq!(result.warnings.len(), 1);
}

/// secrets must name exactly one secret
#[test]
fn secrets_name_exactly_one() {
    assert_eq!(text("{{ secrets.TOKEN }}"), "s3cret-value");
    let bare = render("{{ secrets }}");
    assert_eq!(bare.text, "");
    assert_eq!(bare.warnings.len(), 1);
    assert_eq!(text("{{ secrets | json }}"), "");
    assert_eq!(text("{{ secrets.TOKEN.length }}"), "");
    assert_eq!(text("{{ secrets.NOPE }}"), "");
    assert_eq!(text("{{ secrets[0] }}"), "");
    assert_eq!(text(r#"{{ secrets.NOPE | default("d") }}"#), "d");
}

/// a context missing a root reads as missing
#[test]
fn a_missing_root_reads_as_missing() {
    let partial = ExpressionContext::default();
    assert_eq!(render_in("{{ input.a }}", &partial).text, "");
    assert_eq!(render_in("{{ trigger }}", &partial).warnings.len(), 1);
}

// --- renderTemplateValue ---

/// a single expression yields the raw value
#[test]
fn a_single_expression_yields_the_raw_value() {
    assert_eq!(value("{{ input.list }}"), Some(json!([1, 2, 3])));
    assert_eq!(value("  {{ input.a }}\n"), Some(json!(1)));
    assert_eq!(value("{{ input.nested.deep.value | upper }}"), Some(json!("X")));
    assert_eq!(value("{{ input.list | length }}"), Some(json!(3)));
    let missing = render_template_value("{{ input.nope }}", &ctx(), RenderValueOptions::default());
    assert_eq!(missing.value, None);
    assert_eq!(missing.warnings.len(), 1);
}

/// anything else renders as text
#[test]
fn anything_else_renders_as_text() {
    assert_eq!(value("n={{ input.a }}"), Some(json!("n=1")));
    assert_eq!(value("{{ input.a }}{{ input.a }}"), Some(json!("11")));
    assert_eq!(value("plain"), Some(json!("plain")));
    assert_eq!(value("{{ bad }}"), Some(json!("{{ bad }}")));
}

// --- references ---

/// hasTemplate: workflow expressions only
#[test]
fn has_template_sees_workflow_expressions_only() {
    assert!(has_template("echo {{ input.a }}"));
    assert!(has_template("echo {{ nodes.A.output"), "an unclosed expression is still an attempt");
    assert!(has_template("echo {{ secrets.X | nope }}"), "a broken expression with a root");
    assert!(!has_template("docker inspect -f '{{.State.Status}}' app"));
    assert!(!has_template(r"echo \{{ input }}"));
    assert!(!has_template("echo $HOME"));
}

// --- rewriteNodeReferences ---

/// rewrites dot and bracket references, preserving the rest
#[test]
fn rewrites_references() {
    let src = "A {{nodes.Old.output.text}} B {{ nodes['Old'].status | upper }} C {{ nodes.Older.output }} D {{ input.Old }}";
    assert_eq!(
        rewrite_node_references(src, "Old", "New"),
        "A {{nodes.New.output.text}} B {{ nodes['New'].status | upper }} C {{ nodes.Older.output }} D {{ input.Old }}"
    );
    assert_eq!(rewrite_node_references(r#"{{ nodes["Old"] }}"#, "Old", "N2"), r#"{{ nodes["N2"] }}"#);
}

/// leaves escapes, broken expressions and unrelated text alone
#[test]
fn leaves_unrelated_text_alone() {
    let src = r"\{{ nodes.Old.output }} {{ nodes.Old.output | nope }} nodes.Old";
    assert_eq!(rewrite_node_references(src, "Old", "New"), src);
    assert_eq!(rewrite_node_references("{{ nodes.Old }}", "Old", "Old"), "{{ nodes.Old }}");
}

// --- renderTemplate maxLength ---

fn render_max(src: &str, context: &ExpressionContext, max: usize) -> RenderResult {
    render_template(src, context, RenderOptions { max_length: Some(max), ..Default::default() })
}

/// stops appending past the budget, cuts there and evaluates nothing after
#[test]
fn stops_at_the_budget() {
    let capped = render_max("{{ input.text }}{{ input.nope }}", &with_input(json!({"text": "abcdef"})), 4);
    assert_eq!(capped.truncated, Some(true));
    assert_eq!(capped.text, "abcd");
    assert!(!capped.warnings.iter().any(|w| w.contains("input.nope")), "nothing after the cut is evaluated");
    assert_eq!(render_max("a{{ input.a }}", &ctx(), 10), RenderResult { text: "a1".into(), ..Default::default() });
    assert_eq!(render_max("😀😀", &ctx(), 3).text, "😀", "never half a surrogate pair");
}

/// applies to renderTemplateValue's text, never to a lone expression's value
#[test]
fn the_budget_spares_a_lone_value() {
    let run = |src: &str, max: usize| render_template_value(src, &ctx(), RenderValueOptions { max_length: Some(max) });
    assert_eq!(run("{{ input.list }}", 1), RenderValueResult { value: Some(json!([1, 2, 3])), ..Default::default() });
    assert_eq!(
        run("x{{ input.list | compact }}", 3),
        RenderValueResult { value: Some(json!("x[1")), warnings: vec![], truncated: Some(true) }
    );
}

/// Port: offsets are UTF-16 units, also behind text that is longer in UTF-8.
#[test]
fn spans_are_utf16_units() {
    let src = "é😀 {{ nodes['Größe'].output }} ü";
    let found = &template_references(src)[0];
    assert_eq!((found.start, found.end, found.path[0].as_str()), (4, 31, Some("Größe")));
    assert_eq!(rewrite_node_references(src, "Größe", "😀x"), "é😀 {{ nodes['😀x'].output }} ü");
}

/// Port: the whole text of every syntax error, and the root it names.
#[test]
fn syntax_error_texts() {
    for (src, message, root) in [
        ("{{ }}", "Empty expression", None),
        ("{{ foo.bar }}", r#"Unknown "foo" — an expression starts with one of nodes, input, trigger, run, project, secrets, workflow, loop"#, Some("foo")),
        (r#"{{ "x" }}"#, "An expression starts with one of nodes, input, trigger, run, project, secrets, workflow, loop — not a text literal", None),
        ("{{ ) }}", r#"An expression starts with one of nodes, input, trigger, run, project, secrets, workflow, loop — not ")""#, None),
        ("{{ 1.50 }}", r#"An expression starts with one of nodes, input, trigger, run, project, secrets, workflow, loop — not "1.5""#, None),
        ("{{ input. }}", r#"Expected a name after ".", found the end of the expression"#, Some("input")),
        (r#"{{ input."a" }}"#, r#"Expected a name after ".", found a text literal"#, Some("input")),
        ("{{ input.list.0 }}", "Use [0] to read a list item, not .0", Some("input")),
        ("{{ input.list.-1.50 }}", "Use [-1.5] to read a list item, not .-1.5", Some("input")),
        ("{{ input[-1] }}", "A list index is a whole number, 0 or more", Some("input")),
        ("{{ input[a] }}", r#"Expected a list index or a quoted key after "[", found "a""#, Some("input")),
        ("{{ input[ }}", r#"Expected a list index or a quoted key after "[", found the end of the expression"#, Some("input")),
        ("{{ input[0 }}", r#"Expected "]", found the end of the expression"#, Some("input")),
        ("{{ input[0) }}", r#"Expected "]", found ")""#, Some("input")),
        ("{{ input | }}", r#"Expected a filter name after "|", found the end of the expression"#, Some("input")),
        ("{{ input | nope }}", r#"Unknown filter "nope" — filters: json, compact, default, trim, lines, first, last, length, upper, lower"#, Some("input")),
        ("{{ input | default }}", r#"The filter "default" takes 1 argument"#, Some("input")),
        ("{{ input | json(1) }}", r#"The filter "json" takes no arguments"#, Some("input")),
        (r#"{{ input | lines("a") }}"#, "lines(n) takes a whole number, e.g. lines(20)", Some("input")),
        ("{{ input | lines(-1) }}", "lines(n) takes a whole number, e.g. lines(20)", Some("input")),
        ("{{ input | default(1,2) }}", r#"The filter "default" takes 1 argument"#, Some("input")),
        ("{{ input | default(x) }}", r#"A filter argument is a quoted text, a number, true, false or null — not "x""#, Some("input")),
        ("{{ input | default(1 2) }}", r#"Expected ")", found "2""#, Some("input")),
        (r#"{{ input | default("a) }}"#, "A text literal is not closed (missing quote)", Some("input")),
        ("{{ input input }}", r#"Unexpected "input" — use "|" before a filter"#, Some("input")),
        (r#"{{ input | json "x" }}"#, r#"Unexpected a text literal — use "|" before a filter"#, Some("input")),
        ("{{ input ] }}", r#"Unexpected "]" — use "|" before a filter"#, Some("input")),
        ("{{ input.__proto__ }}", r#""__proto__" cannot be read in an expression"#, Some("input")),
        ("{{ input é }}", r#"Unexpected character "é""#, Some("input")),
        ("{{ input 😀 }}", r#"Unexpected character "�""#, Some("input")),
        ("{{ input[1111111111111111111111111111111111111111] }}", "The number 11111111111111111111… is too long", Some("input")),
        ("{{ input[9007199254740993] }}", "A list index is a whole number, 0 or more", Some("input")),
        ("x {{ \u{a0}input.a", r#"An expression is not closed: "{{" without "}}" (write \{{ for literal braces)"#, Some("input")),
        ("{{ .State }}", r#"An expression starts with one of nodes, input, trigger, run, project, secrets, workflow, loop — not ".""#, None),
        (r#"{{ input['a\"#, r#"An expression is not closed: "{{" without "}}" (write \{{ for literal braces)"#, Some("input")),
    ] {
        let errors = parse_template(src).errors;
        assert_eq!(errors.iter().map(|error| (error.message.as_str(), error.root.as_deref())).collect::<Vec<_>>(), [(message, root)], "{src}");
    }
    let too_long = format!("{{{{ input | default(\"{}\") }}}}", "a".repeat(4097));
    assert_eq!(parse_template(&too_long).errors[0].message, "A text literal is longer than 4096 characters");
    let deep = format!("{{{{ input{} }}}}", ".a".repeat(33));
    assert_eq!(parse_template(&deep).errors[0].message, "A path is at most 32 steps deep");
    let filters = format!("{{{{ input{} }}}}", " | trim".repeat(17));
    assert_eq!(parse_template(&filters).errors[0].message, "At most 16 filters");
}

/// Port: the text and the whole warning of what an expression reads.
#[test]
fn values_and_warning_texts() {
    let context = ExpressionContext {
        nodes: [
            ("b".to_owned(), state("succeeded", Some(json!({"x": 1})), None)),
            ("10".to_owned(), state("failed", None, Some(json!(null)))),
            ("2".to_owned(), state("skipped", None, None)),
        ]
        .into(),
        input: Some(json::parse(r#"{"a":1,"big":1e21,"neg":-0,"f":1.5,"list":[1,2,null],"e":[],"s":"İΣ aΣ\r\nß😀","o":{"b":1,"2":2,"1":3}}"#).unwrap()),
        trigger: Some(json!(null)),
        run: Some(json!({})),
        secrets: [("TOKEN".to_owned(), "s3cret-value".to_owned())].into(),
        r#loop: Some(ExpressionLoopContext { pass: 2, feedback: None }),
        ..Default::default()
    };
    for (src, expected, warning) in [
        ("{{ nodes }}", "{\n  \"2\": {\n    \"status\": \"skipped\"\n  },\n  \"10\": {\n    \"status\": \"failed\",\n    \"error\": null\n  },\n  \"b\": {\n    \"output\": {\n      \"x\": 1\n    },\n    \"status\": \"succeeded\"\n  }\n}", None),
        ("{{ nodes | compact }}", r#"{"2":{"status":"skipped"},"10":{"status":"failed","error":null},"b":{"output":{"x":1},"status":"succeeded"}}"#, None),
        ("{{ nodes | length }}", "3", None),
        ("{{ nodes[10].error }}", "null", None),
        ("{{ nodes[2].output }}", "", Some("{{ nodes[2].output }} is empty: nothing at nodes[2].output")),
        ("{{ nodes.b | length }}", "2", None),
        ("{{ nodes.b | compact }}", r#"{"output":{"x":1},"status":"succeeded"}"#, None),
        ("{{ nodes.q }}", "", Some("{{ nodes.q }} is empty: nothing at nodes.q")),
        (r#"{{ nodes["q r"].x }}"#, "", Some(r#"{{ nodes["q r"].x }} is empty: nothing at nodes["q r"]"#)),
        (r#"{{ input["q\"r é"] }}"#, "", Some(r#"{{ input["q\"r é"] }} is empty: nothing at input["q\"r é"]"#)),
        ("{{ input.big }}|{{ input.neg }}|{{ input.f }}", "1e+21|0|1.5", None),
        ("{{ input.s | lower }}", "i̇ς aς\r\nß😀", None),
        ("{{ input.s | upper }}", "İΣ AΣ\r\nSS😀", None),
        ("{{ input.s | length }}", "9", None),
        ("{{ input.s | last }}", "😀", None),
        ("{{ input.s | lines(1) }}", "İΣ aΣ", None),
        ("{{ input.list | last }}", "null", None),
        ("{{ input.list[5] }}", "", Some("{{ input.list[5] }} is empty: nothing at input.list[5]")),
        (r#"{{ input.list["0"] }}"#, "", Some(r#"{{ input.list["0"] }} is empty: nothing at input.list["0"]"#)),
        ("{{ input.list[-0] }}", "1", None),
        ("{{ input.e | first }}", "", Some("{{ input.e | first }} is empty: nothing at input.e | first (empty)")),
        (r#"{{ input.e | first | default("") | first }}"#, "", Some(r#"{{ input.e | first | default("") | first }} is empty: nothing at input.e | first | default("") | first (empty)"#)),
        ("{{ input.a | first | default(7) }}", "7", Some(r#"{{ input.a | first | default(7) }}: "first" needs a list or a text"#)),
        ("{{ input.a | length }}", "", Some(r#"{{ input.a | length }}: "length" needs a list, a text or an object"#)),
        ("{{ input.o | compact }}", r#"{"1":3,"2":2,"b":1}"#, None),
        ("{{ input.o[1] }}", "3", None),
        ("{{ trigger }}", "null", None),
        ("{{ trigger.x }}", "", Some("{{ trigger.x }} is empty: nothing at trigger.x")),
        ("{{ trigger | default(-0) }}", "0", None),
        ("{{ project }}", "", Some("{{ project }} is empty: nothing at project")),
        ("{{ project | default(null) }}", "null", None),
        ("{{ secrets }}", "", Some("{{ secrets }}: name exactly one secret, e.g. secrets.API_TOKEN")),
        ("{{ secrets.A.B }}", "", Some("{{ secrets.A.B }}: name exactly one secret, e.g. secrets.API_TOKEN")),
        (r#"{{ secrets[0] | default("z") }}"#, "z", Some(r#"{{ secrets[0] | default("z") }}: name exactly one secret, e.g. secrets.API_TOKEN"#)),
        ("{{ secrets.NO }}", "", Some("{{ secrets.NO }} is empty: nothing at secrets.NO")),
        ("{{ secrets.TOKEN | first }}", "s", None),
        ("{{ loop }}", "{\n  \"pass\": 2\n}", None),
        ("{{ loop.feedback }}", "", Some("{{ loop.feedback }} is empty: nothing at loop.feedback")),
        ("{{ loop.pass | trim }}", "2", None),
        ("{{ workflow.name }}", "", Some("{{ workflow.name }} is empty: nothing at workflow")),
        ("{{ input.a.b }}", "", Some("{{ input.a.b }} is empty: nothing at input.a.b")),
    ] {
        let result = render_in(src, &context);
        assert_eq!((result.text.as_str(), result.warnings), (expected, warning.into_iter().map(str::to_owned).collect()), "{src}");
    }
}

/// Port: the engine always sets a block's `output`, `undefined` when it has none, and `Object.keys` counts it.
#[test]
fn length_counts_an_undefined_output() {
    assert_eq!(text("{{ nodes.Broken | length }}"), "3");
    assert_eq!(text("{{ nodes.Broken | default(1) | length }}"), "3");
    assert_eq!(text("{{ nodes.Broken.error | length }}"), "2");
    assert_eq!(text("{{ nodes.Review | length }}"), "2");
}
