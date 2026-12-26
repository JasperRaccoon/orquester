//! Port of apps/daemon/src/plugins/ts-rust/box-tooling.test.ts
//!
//! Better TS Typecheck in boxes: the engine, platform package, archive layout and files each of the seven orq-agent platforms gets, resolved from a fake
//! npm registry; and the box preload rendered for a Windows box from this (POSIX) daemon. The provisioning flow itself, with the preload run under node,
//! is `boxes/tooling/provisioner_test.rs`.
use orq_agent_host_checkpoints_1::plugins::ts_rust::box_tooling::{
    TsRustToolingPluginOptions, TsRustToolingSource, TsRustToolingState, create_ts_rust_tooling_plugin,
};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{FetchJson, NPM_REGISTRY, PerEngine};
use orq_api_5::api_pkg::{BoxArch, BoxLibc, BoxOs, TsCheckerEngine, box_path_map_for};
use orq_boxes_1::boxes::contracts::SessionToolingContribution;
use orq_boxes_lends_1::boxes::tooling::provisioner::{ToolingTargetInput, ToolingTargetSys, tooling_target_context};
use orq_boxes_sync_1::boxes::tooling::types::{
    ToolArchive, ToolArtifact, ToolSmokeTest, ToolingFile, ToolingPlan, ToolingPlugin, ToolingStep, ToolingStepError, ToolingTargetContext,
};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::process::{SpawnSyncOptions, node_path, spawn_sync};
use rt::testing::temp_dir;
use rt::{base64, fs, json, re, uri};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const HOST_WORKSPACES: &str = "/var/lib/orquester/workspaces";
const TSRS_VERSION: &str = "0.16.0-ts7.1.0-dev.20260929";
const TSC_RS_VERSION: &str = "0.7.0";

fn integrity() -> String {
    format!("sha512-{}", base64::encode([7; 64]))
}

fn target_of(platform: &str) -> (BoxOs, BoxArch, Option<BoxLibc>) {
    let mut parts = platform.split('-');
    let (os, arch) = (BoxOs::parse(parts.next().unwrap()).unwrap(), BoxArch::parse(parts.next().unwrap()).unwrap());
    let libc = if parts.next() == Some("musl") { BoxLibc::Musl } else { BoxLibc::Glibc };
    (os, arch, (os == BoxOs::Linux).then_some(libc))
}

fn data_dir_of(os: BoxOs) -> &'static str {
    if os == BoxOs::Win32 { r"C:\orq\agent" } else { "/var/lib/orq-agent" }
}

fn context_for(platform: &str) -> ToolingTargetContext {
    let (os, arch, libc) = target_of(platform);
    let input = ToolingTargetInput {
        box_id: format!("box-{platform}"),
        sys: ToolingTargetSys { os, arch, libc, data_dir: data_dir_of(os).into() },
        paths: box_path_map_for(os),
        plugin_id: "ts-rust".into(),
        host_workspaces_roots: vec![HOST_WORKSPACES.into()],
    };
    tooling_target_context(input).unwrap()
}

/// What a [`registry`] was asked for.
#[derive(Default)]
struct Asked {
    latest: RefCell<Vec<String>>,
    /// The platform packages, with their version.
    meta: RefCell<Vec<String>>,
}

/// A registry answering every package.
fn registry(integrity: String) -> (Rc<Asked>, FetchJson) {
    let asked = Rc::new(Asked::default());
    let seen = asked.clone();
    let fetch_json: FetchJson = Rc::new(move |url, _| {
        let path = url[NPM_REGISTRY.len() + 1..].to_owned();
        let (seen, integrity) = (seen.clone(), integrity.clone());
        Box::pin(async move {
            if let Some(main) = path.strip_suffix("/latest").filter(|main| matches!(*main, "tsrs" | "tsc-rs")) {
                seen.latest.borrow_mut().push(main.to_owned());
                return Ok(json!({ "version": if main == "tsrs" { TSRS_VERSION } else { TSC_RS_VERSION } }));
            }
            let (name, version) = path.rsplit_once('/').unwrap();
            let (name, version) = (uri::decode_uri_component(name)?, uri::decode_uri_component(version)?);
            seen.meta.borrow_mut().push(format!("{name}@{version}"));
            let base = name.split_once('/').unwrap().1;
            let dist = json!({ "tarball": format!("{NPM_REGISTRY}/{name}/-/{base}-{version}.tgz"), "integrity": integrity });
            Ok(json!({ "name": name, "version": version, "dist": dist }))
        })
    });
    (asked, fetch_json)
}

