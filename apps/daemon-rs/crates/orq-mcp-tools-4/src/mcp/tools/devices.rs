//! Port of apps/daemon/src/mcp/tools/devices.ts
//!
//! Catalog family `devices` (devices spec §9): iOS simulators and Android emulators an agent chat leases and drives —
//! `list_devices`, `open_device`, `device_action`, `device_install`, `device_forward_port`, `close_device`. Chat-only (like the box
//! tools); the daemon advertises them only while the "Device simulators" plugin is on, agents may use devices and a platform is
//! enabled.
//!
//! - **Hosts.** `list_devices` lists the hosts this chat may use (a Hidden machine, or one with "Device simulators" off, is never
//!   mentioned); `open_device.host` names one of them, else placement picks (the owner's machines before rented ones).
//!
//! - **Leases.** A chat holds up to 3 devices, each exclusively; the daemon resolves the `device` handle (its key
//!   `<hostId>/<deviceId>`, or the lease id) among the calling chat's own leases only.
//! - **Control.** The user watches in the Device panel and may take over: input actions then fail `DEVICE_CONTROLLED_BY_USER`;
//!   read-only ones (snapshot, screenshot, logs, wait) still run.
//! - **Spend.** `open_device` raises a `devices` spend card only when it must rent a device host the owner's standing approval does
//!   not cover (its `scope` asks the daemon's pool for the plan; the card shows the host's $/h and the pool's caps, and pins what
//!   it rents: one card per host).
//! - **Port forwards.** Metro (8081) is forwarded by itself when the project runs it on another machine than the device;
//!   `device_forward_port` adds, lists and removes others.
//! - **Results** carry a `deviceRef` (`{device, leaseId?, screenshotId?, name?, action?, summary?}`) kept through slimming, so the
//!   chat row shows the device, its words ("Tapped “Search”") and a screenshot thumbnail after a reload, without the image in the
//!   transcript.
//!
//! Everything goes through `DaemonApi` (D-1): this module uses types and pure contracts only.
use super::{caution, chat_caller, fields, object, own_chat_claim, row, set, spread, tool_error, unwrap};
use orq_api_5::api_pkg::{
    DEVICE_ACTION_KINDS, DEVICE_DIRECTIONS, DEVICE_LOGS_MAX_SECONDS, DEVICE_METRO_PORT, DEVICE_PRESS_KEYS, DEVICE_PROFILES, DEVICE_TEXT_MAX_CHARS,
    DEVICE_WAIT_MAX_MS, DeviceActionInput, DeviceActionKind, DeviceAppearance, DeviceCapacity, DeviceController, DeviceDirection, DeviceHostKind,
    DeviceHostSummary, DeviceLeaseSummary, DeviceOrientation, DevicePermissionGrant, DevicePlatform, DevicePoint, DevicePortForward, DevicePressKey,
    DeviceReadinessState, DeviceToolReference, SpendFamily, ToolsetId, is_read_only_device_action,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    DeviceCallOptions, DeviceToolCloseInput, DeviceToolForwardAction, DeviceToolForwardInput, DeviceToolInstallInput, DeviceToolList, DeviceToolOpenInput,
};
use orq_mcp_2::mcp::addressing::caller_host_path;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, DESTRUCTIVE, OrquesterTool, PerCall, ScopeClaim, ScopeContext, ScopeReads, ScopeResolution,
    ThreadCaller, Tier, ToolAnnotations, ToolArgs, ToolResultKind, ToolRunResult, ToolSpec, define_tool,
};
use orq_session_tools_1::session_tools::results::{SessionToolImage, image_result};
use rt::json::{self, Map, Value};
use rt::{Result, num, str16};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::{Schema, z};

const DISABLED: &str = "Device simulators are not available right now. Ask the owner to turn the plugin on in Settings → Plugins.";
/// `read_device_tool_reference`'s caps on the row's words (longer ones would be dropped, not cut).
const REF_NAME_MAX: usize = 120;
const REF_SUMMARY_MAX: usize = 200;
const GB: f64 = 1_073_741_824.0;

