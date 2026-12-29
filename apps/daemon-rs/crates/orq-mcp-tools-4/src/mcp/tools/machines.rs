//! Port of apps/daemon/src/mcp/tools/machines.ts
//!
//! Catalog family `machines`: `list_machines`, the owner's tailnet and paired
//! machines this chat may use, and `wake_machine`, Wake-on-LAN for one of them. Chat-only, advertised only while at least one
//! machine is visible to agents (`session_tools/manifest.rs`).
//!
//! `wake_machine` follows the machine's visibility: a Free-use machine wakes without a card; an Ask-first one only after the owner
//! approves a `machines` spend card (every permission mode, never a grant, like `create_box`'s "Use your machine" card); a Hidden
//! one is unknown (the daemon answers 404 for it exactly as for an id that does not exist). The daemon enforces it too: its wake
//! route wakes only a Free-use machine for an agent (an Ask-first one is 403 `MACHINE_APPROVAL_REQUIRED`), and the approved wake
//! goes through `DaemonApi::machine_wake_approved`, which no HTTP route reaches. The daemon sends an agent's wake only through
//! machines that are not Hidden.
//!
//! The daemon decides what is visible: `GET machine_routes::list` with the chat's agent principal answers only machines that are not
//! Hidden, not the daemon's own host and not switched off for every use, with the SSH command this chat may use right now. Nothing
//! here filters or knows about Hidden machines.
//!
//! Everything goes through `DaemonApi`: this module uses types and pure contracts only.
use super::{chat_caller, object, own_chat_claim, unwrap};
use orq_api_5::api_pkg::{
    MACHINE_OS_LABELS, MachineResponse, MachineState, MachineSummary, MachineVisibility, MachinesResponse, SpendFamily, ToolsetId, WakeMachineResponse,
    machine_routes,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMachineCallOptions, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{expect_ok, tool_error};
use orq_mcp_catalog_1::mcp::catalog::approval_card::{caution, fields, row, titled_text};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, MUTATING, OrquesterTool, PerCall, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, Tier,
    ToolAnnotations, ToolArgs, ToolSpec, define_tool,
};
use orq_mcp_tools_1::mcp::tools::boxes::UNATTENDED_WARNING;
use rt::Result;
use rt::json::{self, Map, Value, set};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::z;

/// One machine as `list_machines` shows it.
fn machine_view(machine: &MachineSummary) -> Map<String, Value> {
    let mut view = object(json!({
        "machine_id": machine.id,
        "name": machine.name,
        "os": MACHINE_OS_LABELS.get(machine.os),
        "state": machine.state,
        "visibility": if machine.visibility == MachineVisibility::Free { "free use" } else { "ask first" },
        "capabilities": {
            "device_simulators": machine.capabilities.devices,
            "commands_and_ssh": machine.capabilities.commands,
            "agent_chats_and_projects": machine.capabilities.chats,
        },
    }));
    let block = json::non_empty(machine.create_box_block.as_deref());
    set(&mut view, "can_create_box", block.is_none());
    if let Some(block) = block {
        set(&mut view, "create_box_block", block);
    }
    if let (Some(alias), Some(command)) = (json::non_empty(machine.ssh_alias.as_deref()), json::non_empty(machine.ssh_command.as_deref())) {
        set(&mut view, "ssh_alias", alias);
        set(&mut view, "ssh_command", command);
    }
    set(&mut view, "can_wake", machine.wake.can_wake);
    view
}

async fn run_list(_args: ToolArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "list_machines")?;
    let res: MachinesResponse = expect_ok(ctx.api.request(DaemonMethod::Get, machine_routes::LIST, DaemonRequestOptions::default()).await?)?;
    let machines: Vec<Map<String, Value>> = res.machines.iter().map(machine_view).collect();
    let mut result = object(json!({ "machines": machines }));
    if machines.is_empty() {
        set(&mut result, "note", "None of the owner's machines is available to agents right now.");
    }
    Ok(result)
}

fn list_machines() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_machines".into(),
        title: "List the owner's machines".into(),
        description: "The owner's own machines you may use: name, OS, state (ready, offline, asleep, not-paired, pairing), visibility, capabilities, can_create_box (whether create_box with provider \"byo\" can take it now; if not, create_box_block says why it is not), ssh_command (when present, run it from bash as it is) and can_wake (wake_machine turns it on). \"ask first\": using it needs the owner's approval card (create_box); \"free use\": no card.".into(),
        input: Default::default(),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Machines,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
    };
    let scope = async |_args: ToolArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::Metadata, false));
    define_tool(OrquesterTool::new(spec, scope, run_list))
}

/// The machine as this chat may see it; fails with the daemon's refusal (`MACHINE_NOT_FOUND` for an unknown or Hidden one).
async fn visible_machine(api: &dyn DaemonApi, machine_id: &str) -> Result<MachineSummary> {
    let res = api.request(DaemonMethod::Get, &machine_routes::machine(machine_id), DaemonRequestOptions::default()).await?;
    Ok(expect_ok::<MachineResponse>(res)?.machine)
}