struct Source {
    state: RefCell<Option<TsRustToolingState>>,
    changed: Emitter<()>,
}
fn source(state: Option<TsRustToolingState>) -> Rc<Source> {
    Rc::new(Source { state: RefCell::new(state), changed: Emitter::new() })
}
impl TsRustToolingSource for Source {
    fn ts_rust_tooling_state(&self) -> Option<TsRustToolingState> {
        self.state.borrow().clone()
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changed.on(move |()| listener())
    }
}

fn on_with(engine: Option<TsCheckerEngine>, tsrs: Option<&str>) -> TsRustToolingState {
    TsRustToolingState { enabled: true, engine, current: PerEngine { tsrs: tsrs.map(str::to_owned), tsc_rs: None } }
}
fn on() -> TsRustToolingState {
    on_with(None, None)
}

fn plugin(source: Rc<Source>, registry: FetchJson) -> Rc<dyn ToolingPlugin> {
    create_ts_rust_tooling_plugin(TsRustToolingPluginOptions { source, registry: Some(registry), fetch: None })
}

async fn plan(plugin: &Rc<dyn ToolingPlugin>, context: &ToolingTargetContext) -> rt::Result<ToolingPlan> {
    plugin.plan(context, AbortSignal::timeout(5000)).await
}

struct Install {
    artifacts: Vec<ToolArtifact>,
    files: Vec<ToolingFile>,
    contribution: SessionToolingContribution,
    summary: String,
}
fn install(plan: ToolingPlan) -> Install {
    let ToolingPlan::Install { artifacts, files, contribution, summary } = plan else { panic!("not an install: {plan:?}") };
    Install { artifacts, files, contribution, summary }
}

/// Platform, engine, platform package, entry, stripped prefix.
const EXPECTED: [(&str, &str, &str, &str, &str); 7] = [
    ("linux-x64", "tsrs", "@tsrs/linux-x64-gnu", "tsrs", "package"),
    ("linux-arm64", "tsrs", "@tsrs/linux-arm64-gnu", "tsrs", "package"),
    ("linux-x64-musl", "tsrs", "@tsrs/linux-x64-musl", "tsrs", "package"),
    ("linux-arm64-musl", "tsrs", "@tsrs/linux-arm64-musl", "tsrs", "package"),
    ("darwin-arm64", "tsrs", "@tsrs/darwin-arm64", "tsrs", "package"),
    ("darwin-x64", "tsc-rs", "@tsc-rs/darwin-x64", "tsc", "package/lib"),
    ("win32-x64", "tsc-rs", "@tsc-rs/win32-x64", "tsc.exe", "package/lib"),
];

/// "every orq-agent platform resolves its engine, platform package and archive layout from the registry"
#[rt::test]
async fn every_platform_resolves_its_engine_package_and_layout() {
    for (platform, engine, package, entry, strip_prefix) in EXPECTED {
        let (asked, registry) = registry(integrity());
        let plugin = plugin(source(Some(on())), registry);
        let context = context_for(platform);
        let plan = install(plan(&plugin, &context).await.unwrap());
        let version = if engine == "tsrs" { TSRS_VERSION } else { TSC_RS_VERSION };
        assert_eq!(*asked.meta.borrow(), [format!("{package}@{version}")], "{platform}");
        let base = package.split_once('/').unwrap().1;
        let artifact = ToolArtifact {
            tool: engine.into(),
            version: version.into(),
            url: format!("{NPM_REGISTRY}/{package}/-/{base}-{version}.tgz"),
            integrity: integrity(),
            archive: ToolArchive::TarGz,
            strip_prefix: strip_prefix.into(),
            entry: entry.into(),
            smoke_test: ToolSmokeTest { args: vec!["--version".into()], expect_line_prefix: "Version ".into(), timeout_ms: None },
        };
        assert_eq!(plan.artifacts, [artifact]);
        assert_eq!(plan.summary, format!("{engine} {version}"));
        let state = plan.files.iter().find(|file| file.path.ends_with("state.json")).unwrap();
        assert_eq!(json::parse(&state.content).unwrap(), json!({ "enabled": true, "engine": engine, "version": version }));
        let preload = context.path.join(&[data_dir_of(context.target.os), "tooling", "ts-rust", "preload.cjs"]);
        assert_eq!(plan.files[0].path, preload);
        assert_eq!(plan.contribution, SessionToolingContribution { node_require: vec![preload], ..Default::default() });
        assert_eq!(plan.files.last(), Some(state), "the state file, which turns the preload on, goes last");
    }
}

