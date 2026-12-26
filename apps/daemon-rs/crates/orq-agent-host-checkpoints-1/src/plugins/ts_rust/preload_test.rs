//! Port of apps/daemon/src/plugins/ts-rust/preload.test.ts
//!
//! The engine preload (spec §3.2, §9), run for real: child Node processes with NODE_OPTIONS=--require <preload> against a fake appdir and
//! workspaces root, shell-script stand-ins for tsc-rs and tsrs, and fake `typescript` packages whose `tsc` prints "real tsc". Most tests run
//! tsc-rs (the preload's default engine when the daemon names none); the "engine choice" ones cover tsrs. Each test has its own appdir.
use super::*;
use orq_config_3::config_pkg::{append_node_require_option, plugins_config_path, ts_rust_preload_path};
use rt::fs::{self, MkdirOptions, sync};
use rt::process::{SIGTERM, Signal, SpawnOptions, SpawnSyncOptions, SpawnSyncReturns, Stdio, kill, node_path, spawn, spawn_sync};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Env};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const VERSION: &str = "0.7.0";
const TSRS_VERSION: &str = "0.16.0-ts7.1.0-dev.20260929";

// STUB_BLOCK=<file>: wait until SIGTERM, record it in <file>, then die by it.
const STUB_TSC_RS: &str = r#"#!/bin/sh
printf 'tsc-rs %s\n' "$*"
printf 'cwd %s\n' "$PWD"
printf 'node-options %s\n' "$NODE_OPTIONS"
if [ -n "$STUB_SIGNAL" ]; then kill -"$STUB_SIGNAL" $$; fi
if [ -n "$STUB_BLOCK" ]; then
  trap 'printf term > "$STUB_BLOCK"; kill "$sleeper"; trap - TERM; kill -TERM $$' TERM
  sleep 1000 &
  sleeper=$!
  printf 'ready %s\n' "$$"
  wait "$sleeper"
fi
exit "${STUB_EXIT:-0}"
"#;

const STUB_TSRS: &str = r#"#!/bin/sh
printf 'tsrs %s\n' "$*"
exit "${STUB_EXIT:-0}"
"#;

fn put(file: &str, contents: &str, mode: i64) {
    sync::mkdir(&path::dirname(file), MkdirOptions::RECURSIVE).unwrap();
    sync::write_file(file, contents).unwrap();
    sync::chmod(file, mode).unwrap();
}
fn link(target: &str, file: &str) {
    sync::mkdir(&path::dirname(file), MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(target, file).unwrap();
}

/// A fake `typescript` package: bin/tsc → lib/tsc.js prints "real tsc <args>" (and writes $REAL_TSC_MARKER when set); main exports its version.
fn write_typescript_package(dir: &str, version: &str) {
    let manifest = json!({ "name": "typescript", "version": version, "main": "lib/typescript.js" });
    put(&format!("{dir}/package.json"), &json::stringify(&manifest), 0o644);
    put(&format!("{dir}/lib/typescript.js"), &format!("module.exports = {{ version: {} }};\n", json::quote(version)), 0o644);
    let tsc = concat!(
        "if (process.env.REAL_TSC_MARKER) require(\"fs\").writeFileSync(process.env.REAL_TSC_MARKER, \"ran\");\n",
        "process.stdout.write(\"real tsc \" + process.argv.slice(2).join(\" \") + \"\\n\");\n",
    );
    put(&format!("{dir}/lib/tsc.js"), tsc, 0o644);
    put(&format!("{dir}/bin/tsc"), "#!/usr/bin/env node\nrequire(\"../lib/tsc.js\");\n", 0o755);
}

/// npm-style project: node_modules/typescript plus a node_modules/.bin/tsc symlink.
fn write_npm_project(project: &str) {
    write_typescript_package(&format!("{project}/node_modules/typescript"), "5.9.3");
    link("../typescript/bin/tsc", &format!("{project}/node_modules/.bin/tsc"));
    put(&format!("{project}/other.js"), "process.stdout.write(\"other \" + process.argv.slice(2).join(\" \") + \"\\n\");\n", 0o644);
    put(&format!("{project}/scripts/tsc"), "process.stdout.write(\"project script\\n\");\n", 0o644);
    put(&format!("{project}/uses-api.js"), "process.stdout.write(\"api \" + require(\"typescript\").version + \"\\n\");\n", 0o644);
}

/// How a Node process starts.
#[derive(Clone, Copy, Default)]
struct Run<'a> {
    cwd: Option<&'a str>,
    env: &'a [(&'a str, &'a str)],
    node_options: Option<&'a str>,
    /// Default: the appdir's own.
    preload: Option<&'a str>,
}

