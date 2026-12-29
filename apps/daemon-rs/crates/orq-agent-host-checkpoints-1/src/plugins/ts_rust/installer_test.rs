//! Port of apps/daemon/src/plugins/ts-rust/installer.test.ts
//!
//! The engine installer against an in-memory registry and tarballs built on the spot (`../testing.rs`): resolve, verify, extract, smoke-test,
//! switch, prune. tsc-rs unless a test says otherwise.
use super::*;
use crate::plugins::testing::{FakeRegistry, PublishOptions, fake_registry, publish};
use rt::abort::AbortController;
use rt::fetch::{Response, ResponseInit, fetch_fn, override_fetch};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;

const PKG: &str = "@tsc-rs/linux-x64";
const TSRS_PKG: &str = "@tsrs/linux-x64-gnu";
/// tsrs's version scheme: its own semver, then the TypeScript build it ports.
const TSRS_VERSION: &str = "0.16.0-ts7.1.0-dev.20260929";

struct Setup {
    root: TempDir,
    plugin_dir: String,
    registry: FakeRegistry,
}
fn setup() -> Setup {
    let root = temp_dir("orq-ts-rust-installer-");
    Setup { plugin_dir: root.join("plugins/ts-rust"), root, registry: fake_registry(None, None) }
}

fn env(entries: &[(&str, &str)]) -> Env {
    entries.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}
fn options(env: Env, signal: AbortSignal) -> InstallTsRustOptions {
    InstallTsRustOptions { platform: Some("linux".to_owned()), env, signal }
}
async fn resolve(fetch_json: &FetchJson) -> Result<TsRustRelease> {
    resolve_ts_rust_release(&TSC_RS_ENGINE, PKG, fetch_json, AbortSignal::never(), None).await
}
async fn install_with(plugin_dir: &str, registry: &FakeRegistry, env: Env) -> Result<PluginInstalledVersion> {
    let package = if registry.engine.id == TsCheckerEngine::Tsrs { TSRS_PKG } else { PKG };
    let deps = registry.deps();
    let release = resolve_ts_rust_release(registry.engine, package, &deps.fetch_json, AbortSignal::never(), None).await?;
    install_ts_rust_release(registry.engine, plugin_dir, &release, &deps, options(env, AbortSignal::never())).await
}
async fn install(plugin_dir: &str, registry: &FakeRegistry) -> Result<PluginInstalledVersion> {
    install_with(plugin_dir, registry, Env::default()).await
}

#[track_caller]
fn fails_at<T: std::fmt::Debug>(result: Result<T>, step: TsRustInstallStep, message: &str) {
    let error = result.unwrap_err();
    let error = error.downcast_ref::<TsRustInstallError>().unwrap_or_else(|| panic!("expected a TsRustInstallError, got {error}"));
    assert_eq!(error.step, step);
    assert!(error.message.contains(message), "{}", error.message);
}

fn listing(dir: &str) -> Vec<String> {
    let mut names = fs::sync::readdir(dir).unwrap_or_default();
    names.sort();
    names
}
const NOTHING: [&str; 0] = [];

/// tsc-rs platform packages: linux, darwin and win32 on x64 and arm64; nothing else
#[test]
fn tsc_rs_platform_packages() {
    for (platform, arch, expected) in [
        ("linux", "x64", Some("@tsc-rs/linux-x64")),
        ("linux", "arm64", Some("@tsc-rs/linux-arm64")),
        ("darwin", "arm64", Some("@tsc-rs/darwin-arm64")),
        ("darwin", "x64", Some("@tsc-rs/darwin-x64")),
        ("win32", "x64", Some("@tsc-rs/win32-x64")),
        ("win32", "arm64", Some("@tsc-rs/win32-arm64")),
        ("freebsd", "x64", None),
        ("linux", "ia32", None),
        ("linux", "riscv64", None),
    ] {
        assert_eq!(TSC_RS_ENGINE.platform_package(platform, arch, HostLibc::Glibc).as_deref(), expected, "{platform}-{arch}");
    }
    assert_eq!(TSC_RS_ENGINE.platform_package("linux", "x64", HostLibc::Musl).as_deref(), Some("@tsc-rs/linux-x64"));
    assert_eq!(TSC_RS_ENGINE.binary_name("win32"), "tsc.exe");
    assert_eq!(TSC_RS_ENGINE.binary_name("linux"), "tsc");
    assert_eq!(ts_rust_binary_path(&TSC_RS_ENGINE, "/p", "0.7.0", Some("win32")), "/p/versions/0.7.0/tsc.exe");
}

