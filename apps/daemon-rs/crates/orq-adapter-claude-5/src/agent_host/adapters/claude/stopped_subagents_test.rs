//! What `lifecycle.test.ts` (starts that resume) leaves open: each file the clear refuses, why, and that the rest goes on.
use super::*;
use rt::testing::temp_dir;
use serde_json::json;

#[rt::test]
async fn only_the_mark_goes_and_a_file_that_cannot_be_judged_is_left_and_named() {
    let config = temp_dir("orq-claude-stop-");
    let dir = "projects/-work/s-1/subagents";
    let mark = json!({ "agentType": "x", "stoppedByUser": true, "n": 1 }).to_string();
    config.write("projects/-work/s-1.jsonl", "");
    let files = [
        ("agent-b.meta.json", mark.as_str()),
        ("agent-a.meta.json", r#"{ "z": 1.0, "stoppedByUser": false, "b": { "stoppedByUser": true }, "a": "é" }"#),
        // Nothing of its own to clear.
        ("agent-c.meta.json", r#"{"nested":{"stoppedByUser":true}}"#),
        ("agent-d.meta.json", r#"["stoppedByUser"]"#),
        ("agent-e.meta.json", r#"{"stoppedByUser":"#),
        // Not a meta file of a subagent.
        ("agent-f.json", mark.as_str()),
        ("other.meta.json", mark.as_str()),
    ];
    for (name, text) in files {
        config.write(&format!("{dir}/{name}"), text);
    }
    let huge = format!("{}{mark}", " ".repeat(256 * 1024));
    config.write(&format!("{dir}/agent-g.meta.json"), &huge);
    let at = |name: &str| config.join(&format!("{dir}/{name}"));
    fs::symlink("agent-f.json", &at("agent-h.meta.json")).await.unwrap();
    fs::chmod(&at("agent-b.meta.json"), 0o666).await.unwrap();

    let input = LocateClaudeTranscriptInput { config_dir: config.to_string(), cwd: "/work".into(), session_id: "s-1".into() };
    let result = clear_subagent_stop_markers(&input).await;

    assert_eq!(result.cleared, ["agent-a.meta.json", "agent-b.meta.json"]);
    let problems: Vec<(String, &str)> = result.problems.iter().map(|problem| (path::basename(&problem.path), problem.reason.as_str())).collect();
    assert_eq!(
        problems,
        [
            ("agent-d.meta.json".to_owned(), "not a JSON object"),
            ("agent-e.meta.json".to_owned(), "not valid JSON (Unexpected end of JSON input)"),
            ("agent-g.meta.json".to_owned(), "larger than 262144 bytes"),
            ("agent-h.meta.json".to_owned(), "not a regular file"),
        ]
    );
    let read = async |name: &str| fs::read_file_to_string(&at(name)).await.unwrap();
    assert_eq!(read("agent-a.meta.json").await, r#"{"z":1,"b":{"stoppedByUser":true},"a":"é"}"#);
    assert_eq!(read("agent-b.meta.json").await, r#"{"agentType":"x","n":1}"#);
    // The mode survives the umask, and no temp file is left.
    assert_eq!(fs::stat(&at("agent-b.meta.json")).await.unwrap().mode & 0o7777, 0o666);
    assert_eq!(fs::readdir(&config.join(dir)).await.unwrap().len(), 9);
    for (name, text) in &files[2..] {
        assert_eq!(read(name).await, *text, "{name}");
    }

    // A second start finds nothing more to clear; a session without a transcript has nothing at all.
    assert!(clear_subagent_stop_markers(&input).await.cleared.is_empty());
    let absent = LocateClaudeTranscriptInput { session_id: "s-2".into(), ..input };
    assert_eq!(clear_subagent_stop_markers(&absent).await, SubagentMarkerClear::default());
}
