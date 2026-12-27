//! Port of apps/daemon/src/agent-host/adapters/codex/box-launch.ts
//!
//! Codex adapter: `codex app-server` in a box (spec 2026-10-19 §7, §8.4, §8.5).
//!
//! - The launch (`boxes/mod.rs`): the System account refused, the config (the account home, or a profile's prepared home) synced, the thread's
//!   rollout pushed for a resume, and the box's `codex` resolved (installed with `npm i -g @openai/codex` when the box has none) and
//!   version-gated.
//! - The child runs with the box env and `CODEX_HOME` mapped; it holds no `auth.json`: the session logs it in with `chatgptAuthTokens` and
//!   answers its refresh requests through the broker.
//! - Orquester's session tools reach it through `orq-agent mcp-bridge`: the endpoint and its credential stay here, so the box gets no bearer env
//!   variable at all.
use indexmap::IndexMap;
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::CODEX_SESSION_TOOLS_TOKEN_ENV;
use orq_adapter_codex_5::agent_host::adapters::codex::profile::CodexProfileLaunch;
use orq_adapter_opencode_1::agent_host::adapters::codex::probe::{MINIMUM_CODEX_VERSION, meets_minimum_version};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxLaunchAgent, BoxLaunchInput, require_boxes};
use orq_agent_host_orchestration_1::agent_host::boxes::errors::{BoxLaunchError, BoxLaunchErrorCode};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::McpBridgeArgv;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_api_1::api_pkg::box_protocol::{BoxPathParams, box_methods};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxRequestOptions};
use rt::{Env, Result, json, re};
use serde_json::{Value, json};
use std::rc::Rc;

/// The thread's Codex session id a cursor names, for the transcript push (`{threadId}`).
fn codex_session_ref(cursor: Option<&Value>) -> Option<String> {
    json::non_empty(json::get_str(cursor?, &["threadId"])).map(str::to_owned)
}

/// `codex --version` (`codex-cli 0.159.0`) → `0.159.0`; `None` when it does not read.
fn parse_codex_version(output: &str) -> Option<String> {
    re!(r"(\d+\.\d+\.\d+[^\s]*)").exec(output)?.get(1).map(str::to_owned)
}

/// Prepare the box start and gate the box's `codex` version. `box_` is `input`'s own; `codex_home` a HOST path. Fails with a `BoxLaunchError` the
/// chat shows, the launch closed.
pub async fn launch_codex_in_box(context: &AdapterContext, input: &StartSessionInput, box_: &HostThreadBox, codex_home: Option<&str>) -> Result<Rc<BoxLaunch>> {
    let (logger, thread_id) = (context.logger.clone(), input.thread_id.clone());
    let launch = require_boxes(context.boxes.as_ref())?
        .launch(BoxLaunchInput {
            profile: input.profile.clone(),
            config_root: codex_home.map(str::to_owned),
            resume_session_ref: codex_session_ref(input.resume_cursor.as_ref()),
            signal: Some(context.signal.clone()),
            on_progress: Some(Rc::new(move |message| logger.info(&format!("codex: {message}"), Some(json!({ "threadId": thread_id }).into())))),
            ..BoxLaunchInput::new(input.thread_id.clone(), BoxLaunchAgent::Codex, box_.clone(), input.home.clone(), input.cwd.clone())
        })
        .await?;
    let version = parse_codex_version(&launch.version(&[]).await.unwrap_or_default());
    if !meets_minimum_version(version.as_deref(), MINIMUM_CODEX_VERSION) {
        launch.close().await;
        let version = version.as_deref().unwrap_or("(version unreadable)");
        return Err(BoxLaunchError::new(
            BoxLaunchErrorCode::BoxCliVersion,
            format!(
                "In the box: codex {version} is below the required {MINIMUM_CODEX_VERSION}. Update it in the box's terminal (npm update -g @openai/codex), then send the message again."
            ),
        )
        .into());
    }
    Ok(launch)
}

/// The session-tool endpoint and its credential, which stay on this side. No `Debug`: the token must not reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexBoxGrant {
    pub url: String,
    pub token: String,
}

/// [`codex_box_session_pieces`]'s input. Every path is the HOST's.
#[derive(Clone)]
pub struct CodexBoxSessionPiecesInput {
    pub launch: Rc<BoxLaunch>,
    pub host_env: Env,
    pub cwd: String,
    pub codex_home: Option<String>,
    pub profile: Option<CodexProfileLaunch>,
    pub grant: Option<CodexBoxGrant>,
}

/// What a `CodexSession` gets for a box start. Every path is the BOX's.
#[derive(Clone)]
pub struct CodexBoxSessionPieces {
    pub env: Env,
    pub env_unset: Vec<String>,
    pub cwd: String,
    pub codex_home: Option<String>,
    pub profile: Option<CodexProfileLaunch>,
    /// The session-tool bridge's argv.
    pub bridge: Option<McpBridgeArgv>,
}

/// The box env, cwd, home, profile and session-tool bridge of a box start.
pub async fn codex_box_session_pieces(input: CodexBoxSessionPiecesInput) -> Result<CodexBoxSessionPieces> {
    let CodexBoxSessionPiecesInput { launch, mut host_env, cwd, codex_home, profile, grant } = input;
    // The bearer never enters the box: the bridge holds it on this side.
    host_env.shift_remove(CODEX_SESSION_TOOLS_TOKEN_ENV);
    let mut box_env = launch.env(&host_env);
    let codex_home = codex_home.map(|home| launch.to_box(&home));
    if let Some(home) = &codex_home {
        box_env.env.insert("CODEX_HOME".to_owned(), home.clone());
    }
    let profile = match profile {
        None => None,
        Some(profile) => {
            // The home Codex reports on `initialize` is the BOX's path, perhaps canonicalised there.
            let box_home = launch.to_box(&profile.codex_home);
            let params = BoxPathParams { path: box_home.clone() };
            let box_real = launch.connection.request(box_methods::FsRealpath, params, BoxRequestOptions::default()).await.ok();
            Some(CodexProfileLaunch {
                codex_home_real: box_real.filter(|real| *real != box_home),
                codex_home: box_home,
                user_skill_roots: profile.user_skill_roots.iter().map(|root| launch.to_box(root)).collect(),
            })
        }
    };
    let bridge = match grant {
        None => None,
        Some(grant) => {
            let headers = IndexMap::from([("Authorization".to_owned(), format!("Bearer {}", grant.token))]);
            Some(launch.bridge_http("orquester", &grant.url, headers).await?)
        }
    };
    Ok(CodexBoxSessionPieces { env: box_env.env, env_unset: box_env.unset, cwd: launch.to_box(&cwd), codex_home, profile, bridge })
}
