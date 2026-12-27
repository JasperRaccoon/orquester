//! Replays tests/golden/scenarios.json: every step must return or throw what the real better-sqlite3 did.
use rt_core::Result;
use serde_json::{Map, Value as Json, json};
use sqlite::{Database, Options, Param, Row, Statement, Value};
use std::collections::HashMap;

fn golden() -> Map<String, Json> {
    serde_json::from_str(include_str!("golden/scenarios.json")).unwrap()
}

/// The oracle's encoding of an argument.
fn param(v: &Json) -> Param {
    match v {
        Json::Object(o) => match (o.get("$bigint"), o.get("$blob")) {
            (Some(big), _) => Value::BigInt(big.as_str().unwrap().parse().unwrap()).into(),
            (_, Some(bytes)) => serde_json::from_value::<Vec<u8>>(bytes.clone()).map(Value::Blob).unwrap().into(),
            _ => Param::Named(o.iter().map(|(k, v)| (k.clone(), param(v))).collect()),
        },
        Json::Array(a) => Param::Array(a.iter().map(param).collect()),
        // The oracle's JSON writes -0 as 0; nothing below tells them apart.
        scalar => scalar.into(),
    }
}
fn params(v: &Json) -> Vec<Param> {
    v.as_array().map(|a| a.iter().map(param).collect()).unwrap_or_default()
}

/// A value in the oracle's encoding of a result.
fn encoded(v: &Value) -> Json {
    match v {
        Value::BigInt(i) => json!({ "$bigint": i.to_string() }),
        Value::Blob(b) => json!({ "$blob": b }),
        Value::Real(r) if r.is_infinite() => json!({ "$number": if *r > 0.0 { "Infinity" } else { "-Infinity" } }),
        other => other.to_json(),
    }
}
/// The row as JavaScript shaped it. The object shapes go through `to_json`, which is the only thing that knows them.
fn shaped(row: &Row, mode: &str) -> Json {
    match mode {
        "pluck" => encoded(row.value()),
        "raw" => row.values().iter().map(encoded).collect(),
        _ => {
            let typed: HashMap<&str, Json> = row.columns().iter().map(|c| (c.as_str(), encoded(row.get(c).unwrap()))).collect();
            entries(&row.to_json(), &typed)
        }
    }
}
fn entries(object: &Json, typed: &HashMap<&str, Json>) -> Json {
    let list = object.as_object().unwrap().iter().map(|(k, v)| match v {
        // `expand` nests one level; there the plain JSON is enough.
        Json::Object(inner) if inner.get("type") != Some(&json!("Buffer")) => json!([k, entries(v, &HashMap::new())]),
        _ => json!([k, typed.get(k.as_str()).unwrap_or(v)]),
    });
    json!({ "$entries": list.collect::<Vec<_>>() })
}

struct Replay {
    dir: tempfile::TempDir,
    dbs: HashMap<String, Database>,
}
const NULL: Json = Json::Null;