/// The method, or a refusal when this transport has no device backend.
fn method<F>(method: Option<F>) -> Result<F> {
    method.ok_or_else(|| tool_error("DEVICES_DISABLED", DISABLED))
}

/// The call's signal alone.
fn with_signal(ctx: &ScopeContext) -> DeviceCallOptions {
    DeviceCallOptions { signal: Some(ctx.signal.clone()), ..Default::default() }
}

/// The handle results name a lease by.
fn handle(lease: &DeviceLeaseSummary) -> &str {
    lease.key.as_ref().unwrap_or(&lease.id)
}

/// How a lease reads in results.
fn lease_view(lease: &DeviceLeaseSummary) -> Map<String, Value> {
    let mut view = object(json!({
        "device": handle(lease),
        "lease_id": lease.id,
        "platform": lease.platform,
        "name": lease.name,
        "os": lease.os_version,
        "state": lease.state,
        "controller": lease.controller,
    }));
    if let Some(screen) = &lease.screen {
        set(&mut view, "screen", json!({ "width": screen.width, "height": screen.height }));
    }
    if let Some(progress) = &lease.progress {
        set(&mut view, "starting", &progress.label);
    }
    if let Some(error) = json::non_empty(lease.error.as_deref()) {
        set(&mut view, "error", error);
    }
    view
}

/// One line of at most `max` characters: control characters and line breaks become spaces.
fn ref_text(text: &str, max: usize) -> Option<String> {
    let line = rt::re!(r"[\u0000-\u001f\u007f\u2028\u2029\s]+", "g").replace(text, " ");
    let line = json::non_empty(Some(str16::trim(&line)))?;
    if line.chars().count() <= max {
        return Some(line.to_owned());
    }
    Some(format!("{}…", line.chars().take(max - 1).collect::<String>()))
}

/// The result's `deviceRef` (kept through slimming): the device, its lease, a kept screenshot, and the words a reloaded chat row reads
/// ("Opened Pixel 9", "Tapped “Search”"): the device's name, and for `device_action` the action and its action-log summary.
fn device_ref(lease: &DeviceLeaseSummary, screenshot_id: Option<&str>, action: Option<(DeviceActionKind, &str)>) -> DeviceToolReference {
    DeviceToolReference {
        device: handle(lease).to_owned(),
        lease_id: Some(lease.id.clone()),
        screenshot_id: json::non_empty(screenshot_id).map(str::to_owned),
        name: ref_text(&lease.name, REF_NAME_MAX),
        action: action.map(|(action, _)| action),
        summary: action.and_then(|(_, summary)| ref_text(summary, REF_SUMMARY_MAX)),
    }
}

/// Sent back with every opened device (≤ 6 lines): the rest of the guidance the instruction line leaves out, per platform (devices
/// spikes: iOS needs an app session before a snapshot, and its first call warms agent-device's runner; `open` re-issues refs).
fn device_quick_start(platform: DevicePlatform, research: bool) -> String {
    let ios = platform == DevicePlatform::Ios;
    [
        if ios {
            r#"Open the app first ({action:"open_app",app:"<bundle id>"}; Settings is com.apple.Preferences), then {action:"snapshot"}: the screen as @eN refs. The first iOS call may take ~30 s."#
        } else {
            r#"{action:"snapshot"} first: the screen as an accessibility tree with @eN refs."#
        },
        r#"Prefer refs to x/y points: {action:"tap",ref:"@e3"}, {action:"fill",ref:"@e5",text:"…"}. Input returns the diff with current refs; after open_app, open_url or rotate, snapshot again (refs expire)."#,
        r#"{action:"screenshot"} returns an image; {action:"logs",seconds:10} recent logs; {action:"wait",text:"…"} for slow screens."#,
        if research {
            "device_install {path} takes an .ipa built for a real device in this project and answers its bundle id; press home for the home screen."
        } else if ios {
            "device_install {path} takes a simulator .app (or .ipa) in this project and answers its bundle id; press home for the home screen."
        } else {
            "device_install {path} takes an .apk in this project and answers its package; press back/home to navigate."
        },
        "The user watches the Device panel and may take control: input then fails DEVICE_CONTROLLED_BY_USER (reads still work); wait, or ask them to give it back.",
        "close_device when done.",
    ]
    .join("\n")
}

