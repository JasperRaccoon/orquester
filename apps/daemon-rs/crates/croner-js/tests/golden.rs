//! Against croner's own answers (tests/oracle/golden.mjs). The vectors were made with TZ=Europe/Berlin.
use croner_js::{Cron, CronMode, CronOptions, CronPattern, DateInput, PatternOptions};
use rt_core::Result;
use serde_json::{Value, json};
use std::sync::LazyLock;

static GOLDEN: LazyLock<Value> = LazyLock::new(|| {
    unsafe { std::env::set_var("TZ", "Europe/Berlin") };
    let path = format!("{}/tests/golden/croner.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
});

fn rows(name: &str) -> &'static Vec<Value> {
    GOLDEN[name].as_array().unwrap()
}
fn outcome<T: Into<Value>>(result: Result<T>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value.into() }),
        Err(error) => json!({ "error": error.to_string() }),
    }
}
/// JSON wrote NaN and Infinity as null; the only options tried with those are "not a number" to croner.
fn num(options: &Value, key: &str) -> Option<f64> {
    options.get(key).map(|v| v.as_f64().unwrap_or(f64::NAN))
}
fn options(v: &Value) -> Result<CronOptions> {
    let text = |key: &str| v.get(key).and_then(Value::as_str);
    let flag = |key: &str| v.get(key).and_then(Value::as_bool);
    Ok(CronOptions {
        timezone: text("timezone").map(str::to_string),
        start_at: text("startAt").map(DateInput::from),
        stop_at: text("stopAt").map(DateInput::from),
        mode: text("mode").map_or(Ok(CronMode::Auto), CronMode::parse)?,
        dom_and_dow: flag("domAndDow"),
        legacy_mode: flag("legacyMode"),
        alternative_weekdays: flag("alternativeWeekdays").unwrap_or(false),
        sloppy_ranges: flag("sloppyRanges").unwrap_or(false),
        interval: num(v, "interval"),
        utc_offset: num(v, "utcOffset"),
        day_offset: num(v, "dayOffset"),
        max_runs: num(v, "maxRuns"),
        paused: true,
        ..Default::default()
    })
}
fn runs(values: &[u8]) -> Value {
    let mut list: Vec<[usize; 3]> = Vec::new();
    for (i, value) in values.iter().enumerate() {
        match list.last_mut() {
            Some(last) if last[2] == *value as usize => last[1] = i,
            _ => list.push([i, i, *value as usize]),
        }
    }
    json!(list)
}

#[test]
fn patterns_parse_to_the_same_fields_or_error() {
    for row in rows("parsed") {
        let given = options(&row[1]).unwrap();
        let set = PatternOptions { mode: given.mode, alternative_weekdays: given.alternative_weekdays, sloppy_ranges: given.sloppy_ranges };
        let got = CronPattern::new(row[0].as_str().unwrap(), None, set).map(|p| {
            json!([
                p.pattern, runs(&p.second), runs(&p.minute), runs(&p.hour), runs(&p.day), runs(&p.month), runs(&p.day_of_week), runs(&p.year),
                runs(&p.nearest_weekdays), p.last_day_of_month, p.last_weekday, p.star_dom, p.star_dow, p.star_year, p.use_and_logic
            ])
        });
        assert_eq!(outcome(got), row[2], "{} {}", row[0], row[1]);
    }
}

#[test]
fn runs_and_matches_are_croners() {
    for row in rows("computed") {
        let at = row[2].as_i64().unwrap();
        let answer = || -> Result<Value> {
            let job = Cron::new(row[0].as_str().unwrap(), options(&row[1])?)?;
            let mut out = vec![
                json!(job.next_run(at)?), json!(job.next_runs(4, at)?), json!(job.previous_runs(4, at)?), json!(job.ms_to_next(at + 1)?), json!(job.matches(at)?),
            ];
            for run in job.next_runs(1, at)? {
                out.push(json!(job.matches(run)?));
            }
            Ok(json!(out))
        };
        assert_eq!(outcome(answer()), row[3], "{} {} {at}", row[0], row[1]);
    }
}

#[test]
fn stepping_across_dst_changes_gives_the_same_runs() {
    for row in rows("walks") {
        let set = CronOptions { timezone: row[0].as_str().map(str::to_string), mode: CronMode::FiveOrSixParts, paused: true, ..Default::default() };
        let job = Cron::new(row[1].as_str().unwrap(), set).unwrap();
        let mut cursor = row[2].as_i64().unwrap();
        for step in row[3].as_array().unwrap() {
            let run = job.next_run(cursor).unwrap().unwrap();
            assert_eq!(run, step.as_i64().unwrap(), "{} {} from {cursor}", row[0], row[1]);
            cursor = if run <= cursor { cursor + 60_000 } else { run };
        }
    }
}

#[test]
fn odd_dates_options_and_dead_ends_answer_the_same() {
    rt_core::runtime::run_test(true, async {
        rt_core::time::mock_now(1_798_200_000_000);
        special();
    });
}
fn special() {
    let mut wrong = Vec::new();
    for row in rows("special") {
        let prev = || match &row[2] {
            Value::Number(n) => DateInput::Ms(n.as_i64().unwrap()),
            Value::String(text) => DateInput::from(text.as_str()),
            _ => DateInput::Now,
        };
        let answer = || -> Result<Value> {
            let job = Cron::new(row[0].as_str().unwrap(), options(&row[1])?)?;
            Ok(match row[3].as_str().unwrap() {
                "nextRuns" => json!(job.next_runs(3, prev())?),
                "previousRuns" => json!(job.previous_runs(3, prev())?),
                "getOnce" => json!(job.get_once()),
                "match" => json!(job.matches(prev())?),
                "msToNext" => json!(job.ms_to_next(prev())?),
                other => panic!("{other}"),
            })
        };
        // An Invalid Date is null in the vectors; here reading it is the error its use would throw.
        let got = match answer() {
            Err(error) if error.message() == "Invalid time value" => json!({ "ok": [null, null, null] }),
            other => outcome(other),
        };
        if got != row[4] {
            wrong.push(format!("{} {} {} {}\n   got {got}\n  want {}", row[0], row[1], row[2], row[3], row[4]));
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
}
