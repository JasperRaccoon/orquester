//! `contract.ts` has no test of its own. In TS `defineTool` is the identity; here it erases a tool's argument struct, so this
//! holds that nothing of the tool is lost or swapped on the way, and that odd arguments fail one call only.
use super::*;
use orq_api_5::api_pkg::HtmlRenderReference;
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRequestOptions, DaemonResponse, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest,
    UploadAttachmentMeta, UploadAttachmentResponse,
};
use rt::abort::AbortController;
use rt::events::Subscription;
use rt::json::stringify;
use rt::stream::Readable;
use serde_json::json;
use zod::z;

struct NoApi;

#[async_trait(?Send)]
impl DaemonApi for NoApi {
    async fn request(&self, _: DaemonMethod, _: &str, _: DaemonRequestOptions) -> Result<DaemonResponse> {
        Err(rt::Error::new("unused"))
    }
    async fn upload_attachment(&self, _: &str, _: UploadAttachmentMeta, _: Readable) -> Result<UploadAttachmentResponse> {
        Err(rt::Error::new("unused"))
    }
    fn subscribe(&self, _: DaemonEventListener) -> Subscription {
        Subscription::new(|| ())
    }
    async fn publish_html_render(&self, _: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Err(rt::Error::new("unused"))
    }
    async fn preview_html_render(&self, _: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Err(rt::Error::new("unused"))
    }
    fn fs_root(&self) -> String {
        String::new()
    }
    fn workspaces_dir(&self) -> String {
        String::new()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Args {
    path: String,
    #[serde(default)]
    dry_run: bool,
}

fn args(value: Value) -> ToolArgs {
    value.as_object().unwrap().clone()
}

fn tool() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "a_tool".into(),
        title: "A tool".into(),
        description: "Does it.".into(),
        input: z::shape([("path", z::string()), ("dryRun", z::boolean().default(false))]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Desktops,
        tier: PerCall::by(|args: &Args, _| if args.dry_run { Tier::Read } else { Tier::Admin }),
        annotations: DESTRUCTIVE,
        result_kind: ToolResultKind::Text,
    };
    define_tool(
        OrquesterTool::new(
            spec,
            |args: Args, ctx: ScopeContext| async move {
                Ok(ScopeClaim { projects: vec![args.path, ctx.now().to_string()], resolved: Some(Tier::Act.into()), ..ScopeClaim::default() })
            },
            |args: Args, ctx: CallContext| async move { ToolRunResult::json(&json!({ "path": args.path, "at": ctx.now(), "alias": ctx.legacy_alias })) },
        )
        .with_chat_note("chat")
        .with_external_note("external")
        .with_chat_only_input(&["path"])
        .with_external_only_input(&["dryRun"])
        .with_admin_family(AdminFamily::Desktops)
        .with_plan_safe()
        .with_spend_family(PerCall::by(|args: &Args, scope| scope.resolved.filter(|_| !args.dry_run).map(|_| SpendFamily::Devices)))
        .with_secret_result_keys(&["value"])
        .with_always_load()
        .with_approval(|args: Args, _| async move { Ok(ApprovalPreview { title: args.path, ..ApprovalPreview::default() }) }),
    )
}

fn context() -> ScopeContext {
    ScopeContext { api: Rc::new(NoApi), signal: AbortController::new().signal(), now: Rc::new(|| 7), caller: ToolCaller::External }
}

#[rt::test]
async fn a_defined_tool_keeps_every_declaration() {
    let tool = tool();
    assert_eq!((tool.name.as_str(), tool.title.as_str(), tool.description.as_str()), ("a_tool", "A tool", "Does it."));
    assert_eq!((tool.chat_note.as_deref(), tool.external_note.as_deref()), (Some("chat"), Some("external")));
    assert_eq!(tool.input.keys().collect::<Vec<_>>(), ["path", "dryRun"]);
    assert_eq!((tool.chat_only_input.as_slice(), tool.external_only_input.as_slice()), (&["path".to_owned()][..], &["dryRun".to_owned()][..]));
    assert_eq!((tool.audiences.as_slice(), tool.toolset), (&[Audience::External, Audience::Chat][..], ToolsetId::Desktops));
    assert_eq!((tool.annotations, tool.result_kind), (DESTRUCTIVE, ToolResultKind::Text));
    assert_eq!(tool.secret_result_keys, ["value"]);
    assert!(tool.plan_safe && tool.always_load);
    // A per-call tier has no fixed value: it is advertised as its widest.
    assert_eq!((tool.tier.fixed(), tool.admin_family.as_ref().unwrap().fixed()), (None, Some(&AdminFamily::Desktops)));
}

#[rt::test]
async fn a_defined_tools_functions_read_their_own_arguments() {
    let tool = tool();
    let call = args(json!({ "path": "/p", "dryRun": false }));
    let scope = tool.scope(call.clone(), context()).await.unwrap();
    assert_eq!(scope.projects, ["/p", "7"]);
    assert_eq!(tool.tier.resolve(&call, &scope).unwrap(), Tier::Admin);
    assert_eq!(tool.spend_family.resolve(&call, &scope).unwrap(), Some(SpendFamily::Devices));
    assert_eq!(tool.spend_family.resolve(&call, &ScopeClaim::default()).unwrap(), None);
    assert_eq!(tool.tier.resolve(&args(json!({ "path": "/p", "dryRun": true })), &scope).unwrap(), Tier::Read);
    assert_eq!(tool.approval(call.clone(), context()).unwrap().await.unwrap().title, "/p");
    let ctx = CallContext { legacy_alias: Some("old".into()), ..CallContext::new(context(), CallTurn::external()) };
    let ran = tool.run(call, ctx).await.unwrap();
    assert_eq!(stringify(ran.as_object().unwrap()), r#"{"path":"/p","at":7,"alias":"old"}"#);
}

/// Arguments a tool's own struct cannot read fail that call; they never panic.
#[rt::test]
async fn unreadable_arguments_reject_the_call() {
    let tool = tool();
    let odd = args(json!({ "path": 5 }));
    assert!(tool.tier.resolve(&odd, &ScopeClaim::default()).is_err());
    assert!(tool.scope(odd.clone(), context()).await.is_err());
    assert!(tool.approval(odd.clone(), context()).unwrap().await.is_err());
    assert!(tool.run(odd, CallContext::new(context(), CallTurn::external())).await.is_err());
    // An answer that is no object is an error, not a panic.
    assert!(ToolRunResult::json(&[1]).is_err());
}

/// The presets as `tools/list` sends them: hints a preset leaves out are absent, never null.
#[test]
fn annotation_presets_serialise_as_in_ts() {
    let presets = [
        (READ_ONLY, r#"{"readOnlyHint":true,"idempotentHint":true,"openWorldHint":false}"#),
        (MUTATING, r#"{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false}"#),
        (MUTATING_IDEMPOTENT, r#"{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true}"#),
        (DESTRUCTIVE, r#"{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true}"#),
        (closed_world(DESTRUCTIVE), r#"{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false}"#),
    ];
    for (preset, wire) in presets {
        assert_eq!(stringify(&preset), wire);
        assert_eq!(stringify(&SdkToolAnnotations::from(preset)), wire);
    }
}
