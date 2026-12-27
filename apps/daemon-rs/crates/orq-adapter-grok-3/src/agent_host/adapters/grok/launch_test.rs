//! Port of apps/daemon/src/agent-host/adapters/grok/launch.test.ts
//!
//! Launch configuration: the version gate, the `session/set_model` decision table, and the config overlay that turns the approvals surface on.
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::ProviderOptionSelection;
use rt::testing::temp_dir;

fn selection(model: &str, effort: Option<&str>) -> ModelSelection {
    let options = effort.map(|effort| vec![ProviderOptionSelection { id: "reasoningEffort".into(), value: effort.into(), origin: rt::Origin::new() }]);
    ModelSelection { model: model.into(), options, ..Default::default() }
}

fn state(model: &str, effort: Option<&str>) -> GrokModelState {
    GrokModelState { current_model_id: Some(model.into()), current_reasoning_effort: effort.map(str::to_owned) }
}

fn bare(model: &str) -> Option<GrokModelRequest> {
    Some(GrokModelRequest { model_id: model.into(), meta: None })
}

/// the version line the CLI actually prints parses
#[test]
fn the_version_line_the_cli_prints_parses() {
    assert_eq!(parse_grok_version("grok 1.0.34 (3736acbc8658) [stable]\n").as_deref(), Some("1.0.34"));
    assert_eq!(parse_grok_version("grok 1.0.3 (abc) [stable]").as_deref(), Some("1.0.3"));
    assert_eq!(parse_grok_version("nothing here"), None);
}

/// the gate refuses below the minimum and names the required version
#[test]
fn the_gate_refuses_below_the_minimum_and_names_it() {
    assert!(meets_minimum_grok_version(Some("1.0.34")));
    assert!(meets_minimum_grok_version(Some("1.0.3")));
    assert!(!meets_minimum_grok_version(Some("0.9.0")));
    assert!(!meets_minimum_grok_version(Some("1.0.2")));
    assert!(version_gate_message(Some("0.9.0")).contains("1.0.3"));
}

/// an unreadable version does not block a working CLI
#[test]
fn an_unreadable_version_does_not_block_a_working_cli() {
    // Grok's version comes from the handshake itself, so `None` means the protocol said nothing, not that the binary is old.
    assert!(meets_minimum_grok_version(None));
}

// session/set_model

/// the product slug is never sent
#[test]
fn the_product_slug_is_never_sent() {
    assert_eq!(resolve_grok_model_update(Some(&selection("grok-build", None)), &state("grok-4.6", None)), None);
}

/// nothing changed means no RPC at all
#[test]
fn nothing_changed_means_no_rpc() {
    let update = resolve_grok_model_update(Some(&selection("grok-4.6", None)), &state("grok-4.6", None));
    assert_eq!(update, None, "a same-model reselection must not touch the CLI default");
}

/// a valid effort rides as _meta.reasoningEffort
#[test]
fn a_valid_effort_rides_as_meta() {
    let update = resolve_grok_model_update(Some(&selection("grok-4.5", Some("low"))), &state("grok-4.6", Some("high"))).unwrap();
    assert_eq!(update.model_id, "grok-4.5");
    assert_eq!(json::stringify(&update.meta), r#"{"reasoningEffort":"low"}"#);
}

/// an invalid effort is DROPPED, not forwarded
#[test]
fn an_invalid_effort_is_dropped() {
    let update = resolve_grok_model_update(Some(&selection("grok-4.6", Some("not a token"))), &state("grok-4.6", Some("high")));
    assert_eq!(update, bare("grok-4.6"), "the RPC goes out bare rather than failing");
}

/// an absent preference is never an explicit clear
#[test]
fn an_absent_preference_is_never_an_explicit_clear() {
    let update = resolve_grok_model_update(Some(&selection("grok-4.5", None)), &state("grok-4.6", Some("xhigh")));
    assert_eq!(update, bare("grok-4.5"));
}

/// effort token validation matches T3's shape guard
#[test]
fn effort_token_validation_matches_the_shape_guard() {
    let effort = |value: &str| {
        let update = resolve_grok_model_update(Some(&selection("grok-4.6", Some(value))), &state("grok-4.5", None));
        update.and_then(|update| Some(update.meta?.reasoning_effort))
    };
    assert_eq!(effort("xhigh").as_deref(), Some("xhigh"));
    assert_eq!(effort("turbo_v2").as_deref(), Some("turbo_v2"));
    assert_eq!(effort("not a token"), None);
    assert_eq!(effort("-leading-dash"), None, "a value must never arrive as a flag");
    assert_eq!(effort(&"a".repeat(33)), None);
}

// The config overlay (R4 #4: it used to write through a symlink)

/// the overlay is written into a host-owned dir and its path returned
#[rt::test]
async fn the_overlay_is_written_and_its_path_returned() {
    let dir = temp_dir("grok-overlay-");
    let path = write_grok_overlay_config(&dir.join("thread-1")).await.unwrap();
    let rendered = fs::read_file_to_string(&path).await.unwrap();
    assert!(rendered.contains("[features]\nsupport_permission = true"));
    assert!(rendered.contains("[cli]\nauto_update = false"));
    assert!(!rendered.lines().any(|line| line == "[ui]"));
    assert!(!rendered.contains("permission_mode"));
    // Idempotent: a second start of the same thread rewrites it in place.
    assert_eq!(write_grok_overlay_config(&dir.join("thread-1")).await, Some(path));
}

/// a SYMLINKED config is never written — the bug that rewrote the user's global config
#[rt::test]
async fn a_symlinked_config_is_never_written() {
    // The managed account home's `config.toml` is a symlink to the daemon user's `~/.grok/config.toml` on this host; an earlier revision
    // followed it and rewrote the global file for every Grok process on the box.
    let dir = temp_dir("grok-overlay-");
    let original = "[ui]\ntheme = \"dark\"\n";
    let victim = dir.write("the-users-real-config.toml", original);

    let overlay_dir = dir.join("overlay");
    fs::mkdir(&overlay_dir, MkdirOptions::RECURSIVE).await.unwrap();
    fs::symlink(&victim, &path::join(&[&overlay_dir, "orquester-grok.toml"])).await.unwrap();

    assert_eq!(write_grok_overlay_config(&overlay_dir).await, None, "the write is refused");
    assert_eq!(fs::read_file_to_string(&victim).await.unwrap(), original, "the link target is untouched");
}

/// an unwritable directory degrades to a warning, not a failed session
#[rt::test]
async fn an_unwritable_directory_degrades_to_a_warning() {
    // `None` is the caller's signal to emit `grok_config_advisory()` and carry on.
    let dir = temp_dir("grok-overlay-");
    let blocker = dir.write("not-a-dir", "");
    assert_eq!(write_grok_overlay_config(&path::join(&[&blocker, "nested"])).await, None);
}