/// tsrs platform packages: linux by libc on x64 and arm64, and Apple Silicon; no Windows, no Intel Mac
#[test]
fn tsrs_platform_packages() {
    for (platform, arch, libc, expected) in [
        ("linux", "x64", HostLibc::Glibc, Some("@tsrs/linux-x64-gnu")),
        ("linux", "x64", HostLibc::Musl, Some("@tsrs/linux-x64-musl")),
        ("linux", "arm64", HostLibc::Glibc, Some("@tsrs/linux-arm64-gnu")),
        ("linux", "arm64", HostLibc::Musl, Some("@tsrs/linux-arm64-musl")),
        ("darwin", "arm64", HostLibc::Glibc, Some("@tsrs/darwin-arm64")),
        ("darwin", "x64", HostLibc::Glibc, None),
        ("win32", "x64", HostLibc::Glibc, None),
        ("win32", "arm64", HostLibc::Glibc, None),
        ("linux", "ia32", HostLibc::Glibc, None),
        ("freebsd", "x64", HostLibc::Glibc, None),
    ] {
        assert_eq!(TSRS_ENGINE.platform_package(platform, arch, libc).as_deref(), expected, "{platform}-{arch}-{libc}");
    }
    assert_eq!(TSRS_ENGINE.binary_name("linux"), "tsrs");
    let binary = ts_rust_binary_path(&TSRS_ENGINE, "/p/tsrs", TSRS_VERSION, Some("linux"));
    assert_eq!(binary, format!("/p/tsrs/versions/{TSRS_VERSION}/tsrs"));
    // The host's own C library reads as one of the two; a glibc build runs on a glibc host.
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        assert_eq!(detect_host_libc(), HostLibc::Glibc);
    }
}

/// a registry answer that is not a plain version, or has no sha512, is refused at the registry step
#[rt::test]
async fn a_bad_registry_answer_is_refused() {
    let Setup { registry, .. } = setup();
    registry.latest.replace("../../evil".to_owned());
    fails_at(resolve(&registry.deps().fetch_json).await, TsRustInstallStep::Registry, "no valid tsc-rs version");

    let answering = |tarball: &'static str, integrity: &'static str| -> FetchJson {
        Rc::new(move |url, _| {
            let answer = if url.ends_with("/latest") {
                json!({ "version": "0.7.0" })
            } else {
                json!({ "version": "0.7.0", "dist": { "tarball": tarball, "integrity": integrity } })
            };
            Box::pin(async move { Ok(answer) })
        })
    };
    let sha1_only = answering("https://registry.npmjs.org/x.tgz", "sha1-abc=");
    fails_at(resolve(&sha1_only).await, TsRustInstallStep::Registry, "no sha512 integrity");
    let plain_http = answering("http://registry.npmjs.org/x.tgz", "sha512-abc=");
    fails_at(resolve(&plain_http).await, TsRustInstallStep::Registry, "no https tarball");

    registry.fail_with.replace(Some("getaddrinfo ENOTFOUND registry.npmjs.org".to_owned()));
    fails_at(resolve(&registry.deps().fetch_json).await, TsRustInstallStep::Registry, "ENOTFOUND");
}

/// an install puts the whole lib dir at versions/<version>, the binary executable, and leaves no staging
#[rt::test]
async fn an_install_puts_the_lib_dir_in_versions() {
    let Setup { root, plugin_dir, registry } = setup();
    publish(&registry, &root, "0.7.0", PublishOptions::default()).await.unwrap();
    registry.latest.replace("0.7.0".to_owned());

    let installed = install(&plugin_dir, &registry).await.unwrap();
    let integrity = registry.releases.borrow()["0.7.0"].tarball.integrity.clone();
    let expected = PluginInstalledVersion {
        version: "0.7.0".to_owned(),
        integrity,
        installed_at: "2026-10-14T12:00:00.000Z".to_owned(),
        ..Default::default()
    };
    assert_eq!(installed, expected);
    let binary = ts_rust_binary_path(&TSC_RS_ENGINE, &plugin_dir, "0.7.0", Some("linux"));
    assert_eq!(fs::sync::stat(&binary).unwrap().mode & 0o777, 0o755);
    let lib = path::join(&[&ts_rust_versions_dir(&plugin_dir), "0.7.0", "lib.d.ts"]);
    assert_eq!(fs::sync::read_file_to_string(&lib).unwrap(), "// lib for 0.7.0\n");
    assert_eq!(listing(&ts_rust_staging_dir(&plugin_dir)), NOTHING);
}

