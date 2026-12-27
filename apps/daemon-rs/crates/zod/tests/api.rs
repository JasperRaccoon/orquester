//! The parts of the API the replay does not reach, against `golden/api.json` (written by `oracle/api.mjs` on Node).
use rt::ErrorClass;
use rt::json::{self, Value, stringify};
use serde::Deserialize;
use serde_json::json;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use zod::mcp::{normalize_object_schema, object_from_shape, to_json_schema_compat, tool_input_schema};
use zod::{
    DatetimeOptions, ErrorMapCtx, FlattenedError, IpVersion, IssueData, JsonSchemaOptions, NEVER, ParseParams, PipeStrategy, Schema, UNDEFINED, Val, ZodError,
    ZodIssue, ZodIssueCode, ZodParams, default_error_map, schema, set_error_map, z, zod_to_json_schema,
};

fn golden() -> Value {
    json::parse(include_str!("golden/api.json")).unwrap()
}
#[track_caller]
fn same(got: &(impl serde::Serialize + ?Sized), want: &Value) {
    assert_eq!(stringify(got), stringify(want));
}
fn wrong(schema: &Schema, data: Value) -> ZodError {
    schema.safe_parse(&data).unwrap_err()
}
fn plain(schema: &Schema) -> Value {
    zod_to_json_schema(schema, &JsonSchemaOptions::default())
}

schema! {
    static ID = z::string().min(1);
    static FORM = z::object([
        ("name", z::string().min(2)),
        ("list", z::array(z::union([z::string(), z::object([("id", z::number())])]))),
        ("10", z::boolean()),
        ("2", z::string()),
    ])
    .strict()
    .super_refine(|_, ctx| ctx.add_issue(IssueData::custom("never seen")));
    /// Recursive through its own static.
    static TREE = z::lazy(|| z::object([("v", z::number()), ("next", TREE.optional())]));
}

#[test]
fn errors_read_as_in_js() {
    let g = golden();
    let data = json!({ "name": "x", "list": ["a", 5, { "id": "z" }], "10": 0, "2": 1, "extra": 1, "more": 2 });
    let e = wrong(&FORM, data.clone());
    assert_eq!(e.message(), g["message"].as_str().unwrap());
    assert_eq!(e.to_string(), g["string"].as_str().unwrap());
    assert_eq!(stringify(&e), g["json"].as_str().unwrap());
    same(&e.flatten(), &g["flatten"]);
    same(&e.flatten_with(|i| i.code), &g["flattenCodes"]);
    same(&e.format(), &g["format"]);
    same(&e.format_with(|i| json!({ "code": i.code })), &g["formatCodes"]);
    same(&ZodError::default().flatten(), &g["emptyFlatten"]);
    assert_eq!(ZodError::default().message(), g["emptyMessage"].as_str().unwrap());

    let first = e.first().unwrap();
    assert_eq!((first.code, first.path_join("."), first.get("expected")), (ZodIssueCode::InvalidType, "2".into(), Some("string".into())));
    let unknown = e.issues.iter().find(|i| i.code == "unrecognized_keys").unwrap();
    assert_eq!(unknown.keys(), ["extra", "more"]);
    assert!(unknown.get("fatal").is_none());

    // `throw` and `catch (error) { if (error instanceof z.ZodError) … }`.
    let thrown = FORM.parse(&data).unwrap_err();
    assert_eq!((thrown.name(), thrown.message()), ("ZodError", &*e.message()));
    assert_eq!(thrown.downcast_ref::<ZodError>(), Some(&e));
    assert_eq!(ErrorClass::name(&e), g["name"].as_str().unwrap());
}

