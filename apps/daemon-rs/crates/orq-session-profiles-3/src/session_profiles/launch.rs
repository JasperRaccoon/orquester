//! Port of apps/daemon/src/session-profiles/launch.ts
//!
//! Agent Profiles, the launch side (spec 2026-10-18 §6, §7 "One seam"): what a chat launch adds to its account's launch environment once its
//! profile is prepared.
//!
//! - One contributor per agent, each turning the prepared directory's manifest section into env / unset / home / keyed-server fields (Codex:
//!   `CODEX_HOME` = the prepared home; Grok: `GROK_HOME`, `GROK_AUTH_PATH`, compat env; OpenCode: a `serverPool` key and its env). Claude's
//!   isolation is SDK options read by the host from the manifest, so its contribution is empty.
//! - [`apply_profile_contribution`]: the contribution laid OVER the account's launch fields, the one composition rule every launch path (create,
//!   fork, fork reconcile, account switch, profile switch, the refresh at every session start) shares.
//! - [`create_profile_launch_resolver`]: `ensure_ready`, manifest section, contributor, for `AgentChatService`. Fails with a
//!   `SessionProfileError` (`PROFILE_NOT_FOUND`, `PROFILE_NOT_READY`, `PROFILE_UNSUPPORTED_AGENT`); never answers Global for a profile it could
//!   not apply.
//! - [`PreparedDirLeases`] (the lifecycle's, re-exported): what its GC asks before it deletes a prepared version, implemented by
//!   `AgentChatService.profile_leases()` over the agent host's `GET /profiles/leases`.
//!
//! Never log a contribution: an env value may be a secret.
use super::contributions::codex::codex_profile_launch_contribution;
use super::lifecycle::SessionProfileReady;
use super::manifest::{ExpectedPreparedManifest, PreparedManifestError, PreparedSectionFor, read_prepared_manifest};
use super::preparers::opencode::opencode_launch_contribution;
use super::service::{SessionProfileService, SessionProfileServiceEvents};
use async_trait::async_trait;
use indexmap::IndexSet;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadProfile, HostThreadServerPool};
use orq_agent_host_support_2::agent_host::support::env::account_home_env_var;
use orq_api_5::api_pkg::{AGENT_PROFILE_AGENT_LABELS, SessionProfileAgentId, SessionProfileListResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use orq_root_3::session_profiles::errors::{SessionProfileError, session_profile_errors};
use orq_session_profiles_1::session_profiles::contributions::grok::{
    GrokLaunchContribution, GrokLaunchContributionContext, GrokLaunchContributionProfile, grok_profile_launch_contribution,
};
use orq_session_profiles_1::session_profiles::manifest::claude::ClaudePreparedSection;
use orq_session_profiles_1::session_profiles::manifest::codex::CodexPreparedSection;
use orq_session_profiles_1::session_profiles::manifest::grok::GrokPreparedSection;
use orq_session_profiles_1::session_profiles::manifest::opencode::OpenCodePreparedSection;
use rt::{Env, LocalBoxFuture, Promise};
use std::cell::RefCell;
use std::rc::Rc;

/// The lifecycle's lease source (`lifecycle.rs`); `AgentChatService.profile_leases()` implements it.
pub use super::lifecycle::PreparedDirLeases;

/// What one agent's contributor is given. `S` is the agent's section type (TS `<A>`); the agent is `S::AGENT`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileLaunchContext<S> {
    /// The prepared version the launch uses (`ensure_ready`'s answer).
    pub profile: HostThreadProfile,
    /// Its `manifest.json`'s `agentSection`, already validated.
    pub manifest_section: S,
    /// The managed account the chat runs under; `None` for the System identity.
    pub account_id: Option<String>,
    /// The account's home as the agent reads it: the launch env's home variable (`account_home_env_var`), else the resolver's `account_home`
    /// (the System home). `None` when neither names one.
    pub account_home: Option<String>,
    /// The chat's project root ("" when it has none).
    pub project_path: String,
    /// The account's launch env (registry entry env + `resolve_extra_env`), BEFORE the contribution.
    pub launch_env: Env,
}