impl Replay {
    fn here(&self, s: &Json) -> String {
        s.as_str().unwrap().replace("{dir}", self.dir.path().to_str().unwrap())
    }
    fn away(&self, s: &str) -> String {
        s.replace(self.dir.path().to_str().unwrap(), "{dir}")
    }
    fn prepared(&self, db: &Database, step: &Json) -> Result<(Statement, String)> {
        let mut stmt = db.prepare(step["sql"].as_str().unwrap())?;
        let mut shape = "flat".to_owned();
        for call in step["modes"].as_array().into_iter().flatten() {
            let (method, on) = (call[0].as_str().unwrap(), call[1].as_bool().unwrap());
            stmt = match method {
                "pluck" => stmt.pluck(on),
                "raw" => stmt.raw(on),
                "expand" => stmt.expand(on),
                _ => stmt.safe_integers(on),
            }?;
            if method != "safeIntegers" {
                if on {
                    shape = method.to_owned();
                } else if shape == method {
                    shape = "flat".to_owned();
                }
            }
        }
        Ok((stmt, shape))
    }
    fn call(&self, stmt: &Statement, shape: &str, method: &str, params: Vec<Param>) -> Result<Json> {
        Ok(match method {
            "all" => stmt.all(params)?.iter().map(|r| shaped(r, shape)).collect(),
            "get" => stmt.get(params)?.map_or(json!({ "$undefined": true }), |r| shaped(&r, shape)),
            "iterate" => stmt.iterate(params)?.map(|r| r.map(|r| shaped(&r, shape))).collect::<Result<_>>()?,
            "run" => {
                let r = stmt.run(params)?;
                json!({ "$entries": [["changes", r.changes], ["lastInsertRowid", r.last_insert_rowid]] })
            }
            "bind" => stmt.bind(params).map(|_| NULL)?,
            other => panic!("unknown method {other}"),
        })
    }
    fn step(&mut self, step: &Json) -> Result<Json> {
        let name = step["db"].as_str().unwrap_or("main").to_owned();
        let op = step["op"].as_str().unwrap();
        match op {
            "open" => {
                let options = &step["options"];
                let options = Options {
                    readonly: options["readonly"] == true,
                    file_must_exist: options["fileMustExist"] == true,
                    timeout: options["timeout"].as_i64(),
                };
                let db = Database::open(&self.here(&step["file"]), options)?;
                self.dbs.insert(name, db);
                return Ok(NULL);
            }
            "garbage" => {
                std::fs::write(self.here(&step["file"]), step["text"].as_str().unwrap()).unwrap();
                return Ok(NULL);
            }
            _ => {}
        }
        let db = self.dbs[&name].clone();
        Ok(match op {
            "exec" => db.exec(step["sql"].as_str().unwrap()).map(|()| NULL)?,
            "pragma" if step["simple"] == true => {
                db.pragma_simple(step["source"].as_str().unwrap())?.map_or(json!({ "$undefined": true }), |v| encoded(&v))
            }
            "pragma" => db.pragma(step["source"].as_str().unwrap())?.iter().map(|r| shaped(r, "flat")).collect(),
            "close" => db.close().map(|()| NULL)?,
            "db" => json!({ "$entries": [
                ["name", self.away(db.name())], ["open", db.is_open()], ["inTransaction", db.in_transaction()],
                ["readonly", db.readonly()], ["memory", db.memory()]
            ] }),
            "info" => {
                let (s, _) = self.prepared(&db, step)?;
                json!({ "$entries": [["reader", s.reader()], ["readonly", s.readonly()], ["source", s.source()], ["busy", s.busy()]] })
            }
            "columns" => {
                let columns = self.prepared(&db, step)?.0.columns()?;
                columns.iter().map(|c| entries(&serde_json::to_value(c).unwrap(), &HashMap::new())).collect()
            }
            "bound" => {
                let stmt = self.prepared(&db, step)?.0.bind(params(&step["bind"]))?;
                let calls = step["then"].as_array().unwrap().iter().map(|call| {
                    let call = call.as_array().unwrap();
                    let args = call[1..].iter().map(param).collect();
                    let outcome = outcome(self.call(&stmt, "flat", call[0].as_str().unwrap(), args), |s| s.to_owned());
                    entries(&outcome, &outcome.as_object().unwrap().iter().map(|(k, v)| (k.as_str(), nested(v))).collect())
                });
                calls.collect()
            }
            method => {
                let (stmt, shape) = self.prepared(&db, step)?;
                self.call(&stmt, &shape, method, params(&step["params"]))?
            }
        })
    }
}

/// The oracle encodes a step inside a step once more: its error is an object too.
fn nested(v: &Json) -> Json {
    match v {
        Json::Object(o) => match o.get("$entries") {
            Some(list) => json!({ "$entries": [["$entries", list]] }),
            None if o.len() == 1 => json!({ "$entries": o.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>() }),
            None => entries(v, &HashMap::new()),
        },
        Json::Array(a) => a.iter().map(nested).collect(),
        other => other.clone(),
    }
}

fn outcome(result: Result<Json>, away: impl Fn(&str) -> String) -> Json {
    match result {
        Ok(value) => json!({ "value": value }),
        Err(e) => {
            let mut error = json!({ "name": e.name(), "message": away(e.message()) });
            if let Some(code) = e.code() {
                error["code"] = code.into();
            }
            json!({ "error": error })
        }
    }
}

/// A number too big for an integer to stand for exactly, however it was written, is the double JavaScript has.
fn doubled(v: &Json) -> Json {
    match v {
        Json::Number(n) => n.as_f64().filter(|f| f.abs() > 2f64.powi(53)).map_or(v.clone(), |f| json!(f)),
        Json::Array(a) => a.iter().map(doubled).collect(),
        Json::Object(o) => Json::Object(o.iter().map(|(k, v)| (k.clone(), doubled(v))).collect()),
        other => other.clone(),
    }
}

#[test]
fn every_step_does_what_better_sqlite3_did() {
    let mut wrong = Vec::new();
    let mut count = 0;
    for (title, steps) in golden() {
        let mut replay = Replay { dir: tempfile::tempdir().unwrap(), dbs: HashMap::new() };
        replay.dbs.insert("main".into(), Database::new(":memory:").unwrap());
        for recorded in steps.as_array().unwrap() {
            count += 1;
            let step = &recorded["step"];
            let result = replay.step(step);
            let actual = outcome(result, |s| replay.away(s));
            let mut expected = recorded.as_object().unwrap().clone();
            expected.shift_remove("step");
            // Compared as text: the order of a row's keys counts.
            let (actual, expected) = (doubled(&actual).to_string(), doubled(&Json::Object(expected)).to_string());
            if actual != expected {
                wrong.push(format!("{title}: {step}\n  expected {expected}\n  actual   {actual}"));
            }
        }
    }
    assert!(count > 250, "only {count} steps");
    assert!(wrong.is_empty(), "{} of {count} differ:\n{}", wrong.len(), wrong.join("\n"));
}