#[test]
fn error_maps_apply_from_the_inside_out() {
    let g = golden();
    let own = |issue: &ZodIssue, ctx: &ErrorMapCtx| format!("own {}: {}", issue.code, ctx.default_error);
    let mapped = z::object([
        ("a", z::string().params(ZodParams { error_map: Some(Rc::new(own)), ..Default::default() })),
        ("b", z::number().max(3).message("at most three")),
        ("c", z::enum_(["x", "y"])),
    ]);
    let all = json!({ "a": 1, "b": 9, "c": "z" });
    same(&wrong(&mapped, all.clone()).issues, &g["schemaMap"]);

    let contextual = |issue: &ZodIssue, ctx: &ErrorMapCtx| {
        let data = ctx.data.map_or("undefined".into(), stringify);
        format!("[{} at {} of {data}] {}", issue.code, issue.path_join("."), ctx.default_error)
    };
    let params = ParseParams { path: vec!["root".into(), 3.into()], error_map: Some(Rc::new(contextual)) };
    same(&mapped.safe_parse_with(&json!({ "b": 9, "c": "z" }), &params).unwrap_err().issues, &g["contextualMap"]);

    set_error_map(Rc::new(|_, ctx| format!("global {}", ctx.default_error)));
    same(&wrong(&mapped, all).issues, &g["globalMap"]);
    set_error_map(Rc::new(|issue, _| default_error_map(issue)));

    let texts = || z::string().params(ZodParams { required_error: Some("needed".into()), invalid_type_error: Some("text only".into()), ..Default::default() });
    let one = z::enum_(["a"]).params(ZodParams { message: Some("pick one".into()), ..Default::default() });
    let issues = [
        texts().safe_parse(None).unwrap_err(),
        wrong(&texts(), json!(5)),
        wrong(&one, json!("b")),
        wrong(&z::object::<&str>([]).strict().message("nothing else"), json!({ "a": 1 })),
        wrong(&z::number().safe().message("too far"), json!(1e300)),
    ];
    same(&issues.map(|e| e.issues), &g["params"]);
}

#[test]
fn closures_get_and_give_undefined() {
    let g = golden();
    let caught = z::string().catch_fn(|ctx| format!("{} ({})", ctx.error.issues[0].message, ctx.input.as_ref().map_or("undefined".into(), stringify)));
    same(&[caught.parse(&json!(5)).unwrap(), caught.parse(None).unwrap()], &g["catches"]);
    let long = z::string().refine_with(
        |v| v.str().len() < 3,
        |v| IssueData::new(ZodIssueCode::Custom).message(format!("{} is long", v.str())).path(["at"]).set("params", json!({ "n": v.str().len() })),
    );
    let issues = json::to_value(&wrong(&long, json!("long")).issues);
    for key in ["code", "message", "path", "params"] {
        assert_eq!(issues[0][key], g["refineWith"][0][key]);
    }

    let gone = z::object([("a", z::string().transform(|_| UNDEFINED)), ("b", z::any().transform(|v| v.is_undefined())), ("c", z::number().default_fn(|| 7))]);
    same(&gone.parse(&json!({ "a": "x" })).unwrap(), &json!({ "b": true, "c": 7 }));
    assert_eq!(z::string().optional().parse_opt(None).unwrap(), None);
    assert_eq!(z::string().catch(UNDEFINED).parse(&json!(1)).unwrap(), Value::Null);
    assert_eq!(z::string().optional().safe_parse(&Val(None)).unwrap(), Value::Null);
    let refused = z::string().transform_ctx(|v, ctx| {
        if v.str() != "ok" {
            ctx.add_issue(IssueData::custom("not ok"));
            return NEVER.into();
        }
        v
    });
    assert_eq!(wrong(&refused, json!("x")).issues[0].message, "not ok");
    assert_eq!(refused.parse(&json!("ok")).unwrap(), "ok");
}

#[test]
fn typed_results() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct Task {
        title: String,
        retries: u32,
        note: Option<String>,
    }
    let schema = z::object([("title", z::string().trim()), ("retries", z::number().int().default(3)), ("note", z::string().optional())]);
    let task = Task { title: "x".into(), retries: 3, note: None };
    assert_eq!(schema.parse_as::<Task>(&json!({ "title": " x " })).unwrap(), task);
    assert_eq!(schema.safe_parse_as::<Task>(&json!({ "title": " x " })).unwrap(), task);
    assert_eq!(schema.safe_parse_as::<Task>(&json!({})).unwrap_err().issues[0].path_join("."), "title");
    let FlattenedError { form_errors, field_errors } = wrong(&schema, json!({ "title": 1, "retries": 1.5 })).flatten();
    assert!(form_errors.is_empty());
    assert_eq!(field_errors.keys().collect::<Vec<_>>(), ["title", "retries"]);
}