/// tsrs: an install puts the whole package at versions/<version>, the binary beside its lib .d.ts files
#[rt::test]
async fn tsrs_an_install_puts_the_whole_package_in_versions() {
    let root = temp_dir("orq-ts-rust-installer-");
    let engine_dir = root.join("plugins/ts-rust/tsrs");
    let registry = fake_registry(Some(&TSRS_ENGINE), None);
    publish(&registry, &root, TSRS_VERSION, PublishOptions::default()).await.unwrap();
    registry.latest.replace(TSRS_VERSION.to_owned());
    let smoked: Rc<RefCell<Vec<String>>> = Rc::default();
    let (smoke, seen) = (registry.deps().run_smoke_test, smoked.clone());
    registry.deps.borrow_mut().run_smoke_test = Rc::new(move |binary, options| {
        seen.borrow_mut().push(binary.clone());
        smoke(binary, options)
    });

    let installed = install(&engine_dir, &registry).await.unwrap();
    assert_eq!(installed.version, TSRS_VERSION);
    assert_eq!(installed.integrity, registry.releases.borrow()[TSRS_VERSION].tarball.integrity);
    assert_eq!(installed.installed_at, "2026-10-14T12:00:00.000Z");
    let dir = path::join(&[&ts_rust_versions_dir(&engine_dir), TSRS_VERSION]);
    assert_eq!(listing(&dir), ["LICENSE", "lib.d.ts", "package.json", "tsrs"]);
    let binary = ts_rust_binary_path(&TSRS_ENGINE, &engine_dir, TSRS_VERSION, Some("linux"));
    assert_eq!(fs::sync::stat(&binary).unwrap().mode & 0o777, 0o755);
    let lib = fs::sync::read_file_to_string(&path::join(&[&dir, "lib.d.ts"])).unwrap();
    assert_eq!(lib, format!("// lib for {TSRS_VERSION}\n"));
    assert_eq!(smoked.borrow().len(), 1, "the binary was smoke-tested before the switch");
    assert_eq!(listing(&ts_rust_staging_dir(&engine_dir)), NOTHING);
}

/// bad integrity stops before extracting: versions/ untouched, staging removed
#[rt::test]
async fn bad_integrity_stops_before_extracting() {
    let Setup { root, plugin_dir, registry } = setup();
    publish(&registry, &root, "0.7.0", PublishOptions::default()).await.unwrap();
    let claimed = PublishOptions { claimed_integrity: Some(format!("sha512-{}", rt::base64::encode([0u8; 64]))), ..Default::default() };
    publish(&registry, &root, "0.8.0", claimed).await.unwrap();
    registry.latest.replace("0.7.0".to_owned());
    install(&plugin_dir, &registry).await.unwrap();

    registry.latest.replace("0.8.0".to_owned());
    fails_at(install(&plugin_dir, &registry).await, TsRustInstallStep::Integrity, "does not match");
    assert_eq!(listing(&ts_rust_versions_dir(&plugin_dir)), ["0.7.0"]);
    assert_eq!(listing(&ts_rust_staging_dir(&plugin_dir)), NOTHING);
}

/// a failing download is reported at the download step
#[rt::test]
async fn a_failing_download_is_reported_at_its_step() {
    let Setup { root: _root, plugin_dir, registry } = setup();
    let release = TsRustRelease {
        version: "0.7.0".to_owned(),
        tarball: "https://registry.npmjs.org/gone.tgz".to_owned(),
        integrity: "sha512-AAAA".to_owned(),
    };
    let options = options(Env::default(), AbortSignal::never());
    let failed = install_ts_rust_release(&TSC_RS_ENGINE, &plugin_dir, &release, &registry.deps(), options).await;
    fails_at(failed, TsRustInstallStep::Download, "HTTP 404");
    assert_eq!(listing(&ts_rust_versions_dir(&plugin_dir)), NOTHING);
    assert_eq!(listing(&ts_rust_staging_dir(&plugin_dir)), NOTHING);
}

/// a package without lib/tsc fails at the extract step
#[rt::test]
async fn a_package_without_the_binary_fails_at_extract() {
    let Setup { root, plugin_dir, registry } = setup();
    publish(&registry, &root, "0.7.0", PublishOptions { no_binary: true, ..Default::default() }).await.unwrap();
    registry.latest.replace("0.7.0".to_owned());
    fails_at(install(&plugin_dir, &registry).await, TsRustInstallStep::Extract, "no lib/tsc");
    assert_eq!(listing(&ts_rust_versions_dir(&plugin_dir)), NOTHING);
}

