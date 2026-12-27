//! Port of apps/daemon/src/agent-host/adapters/auth-status.test.ts
//!
//! One rule, four adapters: **`unknown` is not `unauthenticated`** (spec §7.7).
//!
//! T3's Claude driver emits `auth: {status:"unknown"}` on every failure and ambiguity path (disabled, version probe failed, timed out,
//! capabilities missing, no credentials found, pending) and `"authenticated"` only when the initialization result positively yields
//! credentials (`apps/server/src/provider/Layers/ClaudeProvider.ts:452,478,496,520,552,582-587,617,632`). `unauthenticated` is reserved for a
//! driver that can PROVE it: `CodexProvider.ts:553` (the credential answer says an OpenAI login is required) and `GrokProvider.ts:491` (the
//! CLI printed that it is not logged in).
//!
//! The rule is load-bearing rather than cosmetic: the client turns `unauthenticated` into "needs signing in again", and a Claude probe reading
//! its own silence as a verdict toasted exactly that at a host whose managed accounts were all valid.
use async_trait::async_trait;
use orq_adapter_claude_4::agent_host::adapters::claude::probe::{BuildClaudeSnapshotInput, ClaudeProbeResult, build_claude_snapshot};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{CodexPeer, CodexPeerHandlers, CodexPeerOptions, CodexServerRequest};
use orq_adapter_opencode_1::agent_host::adapters::codex::probe::{CodexProbeInput, probe_codex};
use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::{BuildSnapshotInput, OpenCodeInventory, build_snapshot};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderAuth, ProviderAuthStatus};
use rt::json::{self, Value};
use rt::stream::{PassThrough, Writable};
use rt::{Error, Result};
use serde_json::json;
use std::rc::Rc;

const CHECKED_AT: &str = "2026-09-21T10:00:00.000Z";

fn claude_auth(probe: Option<ClaudeProbeResult>) -> ProviderAuth {
    let input = BuildClaudeSnapshotInput {
        checked_at: CHECKED_AT.to_owned(),
        binary_path: Some("/bin/claude".to_owned()),
        version: Some("2.1.210".to_owned()),
        probe,
        ..Default::default()
    };
    build_claude_snapshot(input).unwrap().snapshot.auth
}

/// `{ slashCommands: [], models: [] }`.
fn silent_probe() -> ClaudeProbeResult {
    ClaudeProbeResult { models: json!([]), ..Default::default() }
}

/// The app-server only answers here.
struct NoHandlers;
#[async_trait(?Send)]
impl CodexPeerHandlers for NoHandlers {
    async fn on_request(&self, _request: CodexServerRequest) -> Result<Value> {
        Err(Error::new("no server request is expected"))
    }
    fn on_notification(&self, _method: &str, _params: Option<&Value>) -> Result<()> {
        Ok(())
    }
    fn on_unknown_frame(&self, frame: &Value, reason: &str) {
        panic!("{reason}: {frame}");
    }
    fn on_malformed_line(&self, line: &str, _error: &Error) {
        panic!("malformed: {line}");
    }
}

/// Raw RPC evidence only: authentication is computed by the real probe. The peer is a real one whose server answers `account/read` with
/// `account`, and every other request with an error.
async fn codex_auth_status(account: Option<Value>) -> ProviderAuthStatus {
    let stdout = PassThrough::new();
    let replies = stdout.clone();
    let stdin = Writable::sink(move |chunk| {
        for line in rt::stream::text(chunk).lines().filter(|line| !line.is_empty()) {
            let request = json::parse(line).unwrap();
            let reply = match &account {
                Some(account) if request["method"] == "account/read" => json!({ "id": request["id"], "result": account }),
                _ => json!({ "id": request["id"], "error": { "code": -32603, "message": "RPC unavailable" } }),
            };
            replies.write(format!("{}\n", json::stringify(&reply)));
        }
    });
    let peer = CodexPeer::new(CodexPeerOptions { stdin, stdout: stdout.into(), handlers: Rc::new(NoHandlers), on_frame: None });
    let initialize = json!({ "userAgent": "codex/0.154.0", "codexHome": "/account", "platformFamily": "unix", "platformOs": "linux" });
    let input = CodexProbeInput {
        peer,
        initialize: serde_json::from_value(initialize).unwrap(),
        cwd: None,
        now_iso: CHECKED_AT.to_owned(),
        on_warning: None,
    };
    probe_codex(input).await.unwrap().auth.status
}