#[test]
fn mistakes_in_a_schema_panic_with_zods_text() {
    let g = golden();
    let text = |f: &dyn Fn() -> Schema| *catch_unwind(AssertUnwindSafe(f)).unwrap_err().downcast::<String>().unwrap();
    let kind = |s: Schema| z::object([("kind", s)]);
    let cases = [
        text(&|| z::discriminated_union("kind", [kind(z::string())])),
        text(&|| z::discriminated_union("kind", [kind(z::literal("a")), kind(z::enum_(["b", "a"]))])),
    ];
    same(&cases.map(|t| format!("Error: {t}")), &g["discriminated"]);
    assert!(text(&|| z::string().strict()).starts_with("TypeError: schema.strict is not a function"));
}

#[test]
fn the_mcp_sdks_conversion() {
    let g = &golden()["mcp"];
    let empty = object_from_shape(&z::shape::<&str>([]));
    same(&to_json_schema_compat(&empty, PipeStrategy::Input), &g["input"]);
    same(&to_json_schema_compat(&empty, PipeStrategy::Output), &g["output"]);
    same(&empty.parse(&json!({ "a": 1 })).unwrap(), &g["parsed"]);
    let mut issues: Vec<Value> = [json!(5), json!("a"), json!(null), json!([]), json!(true)].iter().map(|v| json!(wrong(&empty, v.clone()).issues)).collect();
    issues.push(json!(empty.safe_parse(None).unwrap_err().issues));
    same(&issues, &g["issue"]);
    let full = object_from_shape(&z::shape([("a", z::string().describe("an a"))]));
    same(&tool_input_schema(Some(&full)), &g["full"]);
    same(&tool_input_schema(None), &json!({ "type": "object", "properties": {} }));
    let object = z::object([("a", z::string())]);
    let is_object = |s: &Schema| normalize_object_schema(s).is_some();
    same(&[is_object(&object), is_object(&object.refine(|_| true, ())), is_object(&z::string())], &g["normalized"]);
}

#[test]
fn a_static_is_one_schema_and_becomes_a_ref() {
    let g = golden();
    assert!(ID.same(&ID.clone()) && !ID.same(&z::string().min(1)));
    let built = |second: Schema| plain(&z::object([("a", ID.clone()), ("b", z::array(second))]));
    same(&[built(ID.clone()), built(z::string().min(1))], &g["refs"]);
    same(&plain(&TREE), &g["treeSchema"]);
}

#[test]
fn text_becomes_a_pattern_as_node_escapes_it() {
    for case in golden()["patterns"].as_array().unwrap() {
        let part = case[0].as_str().unwrap();
        let schema = z::object([("i", z::string().includes(part)), ("s", z::string().starts_with(part)), ("e", z::string().ends_with(part))]);
        same(&plain(&schema)["properties"], &case[1]);
    }
}

