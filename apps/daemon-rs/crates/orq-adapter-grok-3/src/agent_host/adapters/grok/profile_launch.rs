//! Port of apps/daemon/src/agent-host/adapters/grok/profile-launch.ts
//!
//! Grok adapter: what a profile thread launches with (Agent Profiles spec §6.0, §6.3).
//!
//! A Grok profile chat runs with `GROK_HOME` = its prepared (version) directory and `GROK_AUTH_PATH` = the account's `auth.json`; both arrive
//! in the launch env from the daemon's contribution (`session_profiles/contributions/grok.rs`). [`prepare_grok_profile_spawn`] does the rest
//! before EVERY spawn of `grok agent stdio`:
//! - reads the prepared section (`load_profile_manifest::<GrokPreparedSection>`; a missing or mismatched one FAILS the start, never a Global
//!   launch);
//! - computes `[skills] ignore` afresh (`grok_skill_ignore_list`: Grok follows symlinked entries, so one linked in since the last spawn must be
//!   listed);
//! - runs `grok inspect --json` under the profile home (cwd = the home, so no project layer joins in and the project's own plugins stay as in
//!   Global) and denies every discovered plugin by exact name (`[plugins] disabled`) except the profile's own. An inspect that fails FAILS the
//!   start: a chat never launches with an unknown plugin set. boxes: a box thread's inspect runs in its box (`inspect` =
//!   `box_grok_plugin_names`, `box_launch.rs`), whose Grok loads the box's plugins;
//! - renders `config.toml` from the prepared base (`render_grok_profile_config_toml`) and replaces the home's file atomically (temp + rename;
//!   0600, it carries the profile's MCP secrets). Grok rewrites that file itself, hence at every spawn;
//! - answers the argv the `agent` subcommand gets (`--no-leader`, one `--plugin-dir` per profile plugin and the generated hooks plugin) and the
//!   env the child must carry (`GROK_HOME` = the home, `GROK_PROFILE_ENV`).
//!
//! SHARED HOME, NOT PER-THREAD. Every chat of a profile version uses the one home; the rendered `config.toml` does not depend on the thread, the
//! project or the account, so concurrent spawns write the same content. Renders in this host are serialized per home; the file is swapped by
//! rename, so a starting CLI reads the old or the new file, never a torn one.
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_isolation::grok::{
    GROK_AUTH_PATH_ENV, GROK_PROFILE_ENV, GrokDiscoveredPluginNamesOptions, GrokPluginNamesResult, GrokProfileConfigInput, GrokSkillIgnoreListOptions,
    grok_discovered_plugin_names, grok_skill_ignore_list, render_grok_profile_config_toml,
};
use orq_adapters_1::agent_host::adapters::profile_manifest::{ProfileLaunchError, load_profile_manifest};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_session_profiles_1::session_profiles::manifest::grok::GrokPreparedSection;
use rt::fs::RmOptions;
use rt::path::{is_absolute, join, relative};
use rt::{Env, Error, LocalBoxFuture, Promise, Result, crypto, fs, os};
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use toml_patch::TomlValue;

/// What a profile spawn adds to the Global launch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokProfileSpawn {
    /// Laid over the child's env.
    pub env: Env,
    /// Options of the `agent` subcommand: inserted right after `agent` ([`with_agent_options`]).
    pub agent_args: Vec<String>,
}

/// `grok_discovered_plugin_names`' contract: a failure is an error text, never a panic or an `Err` of another kind.
pub type GrokPluginInspect = Rc<dyn Fn(GrokDiscoveredPluginNamesOptions) -> LocalBoxFuture<'static, GrokPluginNamesResult>>;

/// [`prepare_grok_profile_spawn`]'s input.
#[derive(Clone)]
pub struct GrokProfileSpawnInput {
    pub profile: Option<HostThreadProfile>,
    /// The child's env as `build_env` made it (`HOME`, `GROK_AUTH_PATH` from the launch env).
    pub env: Env,
    /// The resolved `grok` binary (a box thread's: the box's).
    pub command: String,
    /// `grok inspect --json` elsewhere than this machine: a box thread's runs in its box; tests pass a stand-in. Default:
    /// `grok_discovered_plugin_names`.
    pub inspect: Option<GrokPluginInspect>,
}

/// The profile launch for a start, or `None` for a Global thread. Fails with a
/// [`ProfileLaunchError`](orq_adapters_1::agent_host::adapters::profile_manifest::ProfileLaunchError) (the start fails with its message) when
/// the home cannot be launched from.
pub async fn prepare_grok_profile_spawn(input: GrokProfileSpawnInput) -> Result<Option<GrokProfileSpawn>> {
    let section = load_profile_manifest::<GrokPreparedSection>(input.profile.as_ref()).await?;
    let (Some(section), Some(profile)) = (section, &input.profile) else { return Ok(None) };
    let home = profile.prepared_dir.clone();
    let auth_path = input.env.get(GROK_AUTH_PATH_ENV).filter(|path| !path.is_empty() && is_absolute(path));
    let Some(auth_path) = auth_path else {
        return Err(not_loaded("the launch names no Grok sign-in (GROK_AUTH_PATH).", None));
    };
    if is_inside(&home, auth_path) {
        return Err(not_loaded("the Grok sign-in cannot live in the profile's home.", None));
    }
    let mut agent_args = vec!["--no-leader".to_owned()];
    for path in section.plugins.iter().map(|plugin| &plugin.path).chain(section.hooks_plugin.iter().map(|plugin| &plugin.path)) {
        agent_args.extend(["--plugin-dir".to_owned(), join(&[&home, path])]);
    }
    let env = profile_env(Env::new(), &home);
    render_serialized(&home, render_config(home.clone(), section, input)).await?;
    Ok(Some(GrokProfileSpawn { env, agent_args }))
}