/// What TS's `before` hooks build.
struct World {
    root: TempDir,
    appdir: String,
    workspaces: String,
    preload: String,
    /// `<ws>/enabled/app`: a project with an npm-style node_modules.
    enabled_project: String,
    /// `<ws>/other/app`: the same layout in another workspace.
    other_project: String,
    /// `<ws>/enabled/pnpm-app`: node_modules/typescript links into a store outside the root.
    pnpm_project: String,
    /// A typescript package outside the workspaces root (an npx cache).
    outside_typescript: String,
    /// `<ws>/enabled/ts7-app`: typescript 7 (an ES module bin/tsc upstream, so never skipped).
    ts7_project: String,
    /// A symlink to the workspaces root: the root as configured, when it is not the real path.
    linked_workspaces: String,
}
impl World {
    async fn new() -> World {
        let root = temp_dir("orq-tsrs-preload-");
        let (appdir, workspaces) = (root.join("appdir"), root.join("workspaces"));
        let world = World {
            preload: ts_rust_preload_path(&appdir),
            enabled_project: format!("{workspaces}/enabled/app"),
            other_project: format!("{workspaces}/other/app"),
            pnpm_project: format!("{workspaces}/enabled/pnpm-app"),
            outside_typescript: root.join("npx-cache/node_modules/typescript"),
            ts7_project: format!("{workspaces}/enabled/ts7-app"),
            linked_workspaces: root.join("workspaces-link"),
            root,
            appdir,
            workspaces,
        };
        put(&world.tsc_rs(VERSION), STUB_TSC_RS, 0o755);
        write_npm_project(&world.enabled_project);
        write_npm_project(&world.other_project);
        // pnpm: the project's node_modules/typescript is a symlink into a store OUTSIDE the workspaces root (its global virtual store), as is
        // .bin's target.
        let store = world.root.join("pnpm-store/typescript@5.9.3/node_modules/typescript");
        write_typescript_package(&store, "5.9.3");
        link(&store, &format!("{}/node_modules/typescript", world.pnpm_project));
        write_typescript_package(&world.outside_typescript, "5.9.3");
        write_typescript_package(&format!("{}/node_modules/typescript", world.ts7_project), "7.1.0");
        link(&world.workspaces, &world.linked_workspaces);
        write_ts_rust_preload(&world.preload, &world.options()).await.unwrap();
        world.enable(json!({}));
        world
    }
    fn options(&self) -> TsRustPreloadOptions {
        TsRustPreloadOptions { state_path: plugins_config_path(&self.appdir), workspaces_root: self.workspaces.clone(), ..Default::default() }
    }
    /// tsc-rs's binary of `version`.
    fn tsc_rs(&self, version: &str) -> String {
        path::join(&[&ts_rust_plugin_dir(&self.appdir), "versions", version, "tsc"])
    }
    fn write_state(&self, state: &str) {
        put(&plugins_config_path(&self.appdir), state, 0o644);
    }
    fn record(&self, record: Value) {
        self.write_state(&json::stringify(&json!({ "version": 1, "plugins": { "ts-rust": record } })));
    }
    /// The plugin on with [`VERSION`], and `overrides`.
    fn enable(&self, overrides: Value) {
        let mut record = json!({ "enabled": true, "current": current(VERSION) });
        json::spread(record.as_object_mut().unwrap(), &overrides);
        self.record(record);
    }
    /// `node_modules/typescript/bin/tsc` of the enabled project.
    fn tsc(&self) -> String {
        format!("{}/node_modules/typescript/bin/tsc", self.enabled_project)
    }
    fn child_env(&self, run: Run<'_>) -> Env {
        let var = |name: &str| rt::process::env_var(name);
        let mut env = Env::from([
            ("PATH".to_owned(), var("PATH").unwrap_or_default()),
            ("HOME".to_owned(), var("HOME").unwrap_or_else(|| self.root.path().to_owned())),
            ("NODE_OPTIONS".to_owned(), append_node_require_option(run.node_options, run.preload.unwrap_or(&self.preload))),
        ]);
        env.extend(run.env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())));
        env
    }
    fn node(&self, script: &str, args: &[&str], run: Run<'_>) -> SpawnSyncReturns {
        let args: Vec<&str> = [script].into_iter().chain(args.iter().copied()).collect();
        let cwd = Some(run.cwd.unwrap_or(self.root.path()).to_owned());
        spawn_sync(&node_path(), &args, SpawnSyncOptions { cwd, env: Some(self.child_env(run)), ..Default::default() }).unwrap()
    }
    /// The enabled project's tsc, run in it.
    fn run_tsc(&self, args: &[&str]) -> SpawnSyncReturns {
        self.node(&self.tsc(), args, self.in_project())
    }
    fn in_project(&self) -> Run<'_> {
        Run { cwd: Some(&self.enabled_project), ..Default::default() }
    }
    /// The other preloads of "engine choice" and tsrs's binary.
    async fn with_engines() -> (World, String, String) {
        let world = World::new().await;
        put(&path::join(&[&tsrs_engine_dir(&world.appdir), "versions", TSRS_VERSION, "tsrs"]), STUB_TSRS, 0o755);
        // A preload of a host where tsrs is the default (both engines have builds), and of a host where only tsc-rs has a build.
        let tsrs_default = world.root.join("tsrs-default-preload.cjs");
        let both = TsRustPreloadOptions {
            supported_engines: Some(vec![TsCheckerEngine::Tsrs, TsCheckerEngine::TscRs]),
            default_engine: Some(TsCheckerEngine::Tsrs),
            ..world.options()
        };
        write_ts_rust_preload(&tsrs_default, &both).await.unwrap();
        let tsc_rs_only = world.root.join("tsc-rs-only-preload.cjs");
        let only = TsRustPreloadOptions {
            supported_engines: Some(vec![TsCheckerEngine::TscRs]),
            default_engine: Some(TsCheckerEngine::TscRs),
            ..world.options()
        };
        write_ts_rust_preload(&tsc_rs_only, &only).await.unwrap();
        (world, tsrs_default, tsc_rs_only)
    }
}

