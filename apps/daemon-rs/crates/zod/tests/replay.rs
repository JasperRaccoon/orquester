//! Rebuilds the schemas of `golden/*.json` through the public API and replays what node recorded: results, issues, their
//! order in both modes, and every JSON Schema. `ZOD_GOLDEN=<file>` replays another recording of `oracle/*.mjs`.
use rt::json::{self, Map, Value, stringify};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use zod::mcp::to_json_schema_compat;
use zod::{DatetimeOptions, IpVersion, IssueData, JsonSchemaOptions, PathSegment, PipeStrategy, RefStrategy, RefinementCtx, Schema, UNDEFINED, Val, ZodIssueCode, ZodParams, z, zod_to_json_schema};

fn optional(v: &Value) -> Option<Value> {
    (v.get("$undefined") != Some(&Value::Bool(true))).then(|| v.clone())
}
fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap().into()
}
fn num(v: &Value) -> f64 {
    v.as_f64().unwrap()
}

struct Loader {
    graph: Vec<Value>,
    built: RefCell<HashMap<usize, Schema>>,
}
impl Loader {
    fn get(self: &Rc<Self>, id: usize) -> Schema {
        if let Some(s) = self.built.borrow().get(&id) {
            return s.clone();
        }
        let s = self.build(id);
        self.built.borrow_mut().insert(id, s.clone());
        s
    }
    fn build(self: &Rc<Self>, id: usize) -> Schema {
        let node = &self.graph[id];
        let kind = node["t"].as_str().unwrap();
        let coerce = node.get("coerce").is_some();
        if kind == "Lazy" {
            let (me, to) = (self.clone(), node["c"][0].as_u64().unwrap() as usize);
            return self.finish(node, z::lazy(move || me.get(to)));
        }
        let ids = node.get("c").and_then(Value::as_array).cloned().unwrap_or_default();
        let c: Vec<Schema> = ids.iter().map(|i| self.get(i.as_u64().unwrap() as usize)).collect();
        let first = || c[0].clone();
        let s = match kind {
            "String" => list(node, "checks").iter().fold(if coerce { z::coerce::string() } else { z::string() }, string_check),
            "Number" => list(node, "checks").iter().fold(if coerce { z::coerce::number() } else { z::number() }, number_check),
            "Boolean" if coerce => z::coerce::boolean(),
            "Boolean" => z::boolean(),
            "Undefined" => z::undefined(),
            "Null" => z::null(),
            "Any" => z::any(),
            "Unknown" => z::unknown(),
            "Never" => z::never(),
            "Void" => z::void(),
            "Literal" => z::literal(node["value"].clone()),
            "Enum" => z::enum_(list(node, "values").iter().map(|v| v.as_str().unwrap())),
            "NativeEnum" => z::native_enum(node["values"].as_object().unwrap().clone()),
            "Array" => {
                let mut s = z::array(first());
                for (key, set) in [("min", (|s, n| s.min(n)) as fn(&Schema, f64) -> Schema), ("max", |s, n| s.max(n)), ("exact", |s, n| s.length(n))] {
                    if let Some(limit) = node[key].as_object() {
                        s = with_message(set(&s, num(&limit["value"])), &node[key]);
                    }
                }
                s
            }
            "Object" => {
                let keys = list(node, "keys");
                let s = z::object(keys.iter().map(|k| k.as_str().unwrap()).zip(c.iter().cloned()));
                let s = match node["unknown"].as_str().unwrap() {
                    "strict" => s.strict(),
                    "passthrough" => s.passthrough(),
                    _ => s,
                };
                s.catchall(c[keys.len()].clone())
            }
            "Union" if node.get("method").is_some() && c.len() == 2 => first().or(c[1].clone()),
            "Union" => z::union(c.iter().cloned()),
            "DiscriminatedUnion" => z::discriminated_union(node["key"].as_str().unwrap(), c.iter().cloned()),
            "Intersection" if node.get("method").is_some() => first().and(c[1].clone()),
            "Intersection" => z::intersection(first(), c[1].clone()),
            "Tuple" => {
                let (items, rest) = c.split_at(c.len() - (node["rest"] == true) as usize);
                let s = z::tuple(items.iter().cloned());
                rest.iter().fold(s, |s, rest| s.rest(rest.clone()))
            }
            "Record" => z::record(first(), c[1].clone()),
            "Optional" if node.get("bare").is_some() => z::optional(first()),
            "Nullable" if node.get("bare").is_some() => z::nullable(first()),
            "Optional" => first().optional(),
            "Nullable" => first().nullable(),
            "Branded" => first().brand(),
            "Readonly" => first().readonly(),
            "Default" => first().default(Val(optional(&node["value"]))),
            "Catch" => first().catch(Val(optional(&node["value"]))),
            "Pipeline" => first().pipe(c[1].clone()),
            "Effects" => self.effect(id, first()),
            other => panic!("{other}"),
        };
        self.finish(node, s)
    }
    fn finish(&self, node: &Value, s: Schema) -> Schema {
        let own = |key: &str| node.get("errors").and_then(|e| e.get(key)).and_then(Value::as_str).map(String::from);
        let wanted = node.get("d").and_then(Value::as_str);
        let mut s = s;
        let (required, wrong, all) = (own("required"), own("type"), own("enum"));
        if required.is_some() || wrong.is_some() || all.is_some() {
            let params = match all {
                Some(message) => ZodParams { message: Some(message), ..Default::default() },
                None => ZodParams { required_error: required, invalid_type_error: wrong, ..Default::default() },
            };
            s = s.params(ZodParams { description: s.description().map(String::from), ..params });
        }
        if let Some(message) = own("strict") {
            s = s.message(message);
        }
        match (s.description(), wanted) {
            (a, b) if a == b => s,
            (_, Some(d)) => s.describe(d),
            (a, None) => panic!("{} should not inherit the description {a:?}", node["t"]),
        }
    }
    /// A closure that does what the recorded one did with the same value, and refuses any other value.
    fn effect(&self, id: usize, inner: Schema) -> Schema {
        let node = &self.graph[id];
        let calls: Map<String, Value> = node["calls"].as_object().unwrap().clone();
        let replay = move |v: &Val, ctx: &RefinementCtx| {
            let key = v.as_ref().map_or("undefined".to_string(), stringify);
            let call = calls.get(&key).unwrap_or_else(|| panic!("closure {id} was never called with {key}"));
            call[0].as_array().unwrap().iter().for_each(|issue| ctx.add_issue(issue_data(issue)));
            call.get(1).map_or(UNDEFINED, |out| Val(optional(out)))
        };
        match node["effect"].as_str().unwrap() {
            "refinement" => inner.super_refine(move |v, ctx| {
                replay(v, ctx);
            }),
            "transform" => inner.transform_ctx(move |v, ctx| replay(&v, ctx)),
            _ => z::preprocess_ctx(move |v, ctx| replay(&v, ctx), inner),
        }
    }
}
fn list<'a>(node: &'a Value, key: &str) -> &'a [Value] {
    node[key].as_array().unwrap()
}
fn with_message(s: Schema, check: &Value) -> Schema {
    match check.get("message").and_then(Value::as_str) {
        Some(message) => s.message(message),
        None => s,
    }
}
fn string_check(s: Schema, c: &Value) -> Schema {
    let part = || c["value"].as_str().unwrap();
    let version = c.get("version").map(|v| if v == "v4" { IpVersion::V4 } else { IpVersion::V6 });
    let precision = c.get("precision").and_then(Value::as_u64).map(|n| n as u32);
    let next = match c["kind"].as_str().unwrap() {
        "min" => s.min(num(&c["value"])),
        "max" => s.max(num(&c["value"])),
        "length" => s.length(num(&c["value"])),
        "trim" => s.trim(),
        "toLowerCase" => s.to_lower_case(),
        "toUpperCase" => s.to_upper_case(),
        "includes" => match c.get("position").and_then(Value::as_u64) {
            Some(at) => s.includes_from(part(), at as usize),
            None => s.includes(part()),
        },
        "startsWith" => s.starts_with(part()),
        "endsWith" => s.ends_with(part()),
        "regex" => s.regex(&rt::Regex::new(c["regex"][0].as_str().unwrap(), c["regex"][1].as_str().unwrap()).unwrap()),
        "email" => s.email(),
        "url" => s.url(),
        "emoji" => s.emoji(),
        "uuid" => s.uuid(),
        "nanoid" => s.nanoid(),
        "cuid" => s.cuid(),
        "cuid2" => s.cuid2(),
        "ulid" => s.ulid(),
        "base64" => s.base64(),
        "base64url" => s.base64url(),
        "jwt" => s.jwt(c.get("alg").and_then(Value::as_str)),
        "ip" => s.ip(version),
        "cidr" => s.cidr(version),
        "datetime" => s.datetime_with(DatetimeOptions { precision, offset: c["offset"] == true, local: c["local"] == true }),
        "date" => s.date(),
        "time" => s.time(precision),
        "duration" => s.duration(),
        other => panic!("{other}"),
    };
    with_message(next, c)
}
fn number_check(s: Schema, c: &Value) -> Schema {
    let inclusive = c.get("inclusive") == Some(&true.into());
    let next = match c["kind"].as_str().unwrap() {
        "int" => s.int(),
        "min" if inclusive => s.min(num(&c["value"])),
        "min" => s.gt(num(&c["value"])),
        "max" if inclusive => s.max(num(&c["value"])),
        "max" => s.lt(num(&c["value"])),
        "multipleOf" => s.multiple_of(num(&c["value"])),
        "finite" => s.finite(),
        other => panic!("{other}"),
    };
    with_message(next, c)
}
fn issue_data(entries: &Value) -> IssueData {
    let entries = entries.as_array().unwrap();
    let code = entries.iter().find(|e| e[0] == "code").unwrap()[1].as_str().unwrap();
    use ZodIssueCode::*;
    let code = [Custom, TooSmall, InvalidType].into_iter().find(|c| c.as_str() == code).unwrap();
    entries.iter().filter(|e| e[0] != "code").fold(IssueData::new(code), |issue, entry| match (entry[0].as_str().unwrap(), entry.get(1)) {
        ("message", Some(v)) => issue.message(v.as_str().unwrap()),
        ("path", Some(v)) => {
            let steps = v.as_array().unwrap().iter();
            issue.path(steps.map(|s| s.as_u64().map_or_else(|| PathSegment::from(s.as_str().unwrap()), |i| PathSegment::Index(i as usize))))
        }
        ("message", None) => issue.opt_message(None),
        (_, None) => issue,
        (key, Some(v)) => issue.set(key, v.clone()),
    })
}