/// "a box follows the host's current version of its engine, and the registry's latest when the host has none"
#[rt::test]
async fn a_box_follows_the_hosts_version_else_the_registrys_latest() {
    let (asked, registry) = registry(integrity());
    let hosted = plugin(source(Some(on_with(Some(TsCheckerEngine::Tsrs), Some("0.15.0")))), registry.clone());
    let linux = install(plan(&hosted, &context_for("linux-x64")).await.unwrap());
    assert_eq!(linux.artifacts[0].version, "0.15.0");
    let windows = install(plan(&hosted, &context_for("win32-x64")).await.unwrap());
    assert_eq!(windows.artifacts[0].version, TSC_RS_VERSION);
    assert_eq!(*asked.latest.borrow(), ["tsc-rs"], "latest is asked only for the engine the host has no version of");
    assert_eq!(*asked.meta.borrow(), ["@tsrs/linux-x64-gnu@0.15.0".to_owned(), format!("@tsc-rs/win32-x64@{TSC_RS_VERSION}")]);

    let selected = plugin(source(Some(on_with(Some(TsCheckerEngine::TscRs), None))), registry);
    let musl = install(plan(&selected, &context_for("linux-x64-musl")).await.unwrap());
    assert_eq!(musl.artifacts[0].tool, "tsc-rs");
    let last = asked.meta.borrow().last().cloned();
    assert_eq!(last, Some(format!("@tsc-rs/linux-x64@{TSC_RS_VERSION}")), "the chosen statically linked engine serves musl too");
}

/// "a Windows box's preload and contribution carry only Windows box paths, quoted for NODE_OPTIONS"
#[rt::test]
async fn a_windows_boxs_preload_and_contribution_carry_only_windows_paths() {
    let plugin = plugin(source(Some(on())), registry(integrity()).1);
    let plan = install(plan(&plugin, &context_for("win32-x64")).await.unwrap());
    let preload = &plan.files[0].content;
    let dir = temp_dir("orq-box-preload-");
    let file = dir.join("preload.cjs");
    fs::sync::write_file(&file, preload).unwrap();
    let checked = spawn_sync(&node_path(), &["--check", &file], SpawnSyncOptions::default()).unwrap();
    assert_eq!(checked.status, Some(0), "it compiles");
    for path in [
        r"C:\orq\agent\tooling\ts-rust\state.json",
        r"C:\orq\var\lib\orquester\workspaces",
        r"C:\orq\agent\tooling\tsc-rs\versions",
        r"C:\orq\agent\tooling\tsrs\versions",
    ] {
        assert!(preload.contains(&json::stringify(&Value::from(path))), "missing box path {path}");
    }
    assert!(!re!(r#"plugins\.json"|"\/var\/lib"#).test(preload), "no host path or host state file");
    assert_eq!(plan.contribution.node_require, [r"C:\orq\agent\tooling\ts-rust\preload.cjs"]);
    assert!(plan.files.iter().all(|file| file.path.starts_with(r"C:\orq\agent\tooling\ts-rust\")));
}

/// "off, unsupported and refusals: state says off; no build means unsupported; no sha512 or no plugins.json fails resolve"
#[rt::test]
async fn off_and_refusals() {
    let off = plugin(source(Some(TsRustToolingState { enabled: false, ..on() })), registry(integrity()).1);
    let state = ToolingFile { path: "/var/lib/orq-agent/tooling/ts-rust/state.json".into(), content: "{\"enabled\":false}\n".into(), mode: None };
    assert_eq!(plan(&off, &context_for("linux-x64")).await.unwrap(), ToolingPlan::Off { files: vec![state] });

    let md5 = plugin(source(Some(on())), registry("md5-AAAA".into()).1);
    let error = plan(&md5, &context_for("linux-x64")).await.unwrap_err();
    let refused = error.downcast_ref::<ToolingStepError>().unwrap();
    assert_eq!(refused.step, ToolingStep::Resolve);
    assert!(refused.message.contains("no sha512 integrity"), "{}", refused.message);
    let unreadable = plugin(source(None), registry(integrity()).1);
    let error = plan(&unreadable, &context_for("linux-x64")).await.unwrap_err();
    assert!(error.message().contains("plugins.json does not read"), "{error:?}");
}

/// "onChange fires only when what a box gets changes"
#[rt::test]
async fn on_change_fires_only_when_what_a_box_gets_changes() {
    let src = source(Some(on()));
    let plugin = plugin(src.clone(), registry(integrity()).1);
    let fired = Rc::new(Cell::new(0));
    let count = fired.clone();
    let listening = plugin.on_change(Rc::new(move || count.set(count.get() + 1)));
    src.changed.emit(&());
    assert_eq!(fired.get(), 0, "a job-progress event changes nothing");
    src.state.replace(Some(on_with(Some(TsCheckerEngine::Tsrs), Some(TSRS_VERSION))));
    src.changed.emit(&());
    src.changed.emit(&());
    assert_eq!(fired.get(), 1);
    listening.off();
    src.state.replace(Some(TsRustToolingState { enabled: false, ..on() }));
    src.changed.emit(&());
    assert_eq!(fired.get(), 1);
}
