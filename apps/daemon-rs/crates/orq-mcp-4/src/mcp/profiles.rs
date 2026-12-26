//! Port of apps/daemon/src/mcp/profiles.ts
//!
//! Agent Profiles as the catalog tools see them (spec 2026-10-18 §5.5): `create_session` and `fork_session` name one by id or
//! name, `list_agents` lists them, and the session views report a chat's. Everything through the daemon's own
//! `session_profile_routes::LIST` (DaemonApi), field-wise: an older daemon without the route, or a body that does not read, is "no
//! profiles known".
use indexmap::IndexMap;
use orq_api_5::api_pkg::{SessionProfilePrepareState, session_profile_routes};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use rt::json::{non_empty, record};
use rt::{Result, str16};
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

/// The rows of a list body, each re-built from checked fields; a row that does not read is left out.
fn profile_rows(body: &Value) -> Vec<ProfileRow> {
    let list = |value: Option<&Value>| value.and_then(Value::as_array).cloned().unwrap_or_default();
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
    list(body.get("profiles"))
        .iter()
        .filter_map(|p| {
            let p = record(Some(p))?;
            let id = text(p.get("id")).filter(|id| !id.is_empty())?;
            let name = text(p.get("name"))?;
            let preparation = list(p.get("preparation"))
                .iter()
                .filter_map(|s| {
                    let s = record(Some(s))?;
                    Some(ProfilePreparation {
                        agent: text(s.get("agent"))?,
                        state: SessionProfilePrepareState::from_name(s.get("state")?.as_str()?)?,
                        reason: text(s.get("reason")).filter(|reason| !reason.is_empty()),
                    })
                })
                .collect();
            Some(ProfileRow { id, name, description: text(p.get("description")).unwrap_or_default(), preparation })
        })
        .collect()
}

/// Every profile, or `None` when the daemon cannot list them (no such route, a failed read). Fails only when the request does.
pub async fn load_profiles(api: &dyn DaemonApi) -> Result<Option<Vec<ProfileRow>>> {
    let res = api.request(DaemonMethod::Get, session_profile_routes::LIST, DaemonRequestOptions::default()).await?;
    Ok((res.status < 400).then(|| profile_rows(&res.body)))
}

/// The profiles, or a refusal written for the agent when they cannot be read: a launch naming one must not guess.
async fn require_profiles(api: &dyn DaemonApi) -> Result<Vec<ProfileRow>> {
    let res = api.request(DaemonMethod::Get, session_profile_routes::LIST, DaemonRequestOptions::default()).await?;
    if res.status >= 400 {
        let failure = daemon_error(&res, None);
        let code = if failure.code == "NOT_FOUND" { "UNAVAILABLE" } else { &failure.code };
        let message = format!("Agent Profiles cannot be read on this host ({}); leave `profile` out to use Global.", failure.message);
        return Err(ToolError::new(code, message).into());
    }
    Ok(profile_rows(&res.body))
}

/// The profile a launch names: by id, else by name (case-insensitive: names are unique), else, for `"global"`, Global (`None`).
/// Unknown: a PROFILE_NOT_FOUND `ToolError` naming the ones that exist, since a launch never falls back to Global (§5.5).
pub async fn resolve_profile_arg(api: &dyn DaemonApi, r#ref: &str) -> Result<Option<ResolvedProfile>> {
    let profiles = require_profiles(api).await?;
    let wanted = str16::trim(r#ref);
    let lower = wanted.to_lowercase();
    if let Some(found) = profiles.iter().find(|p| p.id == wanted).or_else(|| profiles.iter().find(|p| p.name.to_lowercase() == lower)) {
        return Ok(Some(ResolvedProfile { id: found.id.clone(), name: found.name.clone() }));
    }
    if lower == "global" {
        return Ok(None);
    }
    let known = profiles.iter().map(|p| format!("\"{}\"", p.name)).collect::<Vec<_>>().join(", ");
    let known = if known.is_empty() { "There are no Agent Profiles.".to_owned() } else { format!("Profiles: {known} (list_agents).") };
    let message = format!("No Agent Profile \"{}\". {known} Leave `profile` out for Global.", clip_text(wanted, MAX_ECHO_CHARS));
    Err(ToolError::new("PROFILE_NOT_FOUND", message).into())
}

/// The profile names by id, for the views (empty when they cannot be read).
pub async fn profile_names(api: &dyn DaemonApi) -> IndexMap<String, String> {
    let profiles = load_profiles(api).await.ok().flatten().unwrap_or_default();
    profiles.into_iter().map(|p| (p.id, p.name)).collect()
}

/// A chat's profile as the views report it, from its summary's `profile_id` (absent, null or empty = Global).
pub fn profile_ref(profile_id: Option<&str>, names: &IndexMap<String, String>) -> Option<ProfileRef> {
    let id = non_empty(profile_id)?;
    Some(ProfileRef { id: id.to_owned(), name: names.get(id).cloned() })
}

/// The profiles as `list_agents` lists them: id, name, description (cut), and per agent its readiness: `ready`, `preparing`,
/// `failed` (with `reasons`), or `not-prepared` (prepared at the first launch; with a reason when the agent has no profile
/// support). `agents` narrows it to those adapters.
pub fn profile_listing(rows: &[ProfileRow], agents: Option<&[&str]>) -> Vec<Map<String, Value>> {
    rows.iter()
        .map(|row| {
            let states = || row.preparation.iter().filter(|s| agents.is_none_or(|agents| agents.contains(&s.agent.as_str())));
            let reasons: Map<String, Value> = states()
                .filter(|s| s.state != SessionProfilePrepareState::Ready)
                .filter_map(|s| Some((s.agent.clone(), clip_text(non_empty(s.reason.as_deref())?, REASON_CHARS).into())))
                .collect();
            let mut listed = Map::new();
            listed.insert("id".into(), row.id.as_str().into());
            listed.insert("name".into(), row.name.as_str().into());
            if !row.description.is_empty() {
                listed.insert("description".into(), clip_text(&row.description, DESCRIPTION_CHARS).into());
            }
            listed.insert("agents".into(), states().map(|s| (s.agent.clone(), s.state.as_str())).collect());
            if !reasons.is_empty() {
                listed.insert("reasons".into(), reasons.into());
            }
            listed
        })
        .collect()
}