/// What a contributor adds. Every field optional; the default = the account's launch as is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileLaunchContribution {
    /// Layered over the account's launch env (the contribution wins a collision).
    pub env: Option<Env>,
    /// Removed from the child's env after everything else is layered (and from `env` here).
    pub unset_env: Option<Vec<String>>,
    /// The thread's `homePath` (the resume identity's home, spec §7). Absent: whatever the agent's home variable names after `env` is applied,
    /// so a contributor that points `CODEX_HOME` at the prepared home moves `homePath` with it.
    pub home_path: Option<String>,
    /// The keyed provider server (OpenCode, `HostThreadServerPool`). Absent: the account's.
    pub server_pool: Option<HostThreadServerPool>,
}
impl From<GrokLaunchContribution> for ProfileLaunchContribution {
    fn from(contribution: GrokLaunchContribution) -> Self {
        let GrokLaunchContribution { env, home_path } = contribution;
        Self { env: Some(env), home_path: Some(home_path), ..Self::default() }
    }
}

/// A chat thread's launch fields, as `CreateHostThreadRequest` / `SetThreadIdentityRequest` carry them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatLaunchFields {
    pub launch_env: Env,
    pub unset_env: Option<Vec<String>>,
    pub home_path: Option<String>,
    pub server_pool: Option<HostThreadServerPool>,
}

/// The account's launch fields with a profile's contribution on top. `home_variable` is the agent's home variable (`account_home_env_var`).
pub fn apply_profile_contribution(base: &ChatLaunchFields, contribution: &ProfileLaunchContribution, home_variable: &str) -> ChatLaunchFields {
    let mut launch_env = base.launch_env.clone();
    launch_env.extend(contribution.env.iter().flatten().map(|(name, value)| (name.clone(), value.clone())));
    let removed = contribution.unset_env.as_deref().unwrap_or_default();
    for name in removed {
        launch_env.shift_remove(name);
    }
    // A variable the contribution sets is never unset by the account's list: the profile's value wins.
    let contributed = |name: &String| contribution.env.as_ref().is_some_and(|env| env.contains_key(name));
    let unset_env: IndexSet<String> = base.unset_env.iter().flatten().filter(|name| !contributed(name)).chain(removed).cloned().collect();
    let home_path = contribution
        .home_path
        .clone()
        .or_else(|| launch_env.get(home_variable).cloned())
        .or_else(|| if removed.iter().any(|name| name == home_variable) { None } else { base.home_path.clone() });
    ChatLaunchFields {
        launch_env,
        unset_env: (!unset_env.is_empty()).then(|| unset_env.into_iter().collect()),
        home_path: home_path.filter(|home| !home.is_empty()),
        server_pool: contribution.server_pool.clone().or_else(|| base.server_pool.clone()),
    }
}

/// What `AgentChatService` asks to launch a chat with a profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileLaunchRequest {
    pub profile_id: String,
    /// The chat's agent (its adapter id); one without profiles is refused.
    pub agent: String,
    /// The managed account id, or "" for the System identity.
    pub account_id: String,
    pub project_path: String,
    /// The account's launch fields, before the contribution.
    pub base: ChatLaunchFields,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedProfileLaunch {
    pub profile: HostThreadProfile,
    /// [`apply_profile_contribution`] of the agent's contribution over `base`.
    pub fields: ChatLaunchFields,
}

pub type ResolveProfileLaunch = Rc<dyn Fn(ProfileLaunchRequest) -> LocalBoxFuture<'static, rt::Result<ResolvedProfileLaunch>>>;

/// What the resolver asks of the lifecycle (TS `Pick<SessionProfileLifecycle, "ensureReady">`): tests put a fake here.
#[async_trait(?Send)]
pub trait ProfileLaunchLifecycle {
    /// See [`SessionProfileLifecycle::ensure_ready`](super::lifecycle::SessionProfileLifecycle::ensure_ready).
    async fn ensure_ready(&self, profile_id: &str, agent: SessionProfileAgentId, account_id: Option<&str>) -> rt::Result<SessionProfileReady>;
}