fn current(version: &str) -> Value {
    json!({ "version": version, "integrity": "sha512-x", "installedAt": "2026-10-14T00:00:00.000Z" })
}

#[track_caller]
fn assert_redirected(result: &SpawnSyncReturns, args: &str) {
    assert_eq!(result.stderr_text(), "", "no output on stderr");
    assert!(result.stdout_text().starts_with(&format!("tsc-rs {args}\n")), "tsc-rs ran with the arguments: {}", result.stdout_text());
    assert!(!result.stdout_text().contains("real tsc"), "the real tsc did not run");
    assert_eq!(result.status, Some(0));
}
#[track_caller]
fn assert_real_tsc(result: &SpawnSyncReturns, args: &str) {
    assert_eq!(result.stdout_text(), format!("real tsc {args}\n"));
    assert_eq!(result.status, Some(0));
}

/// tsc through node_modules/.bin, bin/tsc and lib/tsc.js runs tsc-rs in every workspace while the plugin is on
#[rt::test]
async fn every_tsc_entry_runs_tsc_rs_while_on() {
    let w = World::new().await;
    assert_eq!(sync::stat(&w.preload).unwrap().mode & 0o777, 0o644);
    for (project, entry) in [(&w.enabled_project, ".bin/tsc"), (&w.other_project, "typescript/bin/tsc"), (&w.enabled_project, "typescript/lib/tsc.js")] {
        let script = format!("{project}/node_modules/{entry}");
        let result = w.node(&script, &["-p", "tsconfig.json", "--noEmit"], Run { cwd: Some(project), ..Default::default() });
        assert_redirected(&result, "-p tsconfig.json --noEmit");
        assert!(result.stdout_text().contains(&format!("\ncwd {project}\n")), "tsc-rs ran in the same cwd");
    }
}

