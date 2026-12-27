//! Port of packages/config/src/knowledge-linking.test.ts
use super::*;

/// `assert.deepEqual(a, b)` on what both serialise to.
#[track_caller]
fn same<T: Serialize + ?Sized>(actual: &T, expected: Value) {
    let actual = json::to_value(actual);
    assert!(json::deep_equal(&actual, &expected), "{actual}\nis not\n{expected}");
}
fn parse(value: Value) -> KnowledgeLinkingStateRecord {
    parse_knowledge_linking_state(&value).unwrap()
}
fn written(text: &str) -> Value {
    json::parse(text).unwrap()
}

/// a bad field costs that field only; unknown fields and records survive
#[test]
fn a_bad_field_costs_that_field_only() {
    let parsed = parse(json!({
        "version": 1,
        "session": 42,
        "pendingSince": "2026-10-23T10:00:00.000Z",
        "pendingEntryIds": "nope",
        "futureField": { "kept": true },
        "currentRun": { "id": "kr_1", "mode": "update", "startedAt": "t", "session": "s1", "entryIds": ["ke_a"], "pid": -3, "extra": 1 },
        "recentRuns": [
            { "id": "kr_0", "mode": "full", "startedAt": "t0", "finishedAt": "t1", "durationMs": 5, "entries": 2, "tasks": 3, "tokensIn": 10, "tokensOut": 4, "outcome": "ok", "error": null },
            { "id": "", "mode": "full" },
            "garbage"
        ],
        "tokens": { "total": { "in": 5, "out": "x" }, "byDay": { "2026-10-23": { "in": 1, "out": 2 } } },
        "lastError": { "message": "boom", "at": "t" }
    }));
    assert_eq!(parsed.session, None);
    assert!(parsed.pending_entry_ids.is_empty());
    assert_eq!(parsed.pending_since.as_deref(), Some("2026-10-23T10:00:00.000Z"));
    assert_eq!(parsed.extra["futureField"], json!({ "kept": true }));
    let run = parsed.current_run.as_ref().unwrap();
    assert_eq!(run.pid, None);
    assert_eq!(run.extra["extra"], 1);
    assert_eq!(parsed.recent_runs.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(), ["kr_0"]);
    same(&parsed.tokens.total, json!({ "in": 5, "out": 0 }));
    assert_eq!(parsed.last_error.as_ref().unwrap().message, "boom");
    assert!(!parsed.rebuild_requested);
}

