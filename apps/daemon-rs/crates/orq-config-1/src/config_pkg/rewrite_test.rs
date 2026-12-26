//! Rewrites of full records of every store (not in the TS suite): a record this build read is written back word for word, key order,
//! nulls and unknown keys included. The texts are what the TS build writes for the same input.
use super::{agent_tools::*, boxes::*, glob::*, secret_files::*, session_profiles::*};
use rt::json::{self, Value};
use serde::{Serialize, de::DeserializeOwned};
use std::rc::Rc;
use zod::Schema;

fn parse(text: &str) -> Value {
    json::parse(text).unwrap()
}
#[track_caller]
fn same<T: Serialize + DeserializeOwned>(schema: &Schema, text: &str) {
    assert_eq!(json::stringify(&schema.safe_parse_as::<T>(&parse(text)).unwrap()), text);
}

#[test]
fn box_records() {
    same::<StoredBox>(&STORED_BOX_SCHEMA, r#"{"id":"b","purpose":"p","kind":"k","provider":"byo","region":"r","regionLabel":"R","size":"s","sizeLabel":"S","image":null,"name":"orq-b","providerRef":{"2":1,"a":null},"os":"linux","arch":null,"libc":"musl","kvm":false,"hourlyUsd":0.25,"createdAt":"c","readyAt":null,"deadlineAt":"d","destroyedAt":null,"lastSeenAt":null,"state":"s","stateReason":null,"destroyedReason":"","project":{"workspace":"w","name":"n","path":"p","source":"clone","cloneUrl":"c","remoteUrl":"r","ref":"m","repoId":"i","repoKey":"k","repoName":"n","templateCommand":"t","templateStartedAt":"t","x":null},"threadId":null,"purposeNote":null,"accountLends":null,"credentialHash":"c","bootstrapTokenHash":"b","bootstrapExpiresAt":"e","connectRoute":"tailscale","machineName":"m","deviceHost":true,"pairingCodeHash":"p","pairingExpiresAt":"e","setup":[{"id":"i","label":"l","state":"s","startedAt":null,"finishedAt":"f","message":null,"x":1}],"x":{"b":1,"a":2}}"#);
    same::<BoxConnectionSettings>(&BOX_CONNECTION_SETTINGS_SCHEMA, r#"{"mode":"m","publicUrl":null,"tailscaleDaemonUrl":"u","tailnet":null,"tailscaleWorkloadClientId":null,"tailscaleWorkloadAudience":"a","lastCheck":{"at":"a","ok":true,"message":null,"x":1},"x":1}"#);
    same::<BlacksmithSettings>(&BLACKSMITH_SETTINGS_SCHEMA, r#"{"gitAccountId":"g","org":"o","repo":"r","workflowFile":"w","testedAt":"t","x":1}"#);
    same::<BoxProviderSettings>(&BOX_PROVIDER_SETTINGS_SCHEMA, r#"{"status":"s","error":null,"checkedAt":"c","windowsImage":{"state":"s","imageId":"i","region":"r","message":null,"updatedAt":"u","x":1},"x":1}"#);
    same::<BoxSyncBaselineEntry>(&BOX_SYNC_BASELINE_ENTRY_SCHEMA, r#"{"h":"h","s":12,"m":1.5,"x":1}"#);
}

/// One malformed lend loses only itself.
#[test]
fn account_lends() {
    let lend = r#"{"id":"l","accountId":"a","agent":"claude","label":"L","threadId":null,"purposeNote":"n","createdAt":"c","expiresAt":"e","endedAt":null,"endReason":null,"x":1}"#;
    let raw = parse(&format!(r#"[{lend},{{"id":""}},3]"#));
    assert_eq!(json::stringify(&parse_stored_account_lends(Some(&raw))), format!("[{lend}]"));
    assert_eq!(parse_stored_account_lends(None), []);
    assert_eq!(parse_stored_account_lends(Some(&Value::Null)), []);
}

#[test]
fn box_config_changes() {
    let set = r#"{"id":"s","boxId":"b","threadId":null,"createdAt":"c","decidedAt":null,"state":"later","files":[{"path":"p","change":"c","executable":false,"diff":"d","truncated":true,"binary":false,"hostHash":null,"boxHash":"h","root":"r","agent":"a","x":1}],"x":1}"#;
    let raw = parse(&format!(r#"{{"x":1,"changes":[{set},{{"id":""}},null],"version":1}}"#));
    let store = parse_box_config_changes_store(Some(&raw));
    assert_eq!(json::stringify(&store.sets), format!("[{set}]"));
    assert_eq!(json::stringify(&store.envelope), r#"{"version":1,"x":1}"#);
    assert_eq!(json::stringify(&store.unreadable), r#"[{"id":""},null]"#);
    let empty = parse_box_config_changes_store(Some(&parse(r#"{"version":1.5,"changes":[1]}"#)));
    assert_eq!((json::stringify(&empty.envelope).as_str(), empty.sets.len(), empty.unreadable.len()), (r#"{"version":1}"#, 0, 0));
    assert_eq!(parse_box_config_changes_store(None), empty);
}

/// Every item kind, another kind's key on an item, and what does not read, with TS's reasons.
#[test]
fn profile_manifest() {
    let text = r#"{"version":1,"id":"p","name":"P","icon":"i","description":"","revision":3,"createdAt":"c","updatedAt":"u","settings":{"hideBuiltinSkills":null,"claudeWorkflowTool":"odd","knowledgeCollections":[],"knowledgeGraphs":5,"claudeBuiltinTools":false,"x":1},"managed":"m","x":null,"items":[{"id":"s","name":"s","enabled":false,"agents":["claude"],"description":"d","createdAt":"c","updatedAt":"u","kind":"skill","mcp":1,"x":null},{"id":"c","name":"f/c","enabled":true,"agents":"all","kind":"command"},{"id":"m","name":"m","enabled":true,"agents":"all","kind":"mcp","mcp":{"transport":"sse","command":"c","args":[],"cwd":"d","envKeys":["A"],"url":"u","headerKeys":["H"],"advanced":{"1":null,"b":1},"runInBox":true,"x":1},"hook":2},{"id":"h","name":"h","enabled":true,"agents":"all","kind":"hook","hook":{"event":"e","matcher":"","command":"c","timeoutSec":2.5,"x":1},"x":1},{"id":"g","name":"g","enabled":true,"agents":"all","kind":"plugin","plugin":{"marketplace":"m","version":"v","source":null,"x":1},"x":1},{"id":"s","kind":"skill","name":"again"},{"kind":"later","id":"ok"},{"kind":"skill","id":"a..b","name":""},7]}"#;
    let file = parse_session_profile_manifest(&parse(text)).unwrap();
    assert_eq!(serialize_session_profile_manifest(&file), format!("{}\n", json::stringify_pretty(&parse(text), 2)));
    let unreadable = file.items.iter().filter_map(|item| match item {
        SessionProfileItemEntry::Ok { .. } => None,
        SessionProfileItemEntry::Unreadable { error, id, .. } => Some((error.as_str(), id.as_deref())),
    });
    assert_eq!(unreadable.collect::<Vec<_>>(), [
        ("An earlier item already has the id \"s\".", Some("s")),
        ("kind: Invalid discriminator value. Expected 'skill' | 'command' | 'mcp' | 'hook' | 'plugin'", Some("ok")),
        ("id: must not contain ..; name: String must contain at least 1 character(s)", None),
        ("Expected object, received number", None),
    ]);
    same::<SessionProfilePluginSourceRecord>(&SESSION_PROFILE_PLUGIN_SOURCE_RECORD_SCHEMA, r#"{"type":"global","marketplace":"m","commit":"c","url":"u","ref":"r","copiedAt":"c","x":1}"#);
}

#[test]
fn agent_tools_file() {
    let grant = r#"{"id":"g","family":"desktops","scope":"chat","projectPath":"/p","threadId":"t","targetProjectPath":"/q","workflowIds":["w"],"createdAt":"c","lastUsedAt":"l","x":null}"#;
    let text = format!(
        r#"{{"grants":[{{"id":1}},{grant},{grant}],"toolsets":{{"threads":{{"t":1}},"b":2}},"version":1.0,"toolsetDeclines":{{"z":1,"t":2,"a":3}}}}"#
    );
    let file = Rc::new(parse_agent_tools_file(&parse(&text)).unwrap());
    let compact = |file: &AgentToolsFile| json::stringify(&parse(&serialize_agent_tools_file(file)));
    assert_eq!(
        compact(&file),
        format!(r#"{{"toolsets":{{"threads":{{"t":1}},"b":2}},"toolsetDeclines":{{"z":1,"t":2,"a":3}},"version":1,"grants":[{grant},{{"id":1}},{grant}]}}"#)
    );
    assert_eq!(
        compact(&remove_thread_from_agent_tools(&file, "t")),
        format!(r#"{{"toolsets":{{"threads":{{}},"b":2}},"toolsetDeclines":{{"z":1,"a":3}},"version":1,"grants":[{{"id":1}},{grant}]}}"#)
    );
}

#[test]
fn secret_vaults_file() {
    let vault = r#"{"workspace":"w","repoKey":"h/o/r","files":[{"path":"a/.env","versions":[{"id":"v_12345678","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","updatedAt":"2026-10-18T00:00:00.000Z","updatedBy":{"kind":"agent","threadId":"t","projectName":"p","x":1},"x":1}],"x":1}],"excluded":["b"],"retired":[{"path":"c","versions":[{"id":"v_12345678","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","updatedAt":"2026-10-18T00:00:00.000Z","updatedBy":{"kind":"agent","threadId":"t","projectName":"p","x":1},"x":1}]}],"clones":{"/w/p":{"baselines":{"7":"v_12345678","a/.env":"v_12345678"},"unlistedAt":"2026-10-18T00:00:00.000Z","x":1}},"createdAt":"2026-10-18T00:00:00.000Z","updatedAt":"2026-10-18T00:00:00.000Z","x":null}"#;
    let file = parse_secret_vaults_config(&parse(&format!(r#"{{"z":1,"3":2,"vaults":[{{"no":1}},{vault},{vault}]}}"#))).unwrap();
    assert_eq!(
        json::stringify(&serialize_secret_vaults_file(&file)),
        format!(r#"{{"3":2,"version":1,"vaults":[{vault},{{"no":1}},{vault}],"z":1}}"#)
    );
}

/// What a consumer hands to another engine: `source`, `anchored`, and the RAW field whatever the bucket.
#[test]
fn compiled_glob_list() {
    let list = parse_glob_list("/a/{b,}c, !./x.y ,src", GlobField::Include).unwrap();
    let view = |patterns: &[CompiledPattern]| -> Vec<_> { patterns.iter().map(|p| (p.source.clone(), p.anchored, p.field)).collect() };
    let include = [("a/bc", true), ("a/bc/**", true), ("a/c", true), ("a/c/**", true), ("**/src", false), ("**/src/**", false)];
    assert_eq!(view(&list.include), include.map(|(source, anchored)| (source.to_string(), anchored, Some(GlobField::Include))));
    assert_eq!(view(&list.exclude), [("**/x.y".to_string(), false, Some(GlobField::Include))]);
}