/// These tools' hints; all state whether they are read-only and idempotent, none is destructive.
const fn hints(idempotent: bool, open_world: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: Some(false),
        destructive_hint: Some(false),
        idempotent_hint: Some(idempotent),
        open_world_hint: Some(open_world),
    }
}

// list_devices

/// "24 CPUs, 61 GB free memory, 410 GB free disk, KVM": what a host's capacity was measured from.
fn capacity_basis(capacity: &DeviceCapacity) -> Option<String> {
    let basis = capacity.basis.as_ref()?;
    let gb = |bytes: i64| num::round_i64(bytes as f64 / GB);
    let mut parts = vec![format!("{} CPUs", basis.cpus), format!("{} GB free memory", gb(basis.free_mem_bytes))];
    if let Some(bytes) = basis.free_disk_bytes {
        parts.push(format!("{} GB free disk", gb(bytes)));
    }
    if let Some(accel) = &basis.accel {
        parts.push(accel.as_str().to_uppercase());
    }
    Some(parts.join(", "))
}

/// Who a host belongs to, as agents read it.
fn host_owner(host: &DeviceHostSummary) -> &'static str {
    match host.kind {
        DeviceHostKind::Local => "this host",
        DeviceHostKind::Byo => "own machine",
        _ => "rented",
    }
}

fn host_view(host: &DeviceHostSummary) -> Map<String, Value> {
    let mut view = object(json!({ "id": host.id, "machine": host.label }));
    if let Some(machine_id) = json::non_empty(host.machine_id.as_deref()) {
        set(&mut view, "machine_id", machine_id);
    }
    set(&mut view, "owner", host_owner(host));
    set(&mut view, "platforms", &host.platforms);
    set(&mut view, "status", &host.status);
    if let Some(detail) = json::non_empty(host.status_detail.as_deref()) {
        set(&mut view, "detail", detail);
    }
    set(&mut view, "capacity", format!("{}/{}", host.capacity.used, host.capacity.total));
    if let Some(basis) = capacity_basis(&host.capacity) {
        set(&mut view, "capacity_from", basis);
    }
    if host.research == Some(true) {
        set(&mut view, "research", true);
        if let Some(notice) = json::non_empty(host.notice.as_deref()) {
            set(&mut view, "notice", notice);
        }
    }
    if !host.readiness.ready {
        let missing = host.readiness.checks.iter().filter(|check| check.state != DeviceReadinessState::Ok).map(|check| &check.label);
        set(&mut view, "missing", missing.collect::<Vec<_>>());
    }
    if let Some(problems) = host.problems.as_ref().filter(|problems| !problems.is_empty()) {
        let problems = problems.iter().map(|problem| {
            let mut view = object(json!({ "problem": problem.message }));
            if let Some(fix) = json::non_empty(problem.fix.as_deref()) {
                set(&mut view, "fix", fix);
            }
            view
        });
        set(&mut view, "problems", problems.collect::<Vec<_>>());
    }
    view
}

fn list_view(list: &DeviceToolList) -> Map<String, Value> {
    let platforms = list.platforms.iter().map(|entry| {
        let mut view = object(json!({ "platform": entry.platform, "enabled": entry.enabled, "ready": entry.ready }));
        if let Some(detail) = json::non_empty(entry.detail.as_deref()) {
            set(&mut view, "detail", detail);
        }
        view
    });
    let profiles = list.profiles.iter().map(|profile| {
        json!({ "id": profile.id, "platform": profile.platform, "name": profile.label, "form": profile.form_factor, "os": profile.os })
    });
    let busy = list.busy.iter().map(|entry| {
        let mut view = object(json!({ "device": entry.key, "platform": entry.platform, "name": entry.name }));
        if let Some(chat) = json::non_empty(entry.chat.as_deref()) {
            set(&mut view, "chat", chat);
        }
        view
    });
    object(json!({
        "platforms": platforms.collect::<Vec<_>>(),
        "hosts": list.hosts.iter().map(host_view).collect::<Vec<_>>(),
        "profiles": profiles.collect::<Vec<_>>(),
        "my_devices": list.mine.iter().map(lease_view).collect::<Vec<_>>(),
        "busy": busy.collect::<Vec<_>>(),
    }))
}