/// the smoke test must exit 0 and print a Version line
#[rt::test]
async fn the_smoke_test_must_exit_0_and_print_a_version() {
    let Setup { root, plugin_dir, registry } = setup();
    let script = |script: &str| PublishOptions { script: Some(script.to_owned()), ..Default::default() };
    publish(&registry, &root, "0.7.0", script("#!/bin/sh\necho 'Version 7.1.0-dev'\nexit 3\n")).await.unwrap();
    publish(&registry, &root, "0.8.0", script("#!/bin/sh\necho 'tsc 5.9.3'\n")).await.unwrap();

    registry.latest.replace("0.7.0".to_owned());
    fails_at(install(&plugin_dir, &registry).await, TsRustInstallStep::SmokeTest, "exited with code 3");
    registry.latest.replace("0.8.0".to_owned());
    fails_at(install(&plugin_dir, &registry).await, TsRustInstallStep::SmokeTest, "no version line");
    assert_eq!(listing(&ts_rust_versions_dir(&plugin_dir)), NOTHING);
    assert_eq!(listing(&ts_rust_staging_dir(&plugin_dir)), NOTHING);
}

/// the smoke test runs with the daemon env minus ORQUESTER_* and a bounded timeout
#[rt::test]
async fn the_smoke_test_env_and_timeout() {
    let Setup { root, plugin_dir, registry } = setup();
    publish(&registry, &root, "0.7.0", PublishOptions::default()).await.unwrap();
    registry.latest.replace("0.7.0".to_owned());
    let seen: Rc<RefCell<Vec<SmokeTestOptions>>> = Rc::default();
    let seen_by_runner = seen.clone();
    registry.deps.borrow_mut().run_smoke_test = Rc::new(move |_, options| {
        seen_by_runner.borrow_mut().push(options);
        Box::pin(async { Ok(SmokeTestResult { timed_out: true, ..Default::default() }) })
    });

    let daemon_env = env(&[("PATH", "/usr/bin"), ("ORQUESTER_APPDIR", "/srv/orq"), ("ORQUESTER_HTTP_PASSWORD", "x")]);
    let failed = install_with(&plugin_dir, &registry, daemon_env).await;
    fails_at(failed, TsRustInstallStep::SmokeTest, "did not finish within 30s");
    assert_eq!(seen.borrow()[0].env, env(&[("PATH", "/usr/bin")]));
    assert_eq!(seen.borrow()[0].timeout_ms, 30_000);
    assert_eq!(listing(&ts_rust_versions_dir(&plugin_dir)), NOTHING);
    let kept = smoke_test_env(&env(&[("A", "1"), ("ORQUESTER_X", "2"), ("orquester_y", "3")]));
    assert_eq!(kept, env(&[("A", "1"), ("orquester_y", "3")]));
}

/// a leftover dir of the same version is replaced, other versions stay
#[rt::test]
async fn a_leftover_dir_of_the_same_version_is_replaced() {
    let Setup { root, plugin_dir, registry } = setup();
    publish(&registry, &root, "0.7.0", PublishOptions::default()).await.unwrap();
    root.write("plugins/ts-rust/versions/0.7.0/stale.txt", "old");
    let versions = ts_rust_versions_dir(&plugin_dir);
    fs::sync::mkdir(&path::join(&[&versions, "0.6.0"]), MkdirOptions::RECURSIVE).unwrap();
    registry.latest.replace("0.7.0".to_owned());

    install(&plugin_dir, &registry).await.unwrap();
    assert_eq!(listing(&path::join(&[&versions, "0.7.0"])), ["lib.d.ts", "tsc"]);
    assert_eq!(listing(&versions), ["0.6.0", "0.7.0"]);
}

/// pruning keeps only the named versions
#[rt::test]
async fn pruning_keeps_only_the_named_versions() {
    let Setup { root: _root, plugin_dir, .. } = setup();
    let versions = ts_rust_versions_dir(&plugin_dir);
    for version in ["0.6.0", "0.7.0", "0.8.0"] {
        fs::sync::mkdir(&path::join(&[&versions, version]), MkdirOptions::RECURSIVE).unwrap();
    }
    prune_ts_rust_versions(&plugin_dir, &["0.8.0".to_owned(), "0.7.0".to_owned()]).await.unwrap();
    assert_eq!(listing(&versions), ["0.7.0", "0.8.0"]);
    // No versions dir at all is fine.
    prune_ts_rust_versions(&path::join(&[&plugin_dir, "missing"]), &[]).await.unwrap();
}