struct Report {
    seen: usize,
    wrong: usize,
}
impl Report {
    fn check(&mut self, what: impl Fn() -> String, got: String, want: String) {
        self.seen += 1;
        if got != want {
            self.wrong += 1;
            if self.wrong <= 12 {
                eprintln!("--- {}\n got {got}\nwant {want}", what());
            }
        }
    }
}

fn replay(file: &str) {
    let path = std::env::var("ZOD_GOLDEN").unwrap_or_else(|_| format!("{}/tests/golden/{file}", env!("CARGO_MANIFEST_DIR")));
    let mut golden = json::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let Value::Array(graph) = golden["graph"].take() else { panic!() };
    let loader = Rc::new(Loader { graph, built: RefCell::default() });
    let mut report = Report { seen: 0, wrong: 0 };
    let show = |r: Result<Option<Value>, zod::ZodError>| match r {
        Ok(v) => format!("ok {}", v.map_or("undefined".into(), |v| stringify(&v))),
        Err(e) => {
            assert_eq!(json::parse(&e.message()).unwrap(), json::to_value(&e.issues), "the message is the issues");
            format!("error {}", stringify(&e.issues))
        }
    };
    for case in list(&golden, "cases") {
        let root = case["root"].as_u64().unwrap() as usize;
        let schema = loader.get(root);
        let label = |what: &str| format!("#{root} {} {what}", case.get("name").map_or("", |n| n.as_str().unwrap()));
        for entry in list(case, "results") {
            let input = optional(&entry[0]);
            let expected = |i: usize| if entry[1] == 1 { show(Ok(optional(&entry[i]))) } else { format!("error {}", stringify(&entry[i])) };
            report.check(|| label(&stringify(&entry[0])), show(schema.safe_parse_opt(&input)), expected(2));
            let later = rt::runtime::run_test(false, {
                let (schema, input) = (schema.clone(), input.clone());
                async move { schema.safe_parse_async(&input).await }
            });
            let later = later.map(|v| Some(v).filter(|v| !v.is_null() || optional(&entry[2]).is_some()));
            report.check(|| label(&format!("async {}", stringify(&entry[0]))), show(later), expected(if entry.get(3).is_some() { 3 } else { 2 }));
        }
        let refs = |ref_strategy| zod_to_json_schema(&schema, &JsonSchemaOptions { ref_strategy, ..Default::default() });
        for (name, got) in [
            ("root", refs(RefStrategy::Root)),
            ("none", refs(RefStrategy::None)),
            ("relative", refs(RefStrategy::Relative)),
            ("seen", refs(RefStrategy::Seen)),
            ("input", to_json_schema_compat(&schema, PipeStrategy::Input)),
            ("output", to_json_schema_compat(&schema, PipeStrategy::Output)),
        ] {
            let want = case["json"].get(name).unwrap_or(&case["json"]["root"]);
            report.check(|| label(name), stringify(&got), stringify(want));
        }
    }
    eprintln!("{file}: {} comparisons, {} wrong", report.seen, report.wrong);
    assert_eq!(report.wrong, 0);
}

/// Every schema of the daemon, `packages/config` and `packages/api`, and the arguments of every MCP tool.
#[test]
fn the_repositorys_schemas_behave_as_in_node() {
    replay("repo.json");
}

/// Random schemas over every kind, check and modifier.
#[test]
fn random_schemas_behave_as_in_node() {
    replay("random.json");
}
