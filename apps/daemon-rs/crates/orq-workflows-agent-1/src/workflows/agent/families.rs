//! Port of apps/daemon/src/workflows/agent/families.ts
//!
//! Which managed-account family an agent draws from (spec §5.2). Claude, codex and grok each have managed accounts (the agent-accounts
//! store). OpenCode has none (one server per project under the daemon's own login), and neither does any other refId: a chain entry
//! naming an agent this host does not offer is refused by the catalogue before any launch.
use orq_api_5::api_pkg::AgentAccountAgent;

pub type AccountFamily = AgentAccountAgent;

/// The managed-account family an agent's accounts come from; `None` for an agent with none (opencode).
pub fn account_family_of(ref_id: &str) -> Option<AccountFamily> {
    AccountFamily::from_name(ref_id)
}

/// [`cooldown_subject`]'s answer: the two parts of a [`cooldown_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CooldownSubject {
    pub family: String,
    pub account: String,
}

/// What a candidate's cooldowns and exclusions are keyed under: `<family>:<account>` ([`cooldown_key`]). Cooldowns live in
/// `workflow-state.json` and are shared by every workflow, so a key must name exactly the quota that ran out, never a wider one:
///   - an account-bearing launch: its account family and account ("claude:acc1", "codex:system");
///   - an accountless launch (OpenCode), keyed by the PROVIDER that answered: the model's `providerID/` prefix
///     ("opencode:provider:anthropic"), so one provider's 429 never cools another provider's entries. A model with no prefix is keyed
///     by the model itself.
pub fn cooldown_subject(ref_id: &str, model: &str, account_id: &str) -> CooldownSubject {
    match account_family_of(ref_id) {
        Some(family) => CooldownSubject { family: family.as_str().to_owned(), account: account_id.to_owned() },
        None => CooldownSubject { family: ref_id.to_owned(), account: accountless_provider(model) },
    }
}

fn accountless_provider(model: &str) -> String {
    match model.split_once('/') {
        Some((provider, _)) if !provider.is_empty() => format!("provider:{provider}"),
        _ => format!("model:{model}"),
    }
}

/// `<family>:<account_id>`.
pub fn cooldown_key(family: &str, account_id: &str) -> String {
    format!("{family}:{account_id}")
}
