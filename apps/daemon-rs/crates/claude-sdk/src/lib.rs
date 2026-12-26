//! `@anthropic-ai/claude-agent-sdk` 0.3.278, as the daemon uses it: [`query`] drives the Claude Code CLI over its
//! stream-json protocol, and the session functions read and fork its transcripts.
//!
//! | TypeScript | here |
//! | --- | --- |
//! | `query({ prompt, options })` | [`query`]`(`[`QueryParams`]`)`; the `Query` is an `Rc<dyn `[`Query`]`>`, which a test may implement |
//! | `prompt: string \| AsyncIterable` | [`Prompt`] |
//! | `Options` | [`Options`], a plain struct with a `Default` |
//! | `SDKMessage`, `SDKUserMessage` | [`SDKMessage`]: the CLI's JSON with accessors |
//! | `canUseTool`, `PermissionResult`, `PermissionUpdate`, `PermissionMode` | [`CanUseTool`] (made by [`can_use_tool`]), … |
//! | `hooks`, `onUserDialog`, `onElicitation` | [`HookCallbackMatcher`] of [`hook_callback`]s, [`on_user_dialog`], [`on_elicitation`] |
//! | `mcpServers`, `{ type: "sdk", instance }` | [`McpServerConfig`], [`McpSdkServerConfigWithInstance`] with an `mcp_sdk` `McpServer` |
//! | `spawnClaudeCodeProcess`, `SpawnedProcess`, `SpawnOptions` | [`SpawnClaudeCodeProcess`], [`SpawnedProcess`], [`SpawnOptions`] |
//! | `AbortError` | [`AbortError`], by `error.is::<AbortError>()` |
//! | `getSessionMessages`, `forkSession`, `importSessionToStore` | [`sessions`] |
//! | a fake `claude` in a test | [`testing::FakeCli`] |
//!
//! ```no_run
//! # use claude_sdk::*;
//! # async fn f() -> rt::Result<()> {
//! let q = query(QueryParams {
//!     prompt: Prompt::stream(futures::stream::iter([SDKMessage::user("hi")])),
//!     options: Options {
//!         model: Some("sonnet".into()),
//!         system_prompt: Some(SystemPrompt::claude_code(None)),
//!         can_use_tool: Some(can_use_tool(|_tool, input, _options| async { Ok(Some(PermissionResult::allow(input))) })),
//!         ..Options::default()
//!     },
//! })?;
//! let models = q.supported_models().await?;
//! while let Some(message) = q.next().await? {
//!     if message.type_() == "result" {
//!         q.close();
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! What a query fails with has `telemetryMessage` and `errorClass` props (`process_exited_nonzero`,
//! `process_killed_by_signal`, `error_result`, `executable_not_found`, `executable_launch_failed`, `spawn_failed`,
//! `process_error`, `control_request_failed`, `aborted`).
mod errors;
mod hooks;
mod launch;
mod lines;
mod mcp_servers;
mod messages;
mod options;
mod permissions;
mod process;
mod query;
pub mod sessions;
mod string_union;
pub mod testing;
mod transport;

pub use errors::AbortError;
pub use hooks::*;
pub use launch::SDK_VERSION;
pub use mcp_servers::{McpSdkServerConfigWithInstance, McpServerConfig, SdkMcpInstance};
pub use messages::{SDKMessage, SDKUserMessage};
pub use options::*;
pub use permissions::*;
pub use process::{OnExit, SpawnClaudeCodeProcess, SpawnOptions, SpawnedProcess};
pub use query::{InterruptReceipt, Prompt, Query, QueryParams, ReadFileOptions, query};
pub use sessions::*;

#[cfg(test)]
#[path = "golden_test.rs"]
mod golden_test;
#[cfg(test)]
#[path = "options_test.rs"]
mod options_test;
#[cfg(test)]
#[path = "query_test.rs"]
mod query_test;
#[cfg(test)]
#[path = "spawn_test.rs"]
mod spawn_test;