/// tsc runs the real tsc while the plugin is off, including a per-workspace record not yet turned on
#[rt::test]
async fn the_real_tsc_runs_while_off() {
    let w = World::new().await;
    let current = current(VERSION);
    let records = [
        json!({ "current": current }),
        json!({ "enabled": false, "current": current }),
        json!({ "enabledWorkspaces": ["enabled"], "current": current }),
    ];
    for (record, entry) in records.into_iter().zip([".bin/tsc", "typescript/bin/tsc", "typescript/lib/tsc.js"]) {
        w.record(record);
        let script = format!("{}/node_modules/{entry}", w.enabled_project);
        assert_real_tsc(&w.node(&script, &["--noEmit"], w.in_project()), "--noEmit");
    }
}

/// a pnpm layout whose real path leaves the root resolves the workspace from the unresolved path
#[rt::test]
async fn a_pnpm_layout_resolves_from_the_unresolved_path() {
    let w = World::new().await;
    let script = format!("{}/node_modules/typescript/bin/tsc", w.pnpm_project);
    // cwd outside every workspace: only argv[1] is inside one.
    assert_redirected(&w.node(&script, &["--noEmit"], Run::default()), "--noEmit");
}

/// a tsc outside the root uses the working directory, and runs the real tsc outside every workspace
#[rt::test]
async fn a_tsc_outside_the_root_uses_the_cwd() {
    let w = World::new().await;
    let script = format!("{}/bin/tsc", w.outside_typescript);
    let run = |cwd: &str| w.node(&script, &["--version"], Run { cwd: Some(cwd), ..Default::default() });
    assert_redirected(&run(&w.enabled_project), "--version");
    assert_redirected(&run(&w.other_project), "--version");
    assert_real_tsc(&run(w.root.path()), "--version");
    assert_real_tsc(&run(&w.workspaces), "--version");
}

/// non-tsc scripts and the typescript API are untouched
#[rt::test]
async fn other_scripts_and_the_api_are_untouched() {
    let w = World::new().await;
    let run = |script: &str, args: &[&str]| w.node(&format!("{}/{script}", w.enabled_project), args, w.in_project());
    let other = run("other.js", &["a"]);
    assert_eq!((other.stdout_text().as_str(), other.stderr_text().as_str()), ("other a\n", ""));
    assert_eq!(run("scripts/tsc", &[]).stdout_text(), "project script\n");
    assert_eq!(run("uses-api.js", &[]).stdout_text(), "api 5.9.3\n");
    let mut env = w.child_env(Run::default());
    env.shift_remove("HOME");
    let options = SpawnSyncOptions { cwd: Some(w.enabled_project.clone()), env: Some(env), ..Default::default() };
    let evaluated = spawn_sync(&node_path(), &["-e", "process.stdout.write(\"eval\")"], options).unwrap();
    assert_eq!((evaluated.stdout_text().as_str(), evaluated.stderr_text().as_str()), ("eval", ""));
}

/// tsc-rs's exit code is the process's
#[rt::test]
async fn the_exit_code_is_the_processs() {
    let w = World::new().await;
    let result = w.node(&w.tsc(), &["--noEmit"], Run { env: &[("STUB_EXIT", "3")], ..w.in_project() });
    assert_eq!(result.status, Some(3));
    assert!(result.stdout_text().starts_with("tsc-rs --noEmit\n"));
}