#[test]
fn string_formats_accept_what_node_accepts() {
    let g = &golden()["formats"];
    let s = z::string;
    let at = |precision, offset, local| s().datetime_with(DatetimeOptions { precision, offset, local });
    let formats = [
        ("email", s().email()),
        ("url", s().url()),
        ("emoji", s().emoji()),
        ("uuid", s().uuid()),
        ("nanoid", s().nanoid()),
        ("cuid", s().cuid()),
        ("cuid2", s().cuid2()),
        ("ulid", s().ulid()),
        ("base64", s().base64()),
        ("base64url", s().base64url()),
        ("jwt", s().jwt(None)),
        ("jwtHs", s().jwt(Some("HS256"))),
        ("ip", s().ip(None)),
        ("ip4", s().ip(Some(IpVersion::V4))),
        ("ip6", s().ip(Some(IpVersion::V6))),
        ("cidr", s().cidr(None)),
        ("cidr4", s().cidr(Some(IpVersion::V4))),
        ("cidr6", s().cidr(Some(IpVersion::V6))),
        ("datetime", s().datetime()),
        ("offset", at(None, true, false)),
        ("local", at(None, false, true)),
        ("precise", at(Some(3), false, false)),
        ("whole", at(Some(0), false, false)),
        ("date", s().date()),
        ("time", s().time(None)),
        ("timeMs", s().time(Some(3))),
        ("duration", s().duration()),
    ];
    assert_eq!(formats.len(), g["accepted"].as_object().unwrap().len());
    let named = |of: &dyn Fn(usize, &Value) -> bool| -> Vec<Value> {
        g["texts"].as_array().unwrap().iter().enumerate().filter(|(i, t)| of(*i, t)).map(|(_, t)| t.clone()).collect()
    };
    for (name, schema) in formats {
        let want = named(&|i, _| g["accepted"][name].as_array().unwrap().contains(&json!(i)));
        assert_eq!(named(&|_, t| schema.safe_parse(t).is_ok()), want, "{name}");
    }
}

#[test]
fn numbers_and_coercion() {
    let g = golden();
    let n = z::number;
    let checks = [
        ("tenth", n().multiple_of(0.1)),
        ("seven", n().multiple_of(1e-7)),
        ("three", n().multiple_of(3)),
        ("thousandth", n().multiple_of(0.001)),
        ("safe", n().safe()),
        ("int", n().int()),
        ("positive", n().positive()),
        ("nonnegative", n().nonnegative()),
    ];
    for (name, schema) in checks {
        for (i, number) in g["numbers"]["numbers"].as_array().unwrap().iter().enumerate() {
            let issues = schema.safe_parse(number).err().map(|e| e.issues);
            assert_eq!(stringify(&issues), stringify(&g["numbers"]["issues"][name][i]), "{name} {number}");
        }
    }
    let inputs = std::iter::once(None).chain(g["coerced"].as_array().unwrap().iter().map(Some));
    for (input, want) in inputs.zip(g["coerce"].as_array().unwrap()) {
        let all = [z::coerce::string(), z::coerce::number().finite(), z::coerce::boolean()].map(|s| match s.safe_parse(input) {
            Ok(v) => json!({ "ok": v }),
            Err(e) => json!({ "issues": e.issues }),
        });
        assert_eq!(stringify(&all), stringify(want), "{input:?}");
    }
}

#[test]
fn deep_and_large_input() {
    let g = golden();
    let deep = (0..200).fold(json!({ "v": "bad" }), |next, i| json!({ "v": i, "next": next }));
    let error = wrong(&TREE, deep.clone());
    let path = &error.issues[0].path;
    same(&json!({ "count": error.issues.len(), "depth": path.len(), "last": path[path.len() - 2..] }), &g["deep"]);
    let later = rt::runtime::run_test(false, async move { TREE.safe_parse_async(&deep).await });
    assert_eq!(later.unwrap_err(), error);

    let many = z::array(z::object([("t", z::string().max(2)), ("n", z::number())]));
    let mut items: Vec<Value> = vec![json!({ "t": "😀", "n": 1 }); 100_000];
    assert_eq!(many.parse(&Value::from(items.clone())).unwrap().as_array().unwrap().len(), items.len());
    items[99_999] = json!({ "t": "😀!", "n": 1 });
    assert_eq!(wrong(&many, items.into()).issues[0].path_join("/"), "99999/t");
}

/// `String(error)` of a `ZodError` is its message, without the class's name.
#[test]
fn a_thrown_error_prints_its_issues() {
    let error = z::string().parse(&json!(1)).unwrap_err();
    assert_eq!(error.name(), "ZodError");
    assert_eq!(error.to_string(), error.message());
}
