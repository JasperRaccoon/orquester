//! Port of apps/daemon/src/knowledge/linking/mykg-config.test.ts
use super::*;
use crate::knowledge::linking::inbox::MAX_TASK_TOKENS;
use rt::json;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::temp_dir;

/// Every key myKG 0.4.10's `config.py` reads with `_get` (no default: a missing one raises at import) plus `RAW[...]` reads and the agent adapter's
/// `llm` keys: taken from the pinned source.
const REQUIRED_PIPELINE_KEYS: &[(&str, &[&str])] = &[
    (
        "assembly",
        &["confidence_agg", "confidence_fallback", "confidence_scalar_omitted", "edge_dedup_separator", "edge_id_hex_length", "edge_id_prefix"],
    ),
    ("chunking", &["overlap_tokens", "tiktoken_encoding", "window_tokens"]),
    (
        "export",
        &[
            "comment_width",
            "data_namespace",
            "data_prefix_label",
            "networkx_enabled",
            "rdf_namespace",
            "rdfs_namespace",
            "schema_namespace",
            "schema_prefix_label",
            "skos_namespace",
        ],
    ),
    ("feedback", &["max_file_chars"]),
    ("ingest", &["max_workers"]),
    ("logging", &["backup_count", "max_bytes"]),
    ("merge_graphs", &["reextraction_strategy"]),
    ("normalize_names", &["enabled", "max_names_per_type"]),
    (
        "orphan_pass",
        &[
            "blank_recovery_enabled",
            "confidence_base",
            "confidence_weight",
            "connected_sample_size",
            "enabled",
            "excerpt_context",
            "excerpt_max_total",
            "excerpt_window",
            "max_workers",
            "min_cooccurrence",
            "schema_max_restarts",
            "top_k_per_orphan",
        ],
    ),
    ("output", &["json_indent"]),
    ("pass1", &["batch_token_target", "max_workers"]),
    ("pass2", &["max_workers", "stateful_chunks"]),
    ("paths", &["intermediate_dir", "output_dir", "sessions_dir"]),
];

fn options(concurrency: i64) -> MykgConfigOptions {
    MykgConfigOptions { concurrency, model: None }
}
/// The one profile of the document for `concurrency`.
fn profile(concurrency: i64) -> Value {
    let doc = build_mykg_config(&options(concurrency));
    assert_eq!(doc["profile"], MYKG_PROFILE);
    assert_eq!(json::keys(doc["profiles"].as_object().unwrap()), [MYKG_PROFILE], "one self-contained profile");
    doc["profiles"][MYKG_PROFILE].clone()
}

/// carries every key myKG reads without a default
#[test]
fn every_required_key() {
    let profile = profile(4);
    for (section, keys) in REQUIRED_PIPELINE_KEYS {
        for key in *keys {
            assert!(profile["pipeline"][section].get(key).is_some(), "pipeline.{section}.{key}");
        }
    }
    assert_eq!(profile["llm_retry"]["max_retries"], 0);
    for key in ["retry_429_max", "retry_429_base_delay", "timeout", "max_output_tokens", "model"] {
        assert!(profile["llm"].get(key).is_some(), "llm.{key}");
    }
    assert_eq!(profile["provider"], "agent");
    assert_eq!(profile["agent"], json!({ "inbox_dir": "agent_inbox", "outbox_dir": "agent_outbox", "poll_interval_seconds": 1 }));
    let strategy = &profile["pipeline"]["merge_graphs"]["reextraction_strategy"];
    assert_eq!(strategy, "surgical", "one of none | surgical | full (validated at import)");
}

/// turns preprocessing, fetching, the orphan pass, the report and every switchable export off
#[test]
fn everything_switchable_is_off() {
    let profile = profile(2);
    let pipeline = &profile["pipeline"];
    assert_eq!(pipeline["preprocess"]["extensions"], json!([]), "only .md is copied into a session");
    for (section, key) in [
        ("preprocess", "enabled"),
        ("fetch", "enabled"),
        ("orphan_pass", "enabled"),
        ("report", "enabled"),
        // Also the CDN-loading knowledge_graph.html.
        ("export", "networkx_enabled"),
        ("export", "obsidian_enabled"),
        ("export", "neo4j_csv_enabled"),
        ("error_gate", "enabled"),
        ("logging", "llm_log"),
        ("logging", "capture_prompts"),
    ] {
        assert_eq!(pipeline[section][key], false, "{section}.{key}");
    }
    assert_eq!(pipeline["export"]["html_max_nodes"], 0);
    assert_eq!(profile["mcp"]["enabled"], false);
}