/// a signal that ends tsc-rs ends the process with it
#[rt::test]
async fn a_signal_that_ends_tsc_rs_ends_the_process() {
    let w = World::new().await;
    let result = w.node(&w.tsc(), &[], Run { env: &[("STUB_SIGNAL", "TERM")], ..w.in_project() });
    assert_eq!((result.signal, result.status), (Some(SIGTERM), None));
    assert!(!result.stdout_text().contains("real tsc"));
}

/// On a failure, an orphaned tsc-rs would hold the pipes open.
struct Orphan(i64);
impl Drop for Orphan {
    fn drop(&mut self) {
        let _ = kill(self.0, SIGTERM);
    }
}

/// a SIGTERM to the node process ends tsc-rs too, and the real tsc never runs
#[rt::test]
async fn a_sigterm_ends_tsc_rs_too() {
    let w = World::new().await;
    for entry in ["bin/tsc", "lib/tsc.js"] {
        let script = format!("{}/node_modules/typescript/{entry}", w.enabled_project);
        let marker = w.root.join(&format!("blocked-{}", &entry[..3]));
        let real_marker = format!("{marker}.real");
        let env = w.child_env(Run { env: &[("STUB_BLOCK", &marker), ("REAL_TSC_MARKER", &real_marker)], ..Default::default() });
        let options = SpawnOptions {
            cwd: Some(w.enabled_project.clone()),
            env: Some(env),
            stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(),
            ..Default::default()
        };
        let child = spawn(&node_path(), &[script.as_str(), "--watch"], options).unwrap();
        let exited = child.exited();
        let (stdout, stderr): (Rc<RefCell<String>>, Rc<RefCell<String>>) = Default::default();
        let errors = stderr.clone();
        child.stderr().on_text(move |chunk| errors.borrow_mut().push_str(chunk));
        // tsc-rs says it is ready (with its pid) once its SIGTERM trap is set.
        let ready: Deferred<Result<i64>> = Deferred::new();
        let (output, found) = (stdout.clone(), ready.clone());
        child.stdout().on_text(move |chunk| {
            output.borrow_mut().push_str(chunk);
            if let Some(line) = rt::re!(r"\nready (\d+)\n").exec(&output.borrow()) {
                found.resolve(Ok(line.str(1).parse().unwrap()));
            }
        });
        let (output, errors, early) = (stdout.clone(), stderr.clone(), ready.clone());
        child.once_exit(move |_, _| {
            early.reject(Error::new(format!("exited before tsc-rs was ready: {} {}", output.borrow(), errors.borrow())));
        });
        let stub_pid = ready.promise().await.unwrap();
        let _orphan = Orphan(stub_pid);
        kill(child.pid.unwrap(), SIGTERM).unwrap();
        let status = exited.await.unwrap();
        assert_eq!(status.signal, Some(SIGTERM), "exit {:?}, stderr {}", status.code, stderr.borrow());
        assert_eq!(fs::read_file_to_string(&marker).await.unwrap(), "term", "tsc-rs got the SIGTERM");
        assert_eq!(kill(stub_pid, Signal::NONE).unwrap_err().code(), Some("ESRCH"), "tsc-rs is gone, not orphaned");
        assert!(!sync::exists(&real_marker), "the real tsc did not run");
        assert!(stdout.borrow().starts_with("tsc-rs --watch\n"));
        assert_eq!(*stderr.borrow(), "");
    }
}

/// a native tsc-rs preserves its exit status without running the real tsc
#[rt::test]
async fn a_native_tsc_rs_preserves_its_exit_status() {
    let w = World::new().await;
    let Some(shell) = ["/bin/sh", "/usr/bin/sh"].into_iter().find(|candidate| sync::exists(candidate)) else { return };
    // A native executable standing in for tsc-rs: the shell, whose `-c` the arguments supply.
    link(shell, &w.tsc_rs("0.0.3"));
    w.enable(json!({ "current": current("0.0.3") }));
    let result = w.run_tsc(&["-c", "printf \"native %s\\n\" \"$$\"; exit 4"]);
    assert_eq!(result.stderr_text(), "");
    assert_eq!(result.status, Some(4));
    assert!(rt::re!(r"^native \d+\n$").test(&result.stdout_text()), "{}", result.stdout_text());
}