async fn run_list(_args: ToolArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "list_devices")?;
    let devices_list = method(ctx.api.optional().devices_list)?;
    Ok(list_view(&unwrap(devices_list(DeviceCallOptions::default()).await?)?))
}

fn list_devices() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_devices".into(),
        title: "List devices".into(),
        description: "The device platforms (iOS, Android) and whether each is ready, the hosts you may run devices on (id, machine name, whether it is this host, one of the owner's machines or rented, platforms, status, capacity and what it was measured from, what is missing, environment problems with their fixes; a research host says so, with a notice, and opens only by name), the device profiles you can open, this chat's devices (`device` handles for the other device tools) and devices other chats hold (busy).".into(),
        input: Default::default(),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Devices,
        tier: Tier::Read.into(),
        annotations: ToolAnnotations {
            read_only_hint: Some(true),
            idempotent_hint: Some(true),
            open_world_hint: Some(false),
            ..Default::default()
        },
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: ToolArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::Metadata, false));
    define_tool(OrquesterTool::new(spec, scope, run_list).with_chat_note("Call it before open_device, and to check on a device that was still starting."))
}

// open_device

fn app_id() -> Schema {
    z::string().trim().regex(rt::re!(r"^[A-Za-z0-9_][A-Za-z0-9._-]{0,254}$")).message("a bundle id or package name")
}

fn money(usd: f64) -> String {
    format!("${}", num::to_fixed(usd, if usd < 1.0 { 3 } else { 2 }))
}

#[derive(Deserialize)]
struct OpenArgs {
    platform: DevicePlatform,
    profile: Option<String>,
    host: Option<String>,
    app: Option<String>,
    fresh: Option<bool>,
}

async fn open_scope(args: OpenArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    let claim = own_chat_claim(&ctx, ScopeReads::None, true);
    // A named research host is the owner's own machine: nothing to rent.
    let Some(plan_open) = ctx.api.optional().devices_plan_open.filter(|_| ctx.caller.thread().is_some() && args.host.is_none()) else {
        return Ok(claim);
    };
    let plan = plan_open(args.platform, with_signal(&ctx)).await?;
    if !plan.is_ok_and(|plan| plan.rental.is_some_and(|rental| rental.needs_approval)) {
        return Ok(claim);
    }
    Ok(ScopeClaim { resolved: Some(ScopeResolution { spend_family: Some(SpendFamily::Devices), ..Tier::Act.into() }), ..claim })
}

async fn approve_open(args: OpenArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    chat_caller(&ctx.caller, "open_device")?;
    let plan_open = method(ctx.api.optional().devices_plan_open)?;
    let plan = unwrap(plan_open(args.platform, with_signal(&ctx)).await?)?;
    let Some(rental) = plan.rental else {
        return Err(tool_error("PREVIEW_STALE", "No host needs renting any more: call open_device again."));
    };
    let ios = args.platform == DevicePlatform::Ios;
    let worst = rental.hourly_usd.map(|usd| usd * rental.lifetime_minutes as f64 / 60.0);
    let price = rental.hourly_usd.map_or_else(|| "unknown".to_owned(), |usd| format!("{}/h", money(usd)));
    let mut sections = vec![fields(
        "The host",
        vec![
            row("Host", format!("{} — {}", rental.provider_label, rental.size_label)),
            row("For", format!("{} devices, shared by every chat", if ios { "iPhone & iPad" } else { "Android" })),
            row("Estimated price", price),
            row("Time limit", format!("{} h", num::round_i64(rental.lifetime_minutes as f64 / 60.0))),
            row("Worst case", worst.map_or_else(|| "unknown".to_owned(), money)),
        ],
    )];
    if let Some(caps) = &rental.caps {
        let month = format!("{} spent or committed, of {} without asking", money(caps.month_spent_usd), money(caps.monthly_cap_usd));
        sections.push(fields(
            "Device pool caps",
            vec![
                row("Rented hosts", format!("{} of {}", caps.hosts, caps.max_hosts)),
                row("Pool price", format!("{}/h of {}/h", money(caps.hourly_usd), money(caps.max_hourly_usd))),
                row("This month", month),
            ],
        ));
    }
    sections.push(caution(format!("{} bills your account until the host is destroyed: when no device has used it for a while, at its time limit, or from Settings → Devices.", rental.provider_label)));
    Ok(ApprovalPreview {
        title: format!("Rent a {} host for a device", if ios { "Mac" } else { "device" }),
        scope_label: format!("Billed to your {} account", rental.provider_label),
        sections,
        pins: Some([("provider".to_owned(), rental.provider), ("size".to_owned(), rental.size)].into()),
        ungrantable: Some(true),
        ..Default::default()
    })
}

