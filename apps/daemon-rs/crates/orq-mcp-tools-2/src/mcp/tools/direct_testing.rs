//! Runs this crate's tools directly: scope, tier, card, run. The TS tests of these modules go through the executor and are ported in
//! orq-mcp-7 and orq-root-7.
use orq_api_5::api_pkg::{AgentRuntimeMode, ApprovalPreviewSection};
use orq_contracts_1::mcp::daemon_api_contract::DaemonResponse;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, CallApproval, CallApprovalOutcome, CallContext, CallTurn, ScopeClaim, ScopeContext, ThreadCaller, Tier, ToolCaller,
};
use rt::abort::AbortController;
use rt::testing::{TempDir, temp_dir};
use rt::{Result, json};
use serde_json::Value;
use std::rc::Rc;
use zod::z;

pub(super) struct Rig {
    pub api: Rc<FakeDaemonApi>,
    pub root: String,
    _dir: TempDir,
}

/// What one call did.
#[derive(Debug)]
pub(super) struct Called {
    pub scope: ScopeClaim,
    pub tier: Tier,
    pub card: Option<ApprovalPreview>,
    /// The structured result, or the content blocks of a text one.
    pub result: Value,
}

pub(super) fn reply(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}

impl Rig {
    /// A workspaces root holding `projects` ("ws/project").
    pub fn new(projects: &[&str]) -> Self {
        let dir = temp_dir("orq-mcp-tools-2-");
        let root = std::fs::canonicalize(dir.path()).unwrap().to_str().unwrap().to_owned();
        for project in projects {
            std::fs::create_dir_all(format!("{root}/{project}")).unwrap();
        }
        let api = FakeDaemonApi::new();
        api.set_roots(&root);
        Self { api, root, _dir: dir }
    }

    /// A chat of `project`.
    pub fn chat(&self, project: &str) -> ThreadCaller {
        let path = format!("{}/{project}", self.root);
        ThreadCaller {
            thread_id: "me".into(),
            title: "Game".into(),
            project_path: path.clone(),
            workspace: project.split('/').next().unwrap().into(),
            cwd: path,
            box_paths: None,
            project_box_id: None,
            agent_id: json::from_value("claude".into()).unwrap(),
            call_id: "c1".into(),
            runtime_mode: AgentRuntimeMode::FullAccess,
            planning: false,
            workflow_owned: false,
            exchange: None,
            delivered: None,
        }
    }

    pub async fn call(&self, tool: &AnyOrquesterTool, args: Value, caller: ToolCaller) -> Result<Called> {
        self.call_after(tool, args, caller, || {}).await
    }

    /// `while_card` runs between the card and the run it approves.
    pub async fn call_after(&self, tool: &AnyOrquesterTool, args: Value, caller: ToolCaller, while_card: impl FnOnce()) -> Result<Called> {
        let Value::Object(args) = z::object(tool.input.clone()).parse(&args).expect("arguments") else { unreachable!() };
        let base = ScopeContext { api: self.api.clone(), signal: AbortController::new().signal(), now: Rc::new(|| 0), caller };
        let scope = tool.scope(args.clone(), base.clone()).await?;
        let tier = tool.tier.resolve(&args, &scope)?;
        let card = match tool.approval(args.clone(), base.clone()) {
            Some(card) if tier == Tier::Admin && !base.caller.is_external() => Some(card.await?),
            _ => None,
        };
        while_card();
        let mut ctx = CallContext::new(base, CallTurn::external());
        ctx.scope = Some(scope.clone());
        ctx.approval = card.as_ref().map(|card| CallApproval { pins: card.pins.clone(), ..CallApproval::new(CallApprovalOutcome::Approved) });
        let result = tool.run(args, ctx).await?;
        let object = result.as_object().or_else(|| result.as_result()?.structured_content.as_ref()).cloned();
        let result = object.map_or_else(|| json::to_value(&result.as_result().unwrap().content), Value::Object);
        Ok(Called { scope, tier, card, result })
    }

    pub async fn refused(&self, tool: &AnyOrquesterTool, args: Value, caller: ToolCaller) -> (String, String) {
        let error = self.call(tool, args, caller).await.expect_err("the call succeeded");
        (error.code().unwrap_or_default().to_owned(), error.message().to_owned())
    }
}

pub(super) fn tool(family: Rc<[AnyOrquesterTool]>, name: &str) -> AnyOrquesterTool {
    family.iter().find(|tool| tool.name == name).unwrap().clone()
}

/// The card's section titled `title`, as JSON.
pub(super) fn section(sections: &[ApprovalPreviewSection], title: &str) -> Value {
    let sections = sections.iter().map(json::to_value);
    sections.into_iter().find(|section| json::get_str(section, &["title"]) == Some(title)).unwrap_or_else(|| panic!("no section {title}"))
}