/// typescript 7's tsc (not skippable from a preload) is redirected and passes the exit code
#[rt::test]
async fn typescript_7_is_redirected() {
    let w = World::new().await;
    let script = format!("{}/node_modules/typescript/bin/tsc", w.ts7_project);
    let run = Run { cwd: Some(&w.ts7_project), ..Default::default() };
    assert_redirected(&w.node(&script, &["--noEmit"], run), "--noEmit");
    let failing = w.node(&script, &["--noEmit"], Run { env: &[("STUB_EXIT", "2")], ..run });
    assert_eq!(failing.status, Some(2));
    assert!(!failing.stdout_text().contains("real tsc"));
}

/// a tsc reached through a symlinked workspaces root matches the configured root too
#[rt::test]
async fn a_symlinked_workspaces_root_matches_too() {
    let w = World::new().await;
    let aliased = w.root.join("aliased-preload.cjs");
    let options = TsRustPreloadOptions { configured_workspaces_root: Some(w.linked_workspaces.clone()), ..w.options() };
    write_ts_rust_preload(&aliased, &options).await.unwrap();
    // The real path is in the pnpm store, outside both roots; the cwd is outside every workspace.
    let script = format!("{}/enabled/pnpm-app/node_modules/typescript/bin/tsc", w.linked_workspaces);
    assert_redirected(&w.node(&script, &["--noEmit"], Run { preload: Some(&aliased), ..Default::default() }), "--noEmit");
    assert_real_tsc(&w.node(&script, &["--noEmit"], Run::default()), "--noEmit");
}

/// an existing NODE_OPTIONS keeps working beside the preload and reaches tsc-rs
#[rt::test]
async fn an_existing_node_options_keeps_working() {
    let w = World::new().await;
    let other = w.root.write("other-preload.cjs", "process.stderr.write(\"other preload\\n\");\n");
    let node_options = format!("--require {}", json::quote(&other));
    let run = Run { node_options: Some(&node_options), ..w.in_project() };
    let plain = w.node(&format!("{}/other.js", w.enabled_project), &[], run);
    assert_eq!((plain.stderr_text().as_str(), plain.stdout_text().as_str()), ("other preload\n", "other \n"));
    let tsc = w.node(&w.tsc(), &[], run);
    assert_eq!(tsc.stderr_text(), "other preload\n");
    assert!(tsc.stdout_text().starts_with("tsc-rs \n"));
    let inherited = format!("\nnode-options {}\n", append_node_require_option(Some(&node_options), &w.preload));
    assert!(tsc.stdout_text().contains(&inherited), "{}", tsc.stdout_text());
}

// engine choice

/// no engine named: the host's default, tsrs with its own versions, given 4 checker threads
#[rt::test]
async fn no_engine_named_is_the_hosts_default() {
    let (w, tsrs_default, _) = World::with_engines().await;
    w.enable(json!({ "tsrs": { "current": current(TSRS_VERSION) } }));
    let result = w.node(&w.tsc(), &["-p", "tsconfig.json", "--noEmit"], Run { preload: Some(&tsrs_default), ..w.in_project() });
    assert_eq!(result.stderr_text(), "");
    assert_eq!(result.stdout_text(), "tsrs -p tsconfig.json --noEmit --checkers 4\n");
    assert_eq!(result.status, Some(0));
    // The tsc-rs default runs tsc-rs's own version, unchanged arguments.
    assert_redirected(&w.run_tsc(&["--noEmit"]), "--noEmit");
}