// claude: an init result that merely lacks account info is an AMBIGUITY

/// "is `unknown` when the probe itself failed"
#[test]
fn claude_is_unknown_when_the_probe_failed() {
    assert_eq!(claude_auth(None).status, ProviderAuthStatus::Unknown);
}

/// "is `unknown` — never `unauthenticated` — when the init carried no account"
#[test]
fn claude_is_unknown_when_the_init_carried_no_account() {
    // claude initialises fine under API-key/Bedrock envs and under logins whose account block it does not return.
    assert_eq!(claude_auth(Some(silent_probe())).status, ProviderAuthStatus::Unknown);
}

/// "keeps the api provider on the ambiguous verdict, for the card to label"
#[test]
fn claude_keeps_the_api_provider_on_the_ambiguous_verdict() {
    let auth = claude_auth(Some(ClaudeProbeResult { api_provider: Some("bedrock".to_owned()), ..silent_probe() }));
    assert_eq!(auth.status, ProviderAuthStatus::Unknown);
    assert_eq!(auth.r#type.as_deref(), Some("bedrock"));
}

/// "is `authenticated` only once the init POSITIVELY yields credentials"
#[test]
fn claude_is_authenticated_once_the_init_yields_credentials() {
    let by_email = claude_auth(Some(ClaudeProbeResult { email: Some("a@b.c".to_owned()), ..silent_probe() }));
    assert_eq!(by_email.status, ProviderAuthStatus::Authenticated);
    assert_eq!(by_email.email.as_deref(), Some("a@b.c"));

    let by_plan = claude_auth(Some(ClaudeProbeResult { subscription_type: Some("max".to_owned()), ..silent_probe() }));
    assert_eq!(by_plan.status, ProviderAuthStatus::Authenticated);
    assert_eq!(by_plan.label.as_deref(), Some("max"));
}

// codex: the credential answer is the proof

/// "is `unknown` when `account/read` could not be read at all"
#[rt::test]
async fn codex_is_unknown_when_account_read_failed() {
    assert_eq!(codex_auth_status(None).await, ProviderAuthStatus::Unknown);
}

/// "is `unauthenticated` ONLY when the CLI says an OpenAI login is required"
#[rt::test]
async fn codex_is_unauthenticated_only_when_a_login_is_required() {
    let required = json!({ "account": null, "requiresOpenaiAuth": true });
    assert_eq!(codex_auth_status(Some(required)).await, ProviderAuthStatus::Unauthenticated);
    let not_required = json!({ "account": null, "requiresOpenaiAuth": false });
    let status = codex_auth_status(Some(not_required)).await;
    assert_eq!(status, ProviderAuthStatus::Unknown, "no account and no requirement is not a logged-out verdict");
}

/// "is `authenticated` for every account shape it recognises"
#[rt::test]
async fn codex_is_authenticated_for_every_account_shape() {
    for account in [json!({ "type": "chatgpt", "planType": "pro", "email": "a@b.c" }), json!({ "type": "apiKey" })] {
        let answer = json!({ "account": account, "requiresOpenaiAuth": false });
        assert_eq!(codex_auth_status(Some(answer)).await, ProviderAuthStatus::Authenticated, "{account}");
    }
}

// opencode: no connected provider is an ambiguity, not a verdict

/// "is `unknown` with nothing connected — there is no `opencode auth list` to ask"
#[test]
fn opencode_is_unknown_with_nothing_connected() {
    let mut inventory = OpenCodeInventory::default();
    inventory.providers.default = Some(Default::default());
    let snapshot = build_snapshot(BuildSnapshotInput::new("1.18.31", CHECKED_AT, &inventory));
    assert_eq!(snapshot.auth.status, ProviderAuthStatus::Unknown);
}