async fn run_open(args: OpenArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "open_device")?;
    let open = method(ctx.api.optional().device_open)?;
    let pins = ctx.approval.as_ref().and_then(|approval| approval.pins.as_ref());
    let input = DeviceToolOpenInput {
        platform: args.platform,
        profile: args.profile,
        host_id: args.host,
        app: args.app,
        fresh: args.fresh,
        // The card pinned the rental the owner approved.
        rental_approved: Some(pins.is_some_and(|pins| pins.contains_key("provider"))),
    };
    let opened = unwrap(open(input, with_signal(&ctx)).await?)?;
    let mut result = lease_view(&opened.lease);
    set(&mut result, "ready", opened.ready);
    if let Some(progress) = json::non_empty(opened.progress.as_deref()) {
        set(&mut result, "progress", progress);
        set(&mut result, "note", "Still starting: check it with list_devices.");
    }
    if let Some(note) = json::non_empty(opened.note.as_deref()) {
        set(&mut result, "note", note);
    }
    if let Some(notice) = json::non_empty(opened.notice.as_deref()) {
        set(&mut result, "notice", notice);
    }
    if opened.ready {
        set(&mut result, "quick_start", device_quick_start(opened.lease.platform, opened.notice.is_some()));
    }
    set(&mut result, "deviceRef", device_ref(&opened.lease, None, None));
    Ok(result)
}