/// a cancelled install reports cancelled and leaves nothing behind
#[rt::test]
async fn a_cancelled_install_leaves_nothing_behind() {
    let Setup { root, plugin_dir, registry } = setup();
    publish(&registry, &root, "0.7.0", PublishOptions::default()).await.unwrap();
    registry.latest.replace("0.7.0".to_owned());
    let release = resolve(&registry.deps().fetch_json).await.unwrap();
    let abort = AbortController::new();
    let signal = abort.signal();
    registry.deps.borrow_mut().fetch_tarball = Rc::new(move |_, _, _| {
        abort.abort();
        Box::pin(async { Err(Error::new("aborted")) })
    });
    let failed = install_ts_rust_release(&TSC_RS_ENGINE, &plugin_dir, &release, &registry.deps(), options(Env::default(), signal)).await;
    let error = failed.unwrap_err();
    let expected = TsRustInstallError::new(TsRustInstallStep::Download, "cancelled");
    assert_eq!(error.downcast_ref::<TsRustInstallError>(), Some(&expected));
    assert_eq!(listing(&ts_rust_staging_dir(&plugin_dir)), NOTHING);
}

/// runVersionCommand: output and exit code, and a binary that cannot start
#[rt::test]
async fn run_version_command_output_exit_and_missing() {
    let root = temp_dir("orq-ts-rust-run-");
    let script = |name: &str, body: &str| {
        let file = root.write(name, body);
        fs::sync::chmod(&file, 0o755).unwrap();
        file
    };
    let options = SmokeTestOptions {
        cwd: root.path().to_owned(),
        env: env(&[("FOO", "bar"), ("PATH", &rt::process::env_var("PATH").unwrap_or_default())]),
        timeout_ms: 30_000,
        signal: AbortSignal::never(),
    };

    let printing = script("tsc", "#!/bin/sh\necho \"Version 7.1.0-dev $FOO\"\nexit 0\n");
    let printed = SmokeTestResult { exit_code: Some(0), stdout: "Version 7.1.0-dev bar\n".to_owned(), ..Default::default() };
    assert_eq!(run_version_command(&printing, options.clone()).await.unwrap(), printed);
    let failing = script("failing", "#!/bin/sh\nexit 2\n");
    let exited = SmokeTestResult { exit_code: Some(2), ..Default::default() };
    assert_eq!(run_version_command(&failing, options.clone()).await.unwrap(), exited);
    let missing = run_version_command(&root.join("missing"), options).await.unwrap();
    assert_eq!(missing.spawn_error.as_deref(), Some("ENOENT"));
}

/// Not in TS: the registry access itself, over a replaced global fetch.
#[rt::test]
async fn the_default_deps_over_the_global_fetch() {
    let root = temp_dir("orq-ts-rust-fetch-");
    let deps = default_ts_rust_installer_deps();
    let _fetch = override_fetch(fetch_fn(async |url: String, _| match url.as_str() {
        "https://r/json" => Response::from_json(&json!({ "version": "1.0.0" }), ()),
        "https://r/tgz" => Response::new("bytes", ()),
        _ => Response::new("gone", ResponseInit { status: 404, ..Default::default() }),
    }));
    let json = (deps.fetch_json)("https://r/json".to_owned(), AbortSignal::never()).await.unwrap();
    assert_eq!(json, json!({ "version": "1.0.0" }));
    let dest = root.join("package.tgz");
    (deps.fetch_tarball)("https://r/tgz".to_owned(), dest.clone(), AbortSignal::never()).await.unwrap();
    assert_eq!(fs::sync::read_file_to_string(&dest).unwrap(), "bytes");
    assert_eq!(fs::sync::stat(&dest).unwrap().mode & 0o777, 0o600);
    let missing = (deps.fetch_json)("https://r/x".to_owned(), AbortSignal::never()).await.unwrap_err();
    assert_eq!(missing.message(), "HTTP 404 from https://r/x");
    let missing = (deps.fetch_tarball)("https://r/x".to_owned(), dest, AbortSignal::never()).await.unwrap_err();
    assert_eq!(missing.message(), "HTTP 404 from https://r/x");
}
