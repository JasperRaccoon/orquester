use super::*;

fn slugs(slugs: &[&str]) -> Option<Vec<String>> {
    Some(slugs.iter().map(|slug| slug.to_string()).collect())
}
fn source(id: &str, enabled: Option<bool>, status: Option<&str>, models: Option<Vec<String>>) -> WorkflowCatalogAgentSource {
    WorkflowCatalogAgentSource { id: id.into(), enabled, status: status.map(Into::into), models }
}
fn entry(id: &str, enabled: Option<bool>, models: Option<Vec<String>>) -> WorkflowAgentCatalogEntry {
    WorkflowAgentCatalogEntry { id: id.into(), enabled, models }
}
fn registry(id: &str, enabled: bool, adapter: Option<&str>) -> WorkflowCatalogRegistryEntry {
    let chat = adapter.map(|adapter| WorkflowCatalogRegistryChat { adapter: adapter.into() });
    WorkflowCatalogRegistryEntry { id: id.into(), enabled, chat }
}
fn provider(id: &str, ref_ids: &[&str], status: &str, models: &[&str]) -> WorkflowCatalogProviderSnapshot {
    WorkflowCatalogProviderSnapshot { id: id.into(), ref_ids: slugs(ref_ids), status: Some(status.into()), models: slugs(models) }
}

/// "lists a probed provider's slugs, legacy ones included"
#[test]
fn lists_a_probed_providers_slugs() {
    let catalog = to_workflow_agent_catalog(&[source("claude", Some(true), Some("ready"), slugs(&["default", "opus[1m]", "old"]))]);
    assert_eq!(catalog.agents, [entry("claude", Some(true), slugs(&["default", "opus[1m]", "old"]))]);
}

/// "reads models as not known while the provider is unknown, missing, or lists none"
#[test]
fn reads_models_as_not_known_while_the_provider_is_unknown_missing_or_lists_none() {
    let catalog = to_workflow_agent_catalog(&[
        source("claude", Some(true), Some("unknown"), slugs(&["opus"])),
        source("codex", Some(true), None, slugs(&["gpt-5.5"])),
        source("grok", Some(false), Some("error"), slugs(&[])),
        source("opencode", None, Some("ready"), None),
    ]);
    assert_eq!(
        catalog.agents,
        [entry("claude", Some(true), None), entry("codex", Some(true), None), entry("grok", Some(false), None), entry("opencode", None, None)]
    );
}

/// "never counts a list a failed probe left in place: degraded, errored or unrecognised reads as not known"
#[test]
fn never_counts_a_list_a_failed_probe_left_in_place() {
    // Claude after a failed probe: `degraded`, carrying its bundled fallback list.
    let fallback = slugs(&["default", "opus", "sonnet", "haiku", "fable"]);
    for status in [Some("degraded"), Some("error"), Some(""), Some("probing"), None] {
        let catalog = to_workflow_agent_catalog(&[source("claude", Some(true), status, fallback.clone())]);
        assert_eq!(catalog.agents[0].models, None, "{status:?}");
    }
}

/// "joins chat registry entries to their adapter's snapshot and skips non-chat entries"
#[test]
fn joins_chat_registry_entries_to_their_adapters_snapshot_and_skips_non_chat_entries() {
    let catalog = workflow_agent_catalog_from_snapshots(
        &[
            registry("claude", true, Some("claude")),
            registry("aider", true, None),
            registry("codex", false, Some("codex")),
            registry("opencode", true, Some("opencode")),
        ],
        &[provider("claude", &["claude"], "ready", &["default", "opus[1m]"]), provider("codex", &["codex"], "unknown", &["gpt-5.5"])],
    );
    assert_eq!(
        catalog.agents,
        [
            entry("claude", Some(true), slugs(&["default", "opus[1m]"])),
            entry("codex", Some(false), None),
            entry("opencode", Some(true), None)
        ]
    );
}

/// "falls back to the snapshot that lists the entry among its refIds"
#[test]
fn falls_back_to_the_snapshot_that_lists_the_entry_among_its_ref_ids() {
    let catalog = workflow_agent_catalog_from_snapshots(
        &[registry("claude-alt", true, Some("anthropic"))],
        &[provider("claude", &["claude", "claude-alt"], "ready", &["default"])],
    );
    assert_eq!(catalog.agents, [entry("claude-alt", Some(true), slugs(&["default"]))]);
}