fn open_device() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "open_device".into(),
        title: "Open a device".into(),
        description: "Lease an iOS simulator or Android emulator for this chat and wait until it has booted (Android: seconds; iOS may first rent a Mac host: minutes, and if the owner has not pre-approved renting, their approval on a card). Without `host` it goes to a free host: the owner's own machines before rented ones. Returns the device handle, name, OS, screen size and a quick start. If it is still starting after 9 minutes it answers state starting: check with list_devices. A chat holds up to 3 devices; each is yours alone until close_device or the chat closes. When the device runs on another machine than this chat's project and the project runs Metro (8081), Metro is forwarded to the device by itself.".into(),
        input: z::shape([
            ("platform", z::enum_(["ios", "android"])),
            (
                "profile",
                z::enum_(DEVICE_PROFILES.iter().map(|profile| profile.id.as_str())).optional().describe("An enabled profile id from list_devices; default: iPhone 17 Pro / Pixel 9 when enabled, else the platform's first enabled profile."),
            ),
            (
                "host",
                z::string()
                    .trim()
                    .regex(rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,255}$"))
                    .message("a host id")
                    .optional()
                    .describe("A host id from list_devices to run it there (a machine the user named); default: placement picks. A research host only when asked: pass on its notice."),
            ),
            ("app", app_id().optional().describe("Launch this installed app once booted.")),
            ("fresh", z::boolean().optional().describe("A clean device, never a reused one.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Devices,
        tier: Tier::Act.into(),
        annotations: hints(false, true),
        result_kind: ToolResultKind::Json,
    };
    // Only a call that must rent a host the owner did not pre-approve spends (looked up by `scope`).
    let spend_family = PerCall::by(|_args: &OpenArgs, scope: &ScopeClaim| scope.resolved.as_ref().and_then(|resolved| resolved.spend_family));
    define_tool(
        OrquesterTool::new(spec, open_scope, run_open)
            .with_chat_note("The device appears in the user's Device panel at once.")
            .with_spend_family(spend_family)
            .with_approval(approve_open),
    )
}

// device_action

fn device_handle() -> Schema {
    z::string().trim().min(1).max(300).optional().describe("A device from open_device or list_devices; default: this chat's only device.")
}

/// A factory: one instance in two fields is listed as a "$ref" (see `catalog/registry_test.rs`).
fn point() -> Schema {
    z::object([("x", z::number().min(0).max(10_000)), ("y", z::number().min(0).max(10_000))]).strict()
}

#[derive(Deserialize)]
struct ActionArgs {
    device: Option<String>,
    action: DeviceActionKind,
    r#ref: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    text: Option<String>,
    key: Option<DevicePressKey>,
    direction: Option<DeviceDirection>,
    from: Option<DevicePoint>,
    to: Option<DevicePoint>,
    app: Option<String>,
    url: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    seconds: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    duration_ms: Option<i64>,
    orientation: Option<DeviceOrientation>,
    appearance: Option<DeviceAppearance>,
    lat: Option<f64>,
    lon: Option<f64>,
    permission: Option<String>,
    grant: Option<DevicePermissionGrant>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    timeout_ms: Option<i64>,
}

/// The tool's arguments as the daemon's action input.
fn action_input(args: ActionArgs) -> DeviceActionInput {
    DeviceActionInput {
        action: args.action,
        ref_: args.r#ref.map(|r#ref| if r#ref.starts_with('@') { r#ref } else { format!("@{ref}") }),
        x: args.x,
        y: args.y,
        text: args.text,
        key: args.key,
        direction: args.direction,
        from: args.from,
        to: args.to,
        app: args.app,
        url: args.url,
        seconds: args.seconds,
        duration_ms: args.duration_ms,
        orientation: args.orientation,
        appearance: args.appearance,
        lat: args.lat,
        lon: args.lon,
        permission: args.permission,
        grant: args.grant,
        timeout_ms: args.timeout_ms,
    }
}

async fn run_action(mut args: ActionArgs, ctx: CallContext) -> Result<ToolRunResult> {
    chat_caller(&ctx.caller, "device_action")?;
    let act = method(ctx.api.optional().device_action)?;
    let (device, action) = (args.device.take(), args.action);
    let result = unwrap(act(device, action_input(args), with_signal(&ctx)).await?)?;
    let summary = &result.entry.summary;
    let mut value = object(json!({ "device": handle(&result.lease), "action": action, "summary": summary }));
    if let Some(text) = &result.text {
        set(&mut value, "result", text);
    }
    spread(&mut value, result.details.unwrap_or_default());
    if let Some(image) = &result.image {
        set(&mut value, "screenshot", json!({ "width": image.width, "height": image.height, "mime_type": image.mime_type }));
    }
    if result.lease.controller == DeviceController::User {
        set(&mut value, "note", "The user has control now: input waits until they give it back.");
    }
    set(&mut value, "deviceRef", device_ref(&result.lease, result.screenshot_id.as_deref(), Some((action, summary))));
    let Some(image) = result.image else { return Ok(value.into()) };
    let mime_type = json::from_value(json::to_value(&image.mime_type))?;
    Ok(image_result(SessionToolImage { data: image.base64, mime_type }, Some(value)).into())
}

fn device_action() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "device_action".into(),
        title: "Use a device".into(),
        description: "Drive one of this chat's devices. snapshot: the screen as an accessibility tree with @eN refs (prefer refs to coordinates). tap/long_press (ref or x,y), fill (ref, text), type (text), press (key), swipe (direction or from/to), scroll (direction), open_app/close_app (app), open_url (url), screenshot (an image), logs (seconds), rotate (orientation), appearance, location (lat, lon), permissions (app, permission, grant), wait (text or ref, timeout_ms). Input returns the new snapshot's diff. While the user controls the device input fails DEVICE_CONTROLLED_BY_USER (wait or ask); reads still work.".into(),
        input: z::shape([
            ("device", device_handle()),
            ("action", z::enum_(DEVICE_ACTION_KINDS.iter().map(|kind| kind.as_str()))),
            (
                "ref",
                z::string().trim().regex(rt::re!(r"^@?e\d{1,6}$")).message("an @eN ref").optional().describe("An @eN ref from the last snapshot."),
            ),
            ("x", z::number().min(0).max(10_000).optional().describe("Points, when no ref fits.")),
            ("y", z::number().min(0).max(10_000).optional()),
            ("text", z::string().max(DEVICE_TEXT_MAX_CHARS).optional()),
            ("key", z::enum_(DEVICE_PRESS_KEYS.iter().map(|key| key.as_str())).optional()),
            ("direction", z::enum_(DEVICE_DIRECTIONS.iter().map(|direction| direction.as_str())).optional()),
            ("from", point().optional()),
            ("to", point().optional()),
            ("app", app_id().optional().describe("Bundle id or package.")),
            ("url", z::string().trim().min(1).max(2_000).optional()),
            ("seconds", z::number().int().min(1).max(DEVICE_LOGS_MAX_SECONDS).optional()),
            ("duration_ms", z::number().int().min(100).max(10_000).optional()),
            ("orientation", z::enum_(["portrait", "landscape"]).optional()),
            ("appearance", z::enum_(["light", "dark"]).optional()),
            ("lat", z::number().min(-90).max(90).optional()),
            ("lon", z::number().min(-180).max(180).optional()),
            ("permission", z::string().trim().min(1).max(64).optional().describe("camera, photos, location, notifications, …")),
            ("grant", z::enum_(["grant", "revoke"]).optional()),
            ("timeout_ms", z::number().int().min(100).max(DEVICE_WAIT_MAX_MS).optional()),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Devices,
        // Snapshots, screenshots, logs and waits change nothing.
        tier: PerCall::by(|args: &ActionArgs, _scope: &ScopeClaim| if is_read_only_device_action(args.action) { Tier::Read } else { Tier::Act }),
        annotations: hints(false, false),
        result_kind: ToolResultKind::Image,
    };
    let scope = async |args: ActionArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::Content, !is_read_only_device_action(args.action)));
    define_tool(OrquesterTool::new(spec, scope, run_action).with_chat_note("Every action shows in the user's Device panel."))
}