/// `(agent, account_id)` → that account's home (`None` account: System).
pub type ProfileAccountHome = Rc<dyn Fn(SessionProfileAgentId, Option<&str>) -> Option<String>>;

#[derive(Clone)]
pub struct ProfileLaunchResolverOptions {
    pub lifecycle: Rc<dyn ProfileLaunchLifecycle>,
    /// The account's home when the launch env names none (System: the agent's system home).
    pub account_home: Option<ProfileAccountHome>,
}

/// `ensure_ready(profile_id, agent, account)`, the prepared manifest's section, the agent's contribution over the account's launch. Fails only
/// with a `SessionProfileError`: a manifest that does not read, or a contributor that fails, is `PROFILE_NOT_READY` with the reason.
pub fn create_profile_launch_resolver(options: ProfileLaunchResolverOptions) -> ResolveProfileLaunch {
    Rc::new(move |request| {
        let options = options.clone();
        Box::pin(async move {
            // Per-agent launch contributions. Claude's isolation is read from its prepared manifest.
            match SessionProfileAgentId::from_name(&request.agent) {
                None => Err(session_profile_errors::unsupported_agent(&request.agent).into()),
                Some(SessionProfileAgentId::Claude) => {
                    resolve_launch(&options, request, async |_: ProfileLaunchContext<ClaudePreparedSection>| Ok(ProfileLaunchContribution::default())).await
                }
                Some(SessionProfileAgentId::Codex) => {
                    let contribute = async |ctx: ProfileLaunchContext<CodexPreparedSection>| codex_profile_launch_contribution(&ctx.profile).await;
                    resolve_launch(&options, request, contribute).await
                }
                Some(SessionProfileAgentId::Grok) => {
                    let contribute = async |ctx: ProfileLaunchContext<GrokPreparedSection>| {
                        let profile = GrokLaunchContributionProfile { prepared_dir: ctx.profile.prepared_dir };
                        grok_profile_launch_contribution(&GrokLaunchContributionContext { profile, account_home: ctx.account_home }).map(Into::into)
                    };
                    resolve_launch(&options, request, contribute).await
                }
                Some(SessionProfileAgentId::Opencode) => {
                    let contribute = async |ctx: ProfileLaunchContext<OpenCodePreparedSection>| opencode_launch_contribution(&ctx).await;
                    resolve_launch(&options, request, contribute).await
                }
            }
        })
    })
}

/// The resolver for the agent of `S`, with its contributor.
async fn resolve_launch<S: PreparedSectionFor>(
    options: &ProfileLaunchResolverOptions,
    request: ProfileLaunchRequest,
    contribute: impl AsyncFnOnce(ProfileLaunchContext<S>) -> rt::Result<ProfileLaunchContribution>,
) -> rt::Result<ResolvedProfileLaunch> {
    let agent = S::AGENT;
    let label = AGENT_PROFILE_AGENT_LABELS[agent];
    let ProfileLaunchRequest { profile_id, account_id, project_path, base, .. } = request;
    let account_id = Some(account_id).filter(|id| !id.is_empty());
    let ready = options.lifecycle.ensure_ready(&profile_id, agent, account_id.as_deref()).await?;
    let profile = HostThreadProfile { profile_id: ready.profile_id, revision: ready.revision, prepared_dir: ready.prepared_dir };
    let expected = ExpectedPreparedManifest { profile_id: &profile.profile_id, revision: &profile.revision };
    let manifest_section = match read_prepared_manifest::<S>(&profile.prepared_dir, expected).await {
        Ok(manifest) => manifest.agent_section,
        Err(error) => {
            let detail = if error.is::<PreparedManifestError>() { error.message() } else { "its manifest could not be read." };
            return Err(session_profile_errors::not_ready(format!("The Agent Profile is not prepared for {label}: {detail}")).into());
        }
    };
    let home_variable = home_variable(agent);
    let account_home = base
        .launch_env
        .get(home_variable)
        .cloned()
        .or_else(|| options.account_home.as_ref().and_then(|account_home| account_home(agent, account_id.as_deref())));
    let launch_env = base.launch_env.clone();
    let context = ProfileLaunchContext { profile: profile.clone(), manifest_section, account_id, account_home, project_path, launch_env };
    match contribute(context).await {
        Ok(contribution) => Ok(ResolvedProfileLaunch { profile, fields: apply_profile_contribution(&base, &contribution, home_variable) }),
        Err(error) if error.is::<SessionProfileError>() => Err(error),
        Err(error) => {
            let reason = format!("The Agent Profile could not be applied to {label}: {}", error.message());
            Err(session_profile_errors::not_ready(reason).into())
        }
    }
}