/// (not in the TS suite) a count past the `i64` range is still a count to zod: it never costs the file or its record
#[test]
fn a_count_past_i64_costs_nothing() {
    for huge in ["1e19", "1e30"] {
        let raw = format!(r#"{{"version":1,"session":"s","tokens":{{"total":{{"in":{huge},"out":2}}}},"recentRuns":[{{"id":"kr_0","mode":"full","startedAt":"t","tokensIn":{huge}}}]}}"#);
        let parsed = parse(written(&raw));
        assert_eq!(parsed.session.as_deref(), Some("s"));
        assert_eq!((parsed.tokens.total.in_, parsed.tokens.total.out), (i64::MAX, 2));
        assert_eq!(parsed.recent_runs[0].tokens_in, i64::MAX);
    }
}

/// not a version-1 object throws (the caller keeps the file aside)
#[test]
fn not_a_version_1_object_throws() {
    assert!(parse_knowledge_linking_state(&json!({ "version": 2 })).is_err());
    let error = parse_knowledge_linking_state(&json!("x")).unwrap_err();
    assert_eq!(error.message(), "Not a version-1 knowledge linking state.");
}

fn newer_run() -> Value {
    json!({
        "id": "kr_9",
        "mode": "update",
        "startedAt": "2026-10-23T09:00:00.000Z",
        "finishedAt": "2026-10-23T09:01:00.000Z",
        "durationMs": 60000,
        "entries": 1,
        "tasks": 2,
        "tokensIn": 10,
        "tokensOut": 4,
        "outcome": "ok",
        "error": null,
        "verdict": { "kept": "by a newer build" }
    })
}

/// a newer version's state reads what this build knows and keeps its version and unknown fields on rewrite
#[test]
fn a_newer_versions_state_keeps_its_version_and_unknown_fields() {
    let raw = json!({
        "version": 2,
        "session": "2026-10-23T08-00-00",
        "pendingEntryIds": ["ke_aaaaaaaaaaaa"],
        "recentRuns": [newer_run()],
        "futureField": { "kept": true }
    });
    let KnowledgeLinkingStateRead::Newer { version, mut state, intact } = read_knowledge_linking_state(&raw).unwrap() else { panic!("not newer") };
    assert_eq!(version, 2);
    assert!(intact, "every field this build knows read as written");
    assert_eq!(state.session.as_deref(), Some("2026-10-23T08-00-00"));
    assert_eq!(state.recent_runs.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(), ["kr_9"]);
    state.pending_entry_ids.push("ke_bbbbbbbbbbbb".into());
    let written = written(&serialize_knowledge_linking_state(&state, Some(version)));
    assert_eq!(written["version"], 2, "the newer version stays on the file");
    assert_eq!(written["futureField"], json!({ "kept": true }));
    assert_eq!(written["recentRuns"][0]["verdict"], json!({ "kept": "by a newer build" }));
    assert_eq!(written["pendingEntryIds"], json!(["ke_aaaaaaaaaaaa", "ke_bbbbbbbbbbbb"]));
}

/// a newer version's state with a known field this build cannot read is not intact
#[test]
fn a_newer_versions_state_with_an_unreadable_known_field_is_not_intact() {
    for bad in [
        json!({ "session": 42 }),
        json!({ "recentRuns": [newer_run(), "garbage"] }),
        json!({ "pendingEntryIds": "nope" }),
        json!({ "currentRun": { "id": "kr_1", "mode": "someday", "startedAt": "t" } }),
    ] {
        let mut raw = Map::from_iter([("version".to_string(), json!(3)), ("session".to_string(), json!("s1"))]);
        json::spread(&mut raw, &bad);
        let read = read_knowledge_linking_state(&raw.into()).unwrap();
        assert!(matches!(read, KnowledgeLinkingStateRead::Newer { intact: false, .. }), "{bad}");
    }
}

/// readKnowledgeLinkingState: a current file reads as current; an older, odd or missing version still throws
#[test]
fn read_knowledge_linking_state_reads_a_current_file_and_refuses_odd_versions() {
    let read = read_knowledge_linking_state(&json!({ "version": 1, "session": "s1" })).unwrap();
    assert!(matches!(read, KnowledgeLinkingStateRead::Current { .. }));
    assert_eq!(read.state().session.as_deref(), Some("s1"));
    for odd in [json!({ "version": 0 }), json!({ "version": "2" }), json!({ "version": 2.5 }), json!({ "session": "s1" }), json!([{ "version": 2 }])] {
        assert!(read_knowledge_linking_state(&odd).is_err(), "{odd}");
    }
}

/// re-linking state: absent from an older file reads empty; a bad part costs only that part; unknown fields survive
#[test]
fn re_linking_state_reads_part_by_part() {
    let older = parse(json!({ "version": 1, "session": "s" }));
    same(&older.relink, json!({ "done": 0, "gapQueue": [], "gapPairs": {}, "prepared": [], "attempts": {} }));
    let parsed = parse(json!({
        "version": 1,
        "relink": { "done": 3, "gapQueue": "nope", "gapPairs": { "ke_a ke_b": "h1 h2" }, "prepared": ["ke_c"], "future": 1 },
        "currentRun": { "id": "kr_1", "mode": "update", "startedAt": "t", "session": "s1", "entryIds": ["ke_c"], "relinkEntryIds": ["ke_c"] }
    }));
    same(&parsed.relink, json!({ "done": 3, "gapQueue": [], "gapPairs": { "ke_a ke_b": "h1 h2" }, "prepared": ["ke_c"], "attempts": {}, "future": 1 }));
    assert_eq!(parsed.current_run.as_ref().unwrap().relink_entry_ids, Some(vec!["ke_c".to_string()]));
    let no_relink = parse(json!({ "version": 1, "currentRun": { "id": "kr_1", "mode": "update", "startedAt": "t", "relinkEntryIds": 5 } }));
    assert_eq!(no_relink.current_run.unwrap().relink_entry_ids, None, "a bad value reads as none");
    assert!(parse(json!({ "version": 1, "relink": "x" })).relink.prepared.is_empty());
    assert_eq!(written(&serialize_knowledge_linking_state(&parsed, None))["relink"]["future"], 1);
}

/// re-link attempts and a run's context entries: read tolerantly, an unreadable attempt dropped alone, written back
#[test]
fn re_link_attempts_and_context_entries_read_tolerantly() {
    let parsed = parse(json!({
        "version": 1,
        "relink": {
            "attempts": {
                "ke_a": { "version": 1, "contentHash": "h1", "failures": 0, "by": "future" },
                "ke_b": { "version": 1, "contentHash": "h2", "failures": "two" },
                "ke_c": { "version": "1", "contentHash": "h3", "failures": 0 },
                "ke_d": "x",
                "__proto__": { "version": 1, "contentHash": "h4", "failures": 2 }
            }
        },
        "currentRun": { "id": "kr_1", "mode": "update", "startedAt": "t", "contextEntryIds": ["ke_a"] }
    }));
    let mut ids: Vec<&str> = parsed.relink.attempts.keys().map(String::as_str).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["__proto__", "ke_a", "ke_b"]);
    same(&parsed.relink.attempts["ke_a"], json!({ "version": 1, "contentHash": "h1", "failures": 0, "by": "future" }));
    // a bad count reads as 0
    same(&parsed.relink.attempts["ke_b"], json!({ "version": 1, "contentHash": "h2", "failures": 0 }));
    // `__proto__` stayed an own key of a plain object: here, an ordinary entry.
    assert_eq!(parsed.relink.attempts["__proto__"].failures, 2);
    assert_eq!(parsed.current_run.as_ref().unwrap().context_entry_ids, Some(vec!["ke_a".to_string()]));
    let bad = parse(json!({ "version": 1, "currentRun": { "id": "kr_1", "mode": "update", "startedAt": "t", "contextEntryIds": 3 } }));
    assert_eq!(bad.current_run.unwrap().context_entry_ids, None);
    assert!(parse(json!({ "version": 1, "relink": { "attempts": [1] } })).relink.attempts.is_empty());
    let again = parse(written(&serialize_knowledge_linking_state(&parsed, None)));
    assert_eq!(again.relink.attempts, parsed.relink.attempts);
}