// device_forward_port

fn forwards_view(forwards: &[DevicePortForward]) -> Vec<Map<String, Value>> {
    let view = |forward: &DevicePortForward| {
        let mut view = object(json!({ "device_port": forward.device_port, "project_port": forward.target_port }));
        if forward.auto {
            set(&mut view, "auto", true);
        }
        view
    };
    forwards.iter().map(view).collect()
}

#[derive(Deserialize)]
struct ForwardArgs {
    device: Option<String>,
    action: DeviceToolForwardAction,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    device_port: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    project_port: Option<i64>,
}

async fn run_forward(args: ForwardArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "device_forward_port")?;
    if args.action != DeviceToolForwardAction::List && args.device_port.is_none() {
        return Err(tool_error("INVALID_ARGUMENT", format!("{} needs device_port.", args.action)));
    }
    let forward = method(ctx.api.optional().device_forward)?;
    let input = DeviceToolForwardInput { device: args.device, action: args.action, device_port: args.device_port, target_port: args.project_port };
    let result = unwrap(forward(input, DeviceCallOptions::default()).await?)?;
    Ok(object(json!({
        "device": handle(&result.lease),
        "forwards": forwards_view(&result.forwards),
        "deviceRef": device_ref(&result.lease, None, None),
    })))
}

