//! Port of apps/daemon/src/agent-host/adapters/codex/profile.ts
//!
//! Codex adapter: an Agent Profile thread's own config (spec 2026-10-18 §6.2).
//!
//! A profile thread runs in its prepared `CODEX_HOME` (the daemon's launch contribution points `CODEX_HOME` and the thread's home at it), which
//! already holds only the profile's skills, MCP servers, plugins, hooks and instructions. One global source is left: Codex reads user skills
//! from `$HOME/.agents/skills` whatever `CODEX_HOME` is. So at every `thread/start` AND `thread/resume` (thread config is not persisted) the
//! session lists the thread's skills (`skills/list` with its cwd) and switches off, in the thread's `config`, every one that is not the
//! profile's:
//!
//! - any skill under a user skill root outside the home (`$HOME/.agents/skills`, and `$HOME/.agents/plugins` should a marketplace there surface
//!   one): the prepared manifest's `userSkillRoots` plus the child's own `$HOME`, each also by realpath;
//! - any other `user`-scoped skill that does not live inside the prepared home (Codex canonicalizes skill paths, so a symlinked global skill
//!   shows up at its real location).
//!
//! Repo skills (`.agents/skills`, `.codex/skills` of the project) stay, as in a Global chat; bundled (`system`) skills are hidden by the home's
//! `[skills.bundled] enabled = false`.
//!
//! The override is NESTED: `config: {skills: {config: [{path, enabled: false}, …]}}` (verified on codex-cli 0.159.0 against a capturing mock
//! provider: the disabled skill is absent from the model request, the profile's present). A table value is merged into the config, so the home's
//! `skills.bundled` stays. Quoted dotted keys are silently ignored, so never send those.
use indexmap::IndexSet;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::{SkillScope, SkillsListEntry};
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::CodexThreadConfig;
use orq_adapters_1::agent_host::adapters::profile_manifest::ProfileLaunchError;
use orq_session_profiles_1::session_profiles::manifest::codex::CodexPreparedSection;
use rt::{Result, fs, path::join};
use serde_json::{Value, json};

/// What a profile session is started with (the adapter builds it from the prepared manifest).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexProfileLaunch {
    /// The prepared home (`HostThreadProfile::prepared_dir`): the child's `CODEX_HOME`.
    pub codex_home: String,
    /// Its realpath when it differs (skill paths come back canonical).
    pub codex_home_real: Option<String>,
    /// User skill roots outside the home whose skills are switched off, each also by realpath.
    pub user_skill_roots: Vec<String>,
}

fn inside(path: &str, root: &str) -> bool {
    let base = root.strip_suffix('/').unwrap_or(root);
    !base.is_empty() && path.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The `SKILL.md` paths, from a `skills/list` answer, that a profile thread switches off (see the module header). Deduplicated, in listing
/// order.
pub fn codex_profile_skill_disables(entries: &[SkillsListEntry], launch: &CodexProfileLaunch) -> Vec<String> {
    let homes = [Some(&launch.codex_home), launch.codex_home_real.as_ref()].map(|home| home.filter(|dir| !dir.is_empty()));
    let mut out: Vec<String> = Vec::new();
    for skill in entries.iter().flat_map(|entry| &entry.skills) {
        let path = &skill.path;
        if path.is_empty() || out.contains(path) {
            continue;
        }
        let ours = homes.iter().flatten().any(|home| inside(path, home));
        let global = launch.user_skill_roots.iter().any(|root| inside(path, root));
        if global || (skill.scope == SkillScope::User && !ours) {
            out.push(path.clone());
        }
    }
    out
}

/// The thread `config` switching `paths` off (nested; empty = nothing to send).
pub fn codex_profile_skills_config(paths: &[String]) -> CodexThreadConfig {
    if paths.is_empty() {
        return CodexThreadConfig::new();
    }
    let off: Vec<Value> = paths.iter().map(|path| json!({ "path": path, "enabled": false })).collect();
    [("skills".to_owned(), json!({ "config": off }))].into_iter().collect()
}

/// The session's [`CodexProfileLaunch`] for a prepared home and its manifest section, with the child's own `$HOME` roots added and every path
/// also by realpath. Fails with a `ProfileLaunchError` when the home's seeded state DB is gone (never launch an unseeded home: it would rescan
/// the whole history first, spec §6.2; the daemon prepares a new version).
pub async fn codex_profile_launch(prepared_dir: &str, section: &CodexPreparedSection, child_home: Option<&str>) -> Result<CodexProfileLaunch> {
    if let Some(state_db_file) = section.state_db_file.as_ref().filter(|file| !file.is_empty()) {
        let db = fs::lstat(&join(&[prepared_dir, state_db_file])).await;
        if !db.is_ok_and(|db| db.is_file()) {
            return Err(ProfileLaunchError::new(
                "This chat's Agent Profile could not be loaded, so the agent was not started: its prepared Codex home is not seeded; it is being prepared again.",
            )
            .into());
        }
    }
    let mut roots: IndexSet<String> = section.user_skill_roots.iter().flatten().cloned().collect();
    if let Some(child_home) = child_home.filter(|home| !home.is_empty()) {
        roots.insert(join(&[child_home, ".agents", "skills"]));
        roots.insert(join(&[child_home, ".agents", "plugins"]));
    }
    for root in roots.clone() {
        if let Ok(real) = fs::realpath(&root).await {
            roots.insert(real);
        }
    }
    let real = fs::realpath(prepared_dir).await.ok();
    Ok(CodexProfileLaunch {
        codex_home: prepared_dir.to_owned(),
        codex_home_real: real.filter(|real| real != prepared_dir),
        user_skill_roots: roots.into_iter().collect(),
    })
}