/// the named engine runs when this host has it; tsc-rs gets no extra arguments
#[rt::test]
async fn the_named_engine_runs() {
    let (w, tsrs_default, _) = World::with_engines().await;
    w.enable(json!({ "engine": "tsc-rs", "tsrs": { "current": current(TSRS_VERSION) } }));
    assert_redirected(&w.node(&w.tsc(), &["--noEmit"], Run { preload: Some(&tsrs_default), ..w.in_project() }), "--noEmit");
    w.enable(json!({ "engine": "tsrs", "tsrs": { "current": current(TSRS_VERSION) } }));
    assert_eq!(w.run_tsc(&["--noEmit"]).stdout_text(), "tsrs --noEmit --checkers 4\n");
    // lib/tsc.js (the CommonJS path) passes the same arguments.
    let lib = w.node(&format!("{}/node_modules/typescript/lib/tsc.js", w.enabled_project), &["-w"], w.in_project());
    assert_eq!(lib.stdout_text(), "tsrs -w --checkers 4\n");
    assert_eq!(w.node(&w.tsc(), &[], Run { env: &[("STUB_EXIT", "2")], ..w.in_project() }).status, Some(2));
}

/// a named engine this host has no build of, or one this build does not know, is the default
#[rt::test]
async fn an_unknown_or_unbuilt_engine_is_the_default() {
    let (w, tsrs_default, tsc_rs_only) = World::with_engines().await;
    w.enable(json!({ "engine": "tsrs", "tsrs": { "current": current(TSRS_VERSION) } }));
    assert_redirected(&w.node(&w.tsc(), &["--noEmit"], Run { preload: Some(&tsc_rs_only), ..w.in_project() }), "--noEmit");
    for engine in [json!("tsgo"), json!(7), Value::Null, json!({ "id": "tsrs" })] {
        w.enable(json!({ "engine": engine, "tsrs": { "current": current(TSRS_VERSION) } }));
        let result = w.node(&w.tsc(), &["--noEmit"], Run { preload: Some(&tsrs_default), ..w.in_project() });
        assert_eq!(result.stdout_text(), "tsrs --noEmit --checkers 4\n", "{engine}");
    }
}

/// arguments that choose the checkers, and build mode, are passed as they are
#[rt::test]
async fn checker_arguments_and_build_mode_pass_as_they_are() {
    let (w, ..) = World::with_engines().await;
    w.enable(json!({ "engine": "tsrs", "tsrs": { "current": current(TSRS_VERSION) } }));
    for args in [
        &["-p", "tsconfig.json", "--checkers", "2"][..],
        &["--Checkers", "8"],
        &["--singleThreaded"],
        &["--noEmit", "--SINGLETHREADED"],
        &["-b"],
        &["-b", "tsconfig.json", "--verbose"],
        &["--build", "packages/a"],
        &["-B", "tsconfig.json"],
    ] {
        assert_eq!(w.run_tsc(args).stdout_text(), format!("tsrs {}\n", args.join(" ")));
    }
    // Not build mode when -b is not the first argument (tsc requires it first).
    assert_eq!(w.run_tsc(&["--noEmit", "-b"]).stdout_text(), "tsrs --noEmit -b --checkers 4\n");
}

/// tsrs with nothing installed runs the real tsc silently; a missing binary says so once
#[rt::test]
async fn tsrs_with_nothing_installed_runs_the_real_tsc() {
    let (w, ..) = World::with_engines().await;
    w.enable(json!({ "engine": "tsrs" }));
    let none = w.run_tsc(&["--noEmit"]);
    assert_eq!(none.stderr_text(), "");
    assert_real_tsc(&none, "--noEmit");
    w.enable(json!({ "engine": "tsrs", "tsrs": { "current": current("0.99.0") } }));
    let missing = w.run_tsc(&["--noEmit"]);
    assert_eq!(missing.stderr_text(), "orquester: tsrs failed to start (ENOENT); running tsc\n");
    assert_real_tsc(&missing, "--noEmit");
    for tsrs in [json!("on"), json!([]), json!({ "current": "x" }), json!({ "current": { "version": "../0.7.0" } })] {
        w.enable(json!({ "engine": "tsrs", "tsrs": tsrs }));
        let result = w.run_tsc(&[]);
        assert_eq!(result.stderr_text(), "", "{tsrs}");
        assert_real_tsc(&result, "");
    }
}

// falls back to the real tsc