fn not_loaded(reason: &str, cause: Option<Error>) -> Error {
    let message = format!("This chat's Agent Profile could not be loaded, so the agent was not started: {reason}");
    ProfileLaunchError { message, cause }.into()
}

/// `{ ...env, ...GROK_PROFILE_ENV, GROK_HOME: home }`.
fn profile_env(mut env: Env, home: &str) -> Env {
    env.extend(GROK_PROFILE_ENV.map(|(name, value)| (name.to_owned(), value.to_owned())));
    env.insert("GROK_HOME".to_owned(), home.to_owned());
    env
}

/// `args` (a `grok_spawn_args` answer) with `agent_args` right after the `agent` subcommand.
pub fn with_agent_options(args: &[&str], agent_args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    if let Some(at) = args.iter().position(|arg| *arg == "agent") {
        out.splice(at + 1..at + 1, agent_args.iter().cloned());
    }
    out
}

fn is_inside(dir: &str, path: &str) -> bool {
    let rel = relative(dir, path);
    rel.is_empty() || (!rel.starts_with("..") && !is_absolute(&rel))
}

thread_local! {
    /// One render at a time per home in this host; a failed render does not block the next.
    static RENDERS: RefCell<IndexMap<String, Promise<()>>> = RefCell::default();
}

async fn render_serialized(home: &str, work: impl Future<Output = Result<()>> + 'static) -> Result<()> {
    let previous = RENDERS.with_borrow(|renders| renders.get(home).cloned());
    let next = rt::spawn(async move {
        if let Some(previous) = previous {
            previous.await;
        }
        work.await
    });
    let ended = next.clone();
    let settled = rt::spawn(async move {
        let _ = ended.await;
    });
    RENDERS.with_borrow_mut(|renders| renders.insert(home.to_owned(), settled.clone()));
    let home = home.to_owned();
    rt::spawn(async move {
        settled.clone().await;
        RENDERS.with_borrow_mut(|renders| {
            if renders.get(&home).is_some_and(|last| last.ptr_eq(&settled)) {
                renders.shift_remove(&home);
            }
        });
    })
    .detach();
    next.await
}

async fn render_config(home: String, section: GrokPreparedSection, input: GrokProfileSpawnInput) -> Result<()> {
    let Some(config_base) = &section.config_base else {
        return Err(not_loaded("its prepared Grok home has no base config (prepare the profile again).", None));
    };
    let parsed = match fs::read_file_to_string(&join(&[&home, config_base])).await {
        Ok(text) => toml_patch::parse(text),
        Err(error) => Err(error),
    };
    let mut carried_over = parsed.map_err(|error| not_loaded("its prepared Grok config could not be read.", Some(error)))?;
    let mcp_servers = carried_over.remove("mcp_servers").and_then(TomlValue::into_table).unwrap_or_default();

    let skills_ignore = grok_skill_ignore_list(&GrokSkillIgnoreListOptions {
        home: input.env.get("HOME").cloned().unwrap_or_else(os::homedir),
        grok_home: home.clone(),
        hide_bundled: section.hide_bundled_skills,
    })
    .await;

    let options = GrokDiscoveredPluginNamesOptions { grok_bin: input.command, env: profile_env(input.env, &home), cwd: home.clone(), ..Default::default() };
    let discovered = match &input.inspect {
        Some(inspect) => inspect(options).await,
        None => grok_discovered_plugin_names(options).await,
    };
    let names = discovered.map_err(|error| {
        not_loaded(&format!("Grok's plugin list could not be read ({error}), and a chat never starts with unknown plugins."), None)
    })?;
    let own: IndexSet<&str> =
        section.plugins.iter().map(|plugin| plugin.name.as_str()).chain(section.hooks_plugin.iter().map(|plugin| plugin.name.as_str())).collect();
    let plugins_disabled = names.into_iter().filter(|name| !own.contains(name.as_str())).collect();

    let text = render_grok_profile_config_toml(&GrokProfileConfigInput { carried_over, mcp_servers, skills_ignore, plugins_disabled })?;
    let target = join(&[&home, "config.toml"]);
    let temp = join(&[&home, &format!(".config.toml.{}.tmp", crypto::random_uuid())]);
    if let Err(error) = replace_file(&temp, &target, &text).await {
        let _ = fs::rm(&temp, RmOptions::FORCE).await;
        return Err(not_loaded("its Grok config could not be written.", Some(error)));
    }
    Ok(())
}

/// Writes `text` to `temp` (0600, a new file) and renames it to `target`.
async fn replace_file(temp: &str, target: &str, text: &str) -> Result<()> {
    let handle = fs::open_with_mode(temp, "wx", 0o600).await?;
    let written = handle.write_file(text).await;
    handle.close().await?;
    written?;
    fs::chmod(temp, 0o600).await?;
    fs::rename(temp, target).await
}
