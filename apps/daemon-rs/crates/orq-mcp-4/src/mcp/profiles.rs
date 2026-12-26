//! Port of apps/daemon/src/mcp/profiles.ts
//!
//! Agent Profiles as the catalog tools see them (spec 2026-10-18 §5.5): `create_session` and `fork_session` name one by id or
//! name, `list_agents` lists them, and the session views report a chat's. Everything through the daemon's own
//! `session_profile_routes::LIST` (DaemonApi), field-wise: an older daemon without the route, or a body that does not read, is "no
//! profiles known".
use indexmap::IndexMap;
use orq_api_5::api_pkg::SessionProfilePrepareState;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use rt::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One agent's readiness in a [`ProfileRow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfilePreparation {
    /// The adapter id.
    pub agent: String,
    pub state: SessionProfilePrepareState,
    /// Why it is not ready; never empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One profile as the tools read it off the list route.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRow {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Per agent (adapter id): its preparation state and, when it is not ready, why.
    pub preparation: Vec<ProfilePreparation>,
}

/// A chat's profile as the views report it, always in an `Option`: `None` (JSON null) = Global. `name` is absent when the profile
/// is gone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The profile [`resolve_profile_arg`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProfile {
    pub id: String,
    pub name: String,
}

/// The longest description `list_agents` lists (the editor's own limit is 2 000).
const DESCRIPTION_CHARS: i64 = 200;
/// The longest preparation reason `list_agents` lists.
const REASON_CHARS: i64 = 300;

/// Every profile, or `None` when the daemon cannot list them (no such route, a failed read). Fails only when the request does.
pub async fn load_profiles(api: &dyn DaemonApi) -> Result<Option<Vec<ProfileRow>>> {
    todo!()
}

/// The profile a launch names: by id, else by name (case-insensitive: names are unique), else, for `"global"`, Global (`None`).
/// Unknown: a PROFILE_NOT_FOUND `ToolError` naming the ones that exist, since a launch never falls back to Global (§5.5).
pub async fn resolve_profile_arg(api: &dyn DaemonApi, r#ref: &str) -> Result<Option<ResolvedProfile>> {
    todo!()
}

/// The profile names by id, for the views (empty when they cannot be read).
pub async fn profile_names(api: &dyn DaemonApi) -> IndexMap<String, String> {
    todo!()
}

/// A chat's profile as the views report it, from its summary's `profile_id` (absent, null or empty = Global).
pub fn profile_ref(profile_id: Option<&str>, names: &IndexMap<String, String>) -> Option<ProfileRef> {
    let id = profile_id.filter(|id| !id.is_empty())?;
    Some(ProfileRef { id: id.to_owned(), name: names.get(id).cloned() })
}

/// The profiles as `list_agents` lists them: id, name, description (cut), and per agent its readiness: `ready`, `preparing`,
/// `failed` (with `reasons`), or `not-prepared` (prepared at the first launch; with a reason when the agent has no profile
/// support). `agents` narrows it to those adapters.
pub fn profile_listing(rows: &[ProfileRow], agents: Option<&[&str]>) -> Vec<Map<String, Value>> {
    todo!()
}