/// The agent's home variable.
fn home_variable(agent: SessionProfileAgentId) -> &'static str {
    account_home_env_var(match agent {
        SessionProfileAgentId::Claude => AgentAdapterId::Claude,
        SessionProfileAgentId::Codex => AgentAdapterId::Codex,
        SessionProfileAgentId::Grok => AgentAdapterId::Grok,
        SessionProfileAgentId::Opencode => AgentAdapterId::Opencode,
    })
}

/// The user-facing notice of a deleted profile's fallback (spec §5.6).
pub fn deleted_profile_notice(name: Option<&str>) -> String {
    match name {
        Some(name) if !name.is_empty() => format!("Agent Profile \"{name}\" was deleted; this chat now uses Global."),
        _ => "This chat's Agent Profile was deleted; it now uses Global.".to_owned(),
    }
}

/// What [`SessionProfileNames::track`] follows: the [`SessionProfileService`], or a test's fake.
#[async_trait(?Send)]
pub trait SessionProfileNamesSource {
    /// Only the profiles' `id`s and the errors' `profile_id`s are read.
    async fn list(&self) -> rt::Result<SessionProfileListResponse>;
    /// The source's emitters (a clone shares them).
    fn events(&self) -> SessionProfileServiceEvents;
}

/// Follows which profiles exist now ([`live_ids`](Self::live_ids)): what workflow validation checks an agent block's `profileId` against
/// (§5.5), synchronously. Shared as the `Rc` [`new`](Self::new) answers.
#[derive(Debug, Default)]
pub struct SessionProfileNames {
    /// Created or changed since tracking began (live unless deleted after).
    seen: RefCell<IndexSet<String>>,
    /// Deleted since tracking began: a list read that started before the delete must not revive them.
    gone: RefCell<IndexSet<String>>,
    /// The ids the first list read answered (unreadable profile directories too); `None` until it landed.
    listed: RefCell<Option<IndexSet<String>>>,
}
impl SessionProfileNames {
    /// `new SessionProfileNames()`.
    pub fn new() -> Rc<Self> {
        Rc::default()
    }

    /// The ids of the profiles that exist now, or `None` until the first list read landed (unknown).
    pub fn live_ids(&self) -> Option<Vec<String>> {
        let listed = self.listed.borrow();
        let (seen, gone) = (self.seen.borrow(), self.gone.borrow());
        Some(listed.as_ref()?.union(&seen).filter(|id| !gone.contains(*id)).cloned().collect())
    }

    /// Subscribes to the service's changes and starts filling from its list now, whether or not the answer is awaited. A failed initial read
    /// leaves the live ids unknown.
    pub fn track(self: &Rc<Self>, service: Rc<dyn SessionProfileNamesSource>) -> Promise<()> {
        let events = service.events();
        let this = self.clone();
        events.changed.on(move |payload| {
            this.seen.borrow_mut().insert(payload.profile_id.clone());
            this.gone.borrow_mut().shift_remove(&payload.profile_id);
        });
        let this = self.clone();
        events.deleted.on(move |payload| {
            this.seen.borrow_mut().shift_remove(&payload.profile_id);
            this.gone.borrow_mut().insert(payload.profile_id.clone());
        });
        let this = self.clone();
        rt::spawn(async move {
            if let Ok(SessionProfileListResponse { profiles, errors }) = service.list().await {
                // An unreadable profile directory still exists: a block naming it is not "missing".
                let ids = profiles.into_iter().map(|profile| profile.id).chain(errors.into_iter().map(|error| error.profile_id));
                *this.listed.borrow_mut() = Some(ids.collect());
            }
        })
    }
}

#[cfg(test)]
#[path = "launch_test.rs"]
mod launch_test;