/// extracts one entry per call and keeps the inbox stocked for the worker chats
#[test]
fn one_entry_per_call_and_a_stocked_inbox() {
    let profile_4 = profile(4);
    let pipeline = &profile_4["pipeline"];
    assert_eq!(pipeline["pass2"]["prep_mode"], "batch_chunks");
    assert_eq!(pipeline["pass2"]["batch_per_file"], true);
    // A task's input stays far under a tool result's limit: whole chunks ≤ 8k, batches ≤ 12k tokens.
    assert_eq!(pipeline["chunking"]["window_tokens"], 8000);
    assert!(pipeline["chunking"]["window_tokens"].as_i64() <= pipeline["pass2"]["batch_token_target"].as_i64());
    assert_eq!(pipeline["pass1"]["batch_token_target"], 12000);
    assert_eq!(pipeline["pass2"]["batch_token_target"], 12000);
    // Name normalization: one concept type per call (its cache key then moves only with that type's names), and a type's name list capped so its
    // task fits a tool result.
    assert_eq!(pipeline["normalize_names"]["enabled"], true, "never off: every run rebuilds names from raw extractions");
    assert_eq!(pipeline["normalize_names"]["batch_token_target"], 1);
    let names_per_type = pipeline["normalize_names"]["max_names_per_type"].as_i64().unwrap();
    assert!(
        names_per_type > 0 && names_per_type * 24 / 4 < MAX_TASK_TOKENS,
        "a nonempty capped type of ~20-character names stays under a task's size"
    );
    assert_eq!(pipeline["pass1"]["max_schema_proposals"], 12);
    assert_eq!(pipeline["pass1"]["max_workers"], 12);
    assert_eq!(pipeline["pass2"]["max_workers"], 12);
    let workers = |concurrency| profile(concurrency)["pipeline"]["pass2"]["max_workers"].as_i64().unwrap();
    for concurrency in 1..=200 {
        assert!(workers(concurrency) - concurrency >= concurrency * 2, "≥ concurrency×2 waiting at {concurrency}");
    }
    assert_eq!(workers(1), 4);
    assert_eq!(workers(200), 600, "no upper bound");
}

/// is written atomically, private, in the myKG dir
#[rt::test]
async fn written_private() {
    let root = temp_dir("orq-mykg-config-");
    let file = write_mykg_config(&root.join("mykg"), &options(4)).await.unwrap();
    assert_eq!(file, root.join("mykg/mykg_config.yaml"));
    assert_eq!(fs::stat(&file).await.unwrap().mode & 0o777, 0o600);
    assert_eq!(fs::readdir(&root.join("mykg")).await.unwrap(), [MYKG_CONFIG_FILE]);
    let text = fs::read_file_to_string(&file).await.unwrap();
    assert_eq!(yaml_js::parse_json(&text, &Options::default()).unwrap(), build_mykg_config(&options(4)));
}

/// reads back identically through PyYAML when the host has it (myKG's own loader)
#[rt::test]
async fn reads_back_through_pyyaml() {
    if exec_file("python3", &["-I", "-c", "import yaml"], ExecFileOptions::default()).await.is_err() {
        return; // python3 with PyYAML is not available here
    }
    let options = MykgConfigOptions { concurrency: 4, model: Some("sonnet".to_owned()) };
    let script = "import sys, json, yaml; print(json.dumps(yaml.safe_load(sys.stdin.read())))";
    let child = exec_file("python3", &["-I", "-c", script], ExecFileOptions::default());
    child.child.as_ref().unwrap().stdin().end_with(render_mykg_config(&options).unwrap());
    assert_eq!(json::parse(&child.await.unwrap().stdout).unwrap(), build_mykg_config(&options));
}
