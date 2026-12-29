//! Replays tests/golden/scenarios.json: every step must return or throw what the real better-sqlite3 did.
use rt_core::Result;
use serde_json::{Map, Value as Json, json};
use sqlite::{Database, Options, Param, Row, Value};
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
        Value::Blob(b) => json!({ "$blob": b }),
        Value::Real(r) if r.is_infinite() => json!({ "$number": if *r > 0.0 { "Infinity" } else { "-Infinity" } }),
        other => other.to_json(),
    }
}
/// The row as an object, whose key order `to_json` alone knows.
fn object(row: &Row) -> Json {
    let list = row.to_json().as_object().unwrap().keys().map(|k| json!([k, encoded(row.get(k).unwrap())])).collect::<Vec<_>>();
    json!({ "$entries": list })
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
        let db = &self.dbs[&name];
        let prepared = || db.prepare(step["sql"].as_str().unwrap());
        let params = params(&step["params"]);
        Ok(match op {
            "exec" => db.exec(step["sql"].as_str().unwrap()).map(|()| NULL)?,
            "pragma" if step["simple"] == true => {
                db.pragma_simple(step["source"].as_str().unwrap())?.map_or(json!({ "$undefined": true }), |v| encoded(&v))
            }
            "pragma" => db.pragma(step["source"].as_str().unwrap())?.iter().map(object).collect(),
            "close" => db.close().map(|()| NULL)?,
            "db" => json!({ "$entries": [
                ["name", self.away(db.name())], ["open", db.is_open()], ["inTransaction", db.in_transaction()]
            ] }),
            "all" => prepared()?.all(params)?.iter().map(object).collect(),
            "get" => prepared()?.get(params)?.map_or(json!({ "$undefined": true }), |r| object(&r)),
            "run" => {
                let r = prepared()?.run(params)?;
                json!({ "$entries": [["changes", r.changes], ["lastInsertRowid", r.last_insert_rowid]] })
            }
            other => panic!("unknown op {other}"),
        })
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
    assert!(count > 240, "only {count} steps");
    assert!(wrong.is_empty(), "{} of {count} differ:\n{}", wrong.len(), wrong.join("\n"));
}