/// pair-checks.json: unreadable records and unknown keys are kept for the rewrite; a newer file is read-only
#[test]
fn pair_checks_keep_unreadable_records_and_unknown_keys() {
    let record = json!({ "a": "ke_a", "b": "ke_b", "hashA": "h1", "hashB": "h2", "verdict": "contradicts", "note": "48h vs 72h", "checkedAt": "t", "model": "x" });
    let file = read_knowledge_pair_checks_file(&json!({ "version": 1, "checks": [record, { "a": "ke_c", "verdict": "maybe" }], "future": { "kept": true } }));
    assert!(!file.read_only);
    same(&file.checks, json!([record]));
    same(&file.rejected, json!([{ "a": "ke_c", "verdict": "maybe" }]));
    same(
        &written(&serialize_knowledge_pair_checks_file(&file)),
        json!({ "version": 1, "checks": [record, { "a": "ke_c", "verdict": "maybe" }], "future": { "kept": true } }),
    );
    assert_eq!(read_knowledge_pair_checks_file(&json!("garbage")), empty_knowledge_pair_checks_file());
    let newer = read_knowledge_pair_checks_file(&json!({ "version": 2, "checks": [record] }));
    assert!(newer.read_only);
    assert!(newer.attempts.is_empty(), "an older file has no attempts");
    assert_eq!(newer.version, 2);
    assert_eq!(newer.checks.len(), 1);
}

/// pair-checks.json: a check's input version reads when valid, an older record has none, a bad one costs only the field
#[test]
fn pair_checks_input_version_reads_when_valid() {
    let base = json!({ "a": "ke_a", "b": "ke_b", "hashA": "h1", "hashB": "h2", "verdict": "consistent", "note": "n", "checkedAt": "t" });
    let with = |more: Value| {
        let mut record = base.clone();
        json::spread(record.as_object_mut().unwrap(), &more);
        record
    };
    let file = read_knowledge_pair_checks_file(&json!({
        "version": 1,
        "checks": [
            base,
            with(json!({ "b": "ke_c", "inputVersion": 2, "future": true })),
            with(json!({ "b": "ke_d", "inputVersion": "two" })),
            with(json!({ "b": "ke_e", "inputVersion": 0 }))
        ]
    }));
    assert_eq!(file.rejected.len(), 0, "every record stays readable");
    let versions: Vec<_> = file.checks.iter().map(|c| (c.b.as_str(), c.input_version)).collect();
    assert_eq!(versions, [("ke_b", None), ("ke_c", Some(2)), ("ke_d", None), ("ke_e", None)]);
    assert!(json::to_value(&file.checks[0]).get("inputVersion").is_none(), "an older record is not given one");
    let written = written(&serialize_knowledge_pair_checks_file(&file));
    // An older record is written as it was; unknown fields are kept.
    same(&written["checks"][0], base.clone());
    same(&written["checks"][1], with(json!({ "b": "ke_c", "inputVersion": 2, "future": true })));
}

/// pair-checks.json: round task attempts read tolerantly, unknown fields and unreadable records kept for the rewrite
#[test]
fn pair_checks_round_task_attempts_read_tolerantly() {
    let attempt = json!({ "key": "pair ke_a ke_b h1 h2", "step": "pair-check", "label": "pair-check ke_a ke_b", "failures": 2, "lastAt": "t", "gaveUpAt": null, "model": "x" });
    let given = json!({ "key": "abc", "step": "cluster-name", "failures": 3, "lastAt": "t", "gaveUpAt": "t2" });
    let mut given_read = given.clone();
    given_read["label"] = json!("");
    let file = read_knowledge_pair_checks_file(&json!({ "version": 1, "checks": [], "attempts": [attempt, given, { "key": "", "failures": -1 }] }));
    same(&file.attempts, json!([attempt, given_read]));
    same(&file.rejected_attempts, json!([{ "key": "", "failures": -1 }]));
    same(&written(&serialize_knowledge_pair_checks_file(&file))["attempts"], json!([attempt, given_read, { "key": "", "failures": -1 }]));
    let empty = written(&serialize_knowledge_pair_checks_file(&empty_knowledge_pair_checks_file()));
    assert!(empty.get("attempts").is_none(), "no attempts: no key");
    let odd = read_knowledge_pair_checks_file(&json!({ "version": 1, "checks": [], "attempts": "not a list" }));
    assert!(odd.attempts.is_empty());
    assert_eq!(written(&serialize_knowledge_pair_checks_file(&odd))["attempts"], "not a list", "kept as it was");
}