/// The "Wake <machine>" card of an Ask-first machine.
fn wake_card(machine: &MachineSummary, unattended: bool) -> ApprovalPreview {
    let name = &machine.name;
    let rows = vec![row("Machine", name), row("OS", MACHINE_OS_LABELS.get(machine.os)), row("State", machine.state.as_str())];
    let what = format!("Another of your machines on {name}'s network sends it a Wake-on-LAN packet, so it turns on. Approving lets the agent wake it this once; using it afterwards follows its settings in Settings → Machines.");
    let mut sections = vec![fields("Your machine", rows), titled_text("What happens", what)];
    if unattended {
        sections.push(caution(UNATTENDED_WARNING));
    }
    ApprovalPreview {
        title: format!("Wake {name}"),
        scope_label: "Your own machine".into(),
        sections,
        pins: Some([("machineId".to_owned(), machine.id.clone())].into()),
        ungrantable: Some(true),
        ..Default::default()
    }
}

#[derive(Deserialize)]
struct WakeArgs {
    machine_id: String,
}

async fn approve_wake(args: WakeArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let caller = chat_caller(&ctx.caller, "wake_machine")?;
    let machine = visible_machine(&*ctx.api, &args.machine_id).await?;
    Ok(wake_card(&machine, caller.workflow_owned || caller.exchange.is_some()))
}

async fn run_wake(args: WakeArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "wake_machine")?;
    let api = &*ctx.api;
    let machine = visible_machine(api, &args.machine_id).await?;
    let (id, name) = (&machine.id, &machine.name);
    let pins = ctx.approval.as_ref().and_then(|approval| approval.pins.as_ref());
    let approved = pins.and_then(|pins| pins.get("machineId")) == Some(id);
    // Fail closed: without the approved card only a machine that is Free use now.
    if !approved && machine.visibility != MachineVisibility::Free {
        return Err(tool_error("PERMISSION_DENIED", format!("Waking {name} needs the owner's approval on its card.")));
    }
    if machine.state == MachineState::Ready {
        return Ok(object(json!({ "machine_id": id, "sent": false, "note": format!("{name} is awake already (state ready).") })));
    }
    let result: WakeMachineResponse = if approved {
        // After the card: the daemon-internal wake (the route wakes only Free-use machines for an agent).
        let Some(wake) = api.optional().machine_wake_approved else {
            return Err(tool_error("MACHINES_UNAVAILABLE", "Waking machines is not available here."));
        };
        unwrap(wake(id.clone(), DaemonMachineCallOptions::default()).await?)?
    } else {
        expect_ok(api.request(DaemonMethod::Post, &machine_routes::wake(id), DaemonRequestOptions::default()).await?)?
    };
    if !result.sent {
        let problem = result.problem.as_ref();
        let message = problem.map_or("Nothing could send the wake packet.", |problem| &problem.message);
        let mut refused = object(json!({ "machine_id": id, "sent": false, "problem": message }));
        if let Some(fix) = json::non_empty(problem.and_then(|problem| problem.fix.as_deref())) {
            set(&mut refused, "fix", fix);
        }
        return Ok(refused);
    }
    // The sender is named only when this chat may see it.
    let listed = api.request(DaemonMethod::Get, machine_routes::LIST, DaemonRequestOptions::default()).await?;
    let machines = if listed.status < 400 { json::from_value::<MachinesResponse>(listed.body)?.machines } else { vec![] };
    let mut sent = object(json!({ "machine_id": id, "sent": true }));
    if let Some(sender) = machines.iter().find(|entry| Some(&entry.id) == result.via.as_ref()) {
        set(&mut sent, "sent_via", &sender.name);
    }
    let note = format!("The wake packet was sent. {name} takes a minute or two to come back; list_machines shows state ready once it has.");
    set(&mut sent, "note", note);
    Ok(sent)
}

fn wake_machine() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "wake_machine".into(),
        title: "Wake one of the owner's machines".into(),
        description: "Turn on an asleep machine from list_machines (can_wake: true) with Wake-on-LAN, sent by another of the owner's machines on its network. \"free use\": no card; \"ask first\": the owner approves a card first. It takes a minute or two to come back: list_machines shows state ready once it has.".into(),
        input: z::shape([("machine_id", z::string().trim().min(1).max(200).describe("machine_id from list_machines."))]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Machines,
        tier: Tier::Act.into(),
        annotations: ToolAnnotations { open_world_hint: Some(true), ..MUTATING },
    };
    let scope = async |args: WakeArgs, ctx: ScopeContext| {
        let claim = own_chat_claim(&ctx, ScopeReads::Metadata, true);
        if ctx.caller.thread().is_none() {
            return Ok(claim);
        }
        Ok(match visible_machine(&*ctx.api, &args.machine_id).await {
            Ok(machine) if machine.visibility == MachineVisibility::Free => ScopeClaim { resolved: Some(Tier::Act.into()), ..claim },
            // Not Free use; or unknown, Hidden or unreadable: a card is planned, and `approval` names the refusal (fail closed).
            _ => claim,
        })
    };
    // A card unless `scope` found a Free-use machine.
    let spend_family = PerCall::by(|_args: &WakeArgs, scope: &ScopeClaim| match &scope.resolved {
        Some(resolved) if resolved.spend_family.is_none() => None,
        _ => Some(SpendFamily::Machines),
    });
    define_tool(OrquesterTool::new(spec, scope, run_wake).with_spend_family(spend_family).with_approval(approve_wake))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_machines(), wake_machine()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn machines_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