fn device_forward_port() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "device_forward_port".into(),
        title: "Forward a port to a device".into(),
        description: format!("Make a port of this chat's project reachable from one of its devices at localhost:<device_port> (an API on 3000, a second dev server), for the device's lifetime: add (device_port, project_port default the same), list, or remove (device_port). Metro ({DEVICE_METRO_PORT}) is forwarded by itself when the device runs on another machine than the project; an Android emulator also gets adb reverse. A device on the project's own machine reaches its ports without a forward (Android emulators at 10.0.2.2, or localhost once added here)."),
        input: z::shape([
            ("device", device_handle()),
            ("action", z::enum_(["add", "list", "remove"])),
            (
                "device_port",
                z::number().int().min(1024).max(65_535).optional().describe("The port the app on the device connects to (its localhost)."),
            ),
            (
                "project_port",
                z::number().int().min(1).max(65_535).optional().describe("add: the project's port it reaches; default device_port."),
            ),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Devices,
        tier: PerCall::by(|args: &ForwardArgs, _scope: &ScopeClaim| if args.action == DeviceToolForwardAction::List { Tier::Read } else { Tier::Act }),
        annotations: hints(true, false),
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: ForwardArgs, ctx: ScopeContext| {
        Ok(own_chat_claim(&ctx, ScopeReads::Metadata, args.action != DeviceToolForwardAction::List))
    };
    define_tool(OrquesterTool::new(spec, scope, run_forward))
}

// device_install / close_device

/// A host path the agent gave (`caller_host_path`): relative ones are taken from its cwd (else its project root).
fn host_path(caller: &ThreadCaller, path: &str) -> Result<String> {
    if caller.project_path.is_empty() {
        return Err(tool_error("NO_PROJECT", "This chat has no project, so there is no build to install."));
    }
    caller_host_path(Some(caller), path, if caller.cwd.is_empty() { &caller.project_path } else { &caller.cwd })
}

#[derive(Deserialize)]
struct InstallArgs {
    device: Option<String>,
    path: String,
}

async fn run_install(args: InstallArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let caller = chat_caller(&ctx.caller, "device_install")?;
    let install = method(ctx.api.optional().device_install)?;
    let input = DeviceToolInstallInput { device: args.device, path: host_path(caller, &args.path)? };
    let installed = unwrap(install(input, with_signal(&ctx)).await?)?;
    Ok(object(json!({
        "device": handle(&installed.lease),
        "app": installed.app_id,
        "summary": installed.summary,
        "deviceRef": device_ref(&installed.lease, None, None),
    })))
}

fn device_install() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "device_install".into(),
        title: "Install a build".into(),
        description: "Install an app build from this chat's project on one of its devices: an .apk (Android), or a simulator .app directory or .ipa (iOS). The build is streamed to the device's host. Returns the bundle id or package to open with device_action open_app.".into(),
        input: z::shape([
            ("device", device_handle()),
            ("path", z::string().min(1).max(4096).describe("The build inside this chat's project (relative: from your cwd).")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Devices,
        tier: Tier::Act.into(),
        annotations: hints(true, false),
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: InstallArgs, ctx: ScopeContext| {
        let paths = ctx.caller.thread().map(|caller| host_path(caller, &args.path)).transpose()?;
        Ok(ScopeClaim { paths: paths.map(|path| vec![path]), ..own_chat_claim(&ctx, ScopeReads::Content, true) })
    };
    let note = "Build for the simulator/emulator first (an iOS device build will not install).";
    define_tool(OrquesterTool::new(spec, scope, run_install).with_chat_note(note))
}

#[derive(Deserialize)]
struct CloseArgs {
    device: Option<String>,
    shutdown: Option<bool>,
}

async fn run_close(args: CloseArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "close_device")?;
    let close = method(ctx.api.optional().device_close)?;
    let input = DeviceToolCloseInput { device: args.device, shutdown: args.shutdown };
    let lease = unwrap(close(input, DeviceCallOptions::default()).await?)?.lease;
    Ok(object(json!({ "closed": true, "device": handle(&lease), "deviceRef": device_ref(&lease, None, None) })))
}

fn close_device() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "close_device".into(),
        title: "Close a device".into(),
        description: "Release one of this chat's devices so other chats can use it (it also goes when this chat closes or sits idle for an hour). shutdown: true also turns it off.".into(),
        input: z::shape([
            ("device", device_handle()),
            ("shutdown", z::boolean().optional().describe("Also turn the device off. Default false.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Devices,
        tier: Tier::Act.into(),
        annotations: ToolAnnotations { open_world_hint: Some(false), ..DESTRUCTIVE },
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: CloseArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::None, true));
    // Releasing frees a host (and its spend) and is never refused while planning.
    define_tool(OrquesterTool::new(spec, scope, run_close).with_plan_safe())
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([
        list_devices(),
        open_device(),
        device_action(),
        device_install(),
        device_forward_port(),
        close_device(),
    ]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn devices_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