/// when the current version's binary is missing, with one stderr line
#[rt::test]
async fn falls_back_when_the_binary_is_missing() {
    let w = World::new().await;
    w.enable(json!({ "current": current("9.9.9") }));
    let result = w.run_tsc(&["--noEmit"]);
    assert_eq!(result.stderr_text(), "orquester: tsc-rs failed to start (ENOENT); running tsc\n");
    assert_real_tsc(&result, "--noEmit");
}

/// when the binary cannot be executed, with one stderr line
#[rt::test]
async fn falls_back_when_the_binary_cannot_be_executed() {
    let w = World::new().await;
    put(&w.tsc_rs("0.0.1"), STUB_TSC_RS, 0o644);
    w.enable(json!({ "current": current("0.0.1") }));
    let result = w.run_tsc(&["--noEmit"]);
    assert_eq!(result.stderr_text(), "orquester: tsc-rs failed to start (EACCES); running tsc\n");
    assert_real_tsc(&result, "--noEmit");
}

/// when tsc-rs passes the pre-check but fails to start, from bin/tsc and lib/tsc.js
#[rt::test]
async fn falls_back_when_the_binary_fails_to_start() {
    let w = World::new().await;
    // Executable, but its interpreter does not exist: only the spawn itself fails.
    put(&w.tsc_rs("0.0.2"), "#!/nonexistent/interpreter\n", 0o755);
    w.enable(json!({ "current": current("0.0.2") }));
    for entry in ["bin/tsc", "lib/tsc.js"] {
        let result = w.node(&format!("{}/node_modules/typescript/{entry}", w.enabled_project), &["--noEmit"], w.in_project());
        assert_eq!(result.stderr_text(), "orquester: tsc-rs failed to start (ENOENT); running tsc\n", "{entry}");
        assert_real_tsc(&result, "--noEmit");
    }
}

/// when nothing is installed yet
#[rt::test]
async fn falls_back_when_nothing_is_installed() {
    let w = World::new().await;
    w.record(json!({ "enabled": true }));
    let result = w.run_tsc(&[]);
    assert_eq!(result.stderr_text(), "");
    assert_real_tsc(&result, "");
}

/// when plugins.json is corrupt or missing
#[rt::test]
async fn falls_back_when_plugins_json_is_corrupt_or_missing() {
    let w = World::new().await;
    w.write_state("{ not json");
    let corrupt = w.run_tsc(&[]);
    assert_eq!(corrupt.stderr_text(), "");
    assert_real_tsc(&corrupt, "");
    sync::unlink(&plugins_config_path(&w.appdir)).unwrap();
    let missing = w.run_tsc(&[]);
    assert_eq!(missing.stderr_text(), "");
    assert_real_tsc(&missing, "");
}

/// when plugins.json has the wrong shapes
#[rt::test]
async fn falls_back_on_wrong_shapes() {
    let w = World::new().await;
    for state in [
        json!({ "plugins": { "ts-rust": { "enabled": "true", "current": { "version": VERSION } } } }),
        json!({ "plugins": { "ts-rust": { "enabled": 1, "current": { "version": VERSION } } } }),
        json!({ "plugins": { "ts-rust": { "enabled": true, "current": { "version": 7 } } } }),
        json!({ "plugins": { "ts-rust": "on" } }),
        json!({ "plugins": null }),
        json!([]),
    ] {
        w.write_state(&json::stringify(&state));
        let result = w.run_tsc(&[]);
        assert_eq!(result.stderr_text(), "", "{state}");
        assert_real_tsc(&result, "");
    }
}

/// when the version string could leave the versions dir
#[rt::test]
async fn falls_back_when_the_version_could_escape() {
    let w = World::new().await;
    // A binary the unsafe version would reach if it were joined as is.
    put(&path::join(&[&ts_rust_plugin_dir(&w.appdir), VERSION, "tsc"]), STUB_TSC_RS, 0o755);
    for version in ["../0.7.0", "..", "a/b", "a\\b", ".hidden", ""] {
        w.enable(json!({ "current": current(version) }));
        let result = w.run_tsc(&[]);
        assert_eq!(result.stderr_text(), "", "{version}");
        assert_real_tsc(&result, "");
    }
}
