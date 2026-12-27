//! Port of apps/daemon/src/plugins/testing.ts
//!
//! Test support for the plugin tests: engine platform tarballs built on the spot in the real layouts (tsc-rs: `package/lib/tsc` beside its lib
//! .d.ts files; tsrs: `package/tsrs` beside them), with a shell script for the binary, and in-memory npm registries serving them. Nothing here
//! touches the network.
use super::ts_rust::installer::{
    NPM_REGISTRY, PerEngine, TSC_RS_ENGINE, TsCheckerEngineSpec, TsRustInstallerDeps, run_version_command, sha512_base64,
};
use indexmap::IndexMap;
use rt::date::Date;
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::process::{ExecFileOptions, exec_file};
use rt::{Error, Result, crypto, json, os, path, uri};
use serde_json::json;
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// The platform package each engine's fake registry serves: this host's on linux-x64 glibc.
pub static FIXTURE_PLATFORM_PACKAGES: PerEngine<&str> = PerEngine { tsrs: "@tsrs/linux-x64-gnu", tsc_rs: "@tsc-rs/linux-x64" };

/// A platform tarball on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FixtureTarball {
    pub tgz: String,
    /// `sha512-<base64>` of the tarball, as the registry's `dist.integrity`.
    pub integrity: String,
}

/// Options of [`make_ts_rust_tarball`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FixtureOptions {
    /// The binary's script body; default prints `Version 7.1.0-dev (<engine> <version>)` and exits 0.
    pub script: Option<String>,
    /// Leave the binary out of the package.
    pub no_binary: bool,
}

/// A platform tarball of `engine` (default tsc-rs) for `version`, built under `dir`.
pub async fn make_ts_rust_tarball(dir: &str, version: &str, options: FixtureOptions, engine: Option<&TsCheckerEngineSpec>) -> Result<FixtureTarball> {
    let engine = engine.unwrap_or(&TSC_RS_ENGINE);
    let id = engine.id;
    let src = fs::mkdtemp(&path::join(&[dir, &format!("src-{id}-{version}-")])).await?;
    let package = path::join(&[&src, "package"]);
    let bin_dir = path::join(&[&src, engine.package_dir]);
    fs::mkdir(&bin_dir, MkdirOptions::RECURSIVE).await?;
    let manifest = json::stringify(&json!({ "name": format!("fixture-{id}"), "version": version }));
    fs::write_file(&path::join(&[&package, "package.json"]), manifest).await?;
    fs::write_file(&path::join(&[&bin_dir, "lib.d.ts"]), format!("// lib for {version}\n")).await?;
    if engine.package_dir == "package" {
        fs::write_file(&path::join(&[&package, "LICENSE"]), "MIT\n").await?;
    }
    if !options.no_binary {
        let script = options.script.unwrap_or_else(|| format!("#!/bin/sh\necho \"Version 7.1.0-dev ({id} {version})\"\n"));
        // Shipped without the exec bit: the installer must chmod it.
        fs::write_file_with(&path::join(&[&bin_dir, engine.binary_name("linux")]), script, WriteFileOptions::new().mode(0o644)).await?;
    }
    let tgz = path::join(&[dir, &format!("{id}-{version}-{}-{}.tgz", rt::date::now(), crypto::random_hex(6))]);
    exec_file("tar", &["-czf", &tgz, "-C", &src, "package"], ExecFileOptions::default()).await?;
    let integrity = format!("sha512-{}", sha512_base64(&tgz).await?);
    Ok(FixtureTarball { tgz, integrity })
}

/// One published release of a [`FakeRegistry`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeRelease {
    pub tarball: FixtureTarball,
    /// Overrides what the registry claims.
    pub claimed_integrity: Option<String>,
}
impl From<FixtureTarball> for FakeRelease {
    fn from(tarball: FixtureTarball) -> Self {
        Self { tarball, claimed_integrity: None }
    }
}

/// What was asked of a [`FakeRegistry`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeRegistryCalls {
    pub latest: i64,
    pub meta: Vec<String>,
    pub tarballs: Vec<String>,
}

/// What a [`FakeRegistry`] serves, shared with its `deps`: `registry.latest.replace("0.7.0".into())` is `registry.latest = "0.7.0"`.
pub struct FakeRegistryState {
    pub engine: &'static TsCheckerEngineSpec,
    /// The one platform package it serves.
    pub platform_package: String,
    /// The version `<main_package>/latest` answers.
    pub latest: RefCell<String>,
    /// Platform tarballs by version.
    pub releases: RefCell<IndexMap<String, FakeRelease>>,
    pub calls: RefCell<FakeRegistryCalls>,
    /// Set to make every registry request fail with this message.
    pub fail_with: RefCell<Option<String>>,
}

impl FakeRegistryState {
    /// The JSON at `url`.
    fn answer(&self, url: &str, tarball_prefix: &str) -> Result<serde_json::Value> {
        if let Some(message) = self.fail_with.borrow().as_deref().filter(|message| !message.is_empty()) {
            return Err(Error::new(message));
        }
        let main_package = self.engine.main_package;
        if url == format!("{NPM_REGISTRY}/{main_package}/latest") {
            self.calls.borrow_mut().latest += 1;
            return Ok(json!({ "name": main_package, "version": *self.latest.borrow() }));
        }
        let not_found = || Error::new(format!("HTTP 404 from {url}"));
        let prefix = format!("{NPM_REGISTRY}/{}/", self.platform_package.replacen('/', "%2f", 1));
        let version = uri::decode_uri_component(url.strip_prefix(&prefix).ok_or_else(not_found)?)?;
        self.calls.borrow_mut().meta.push(version.clone());
        let releases = self.releases.borrow();
        let release = releases.get(&version).ok_or_else(not_found)?;
        let integrity = release.claimed_integrity.as_ref().unwrap_or(&release.tarball.integrity);
        Ok(json!({
            "name": self.platform_package,
            "version": version,
            "dist": { "tarball": format!("{tarball_prefix}{version}.tgz"), "integrity": integrity },
        }))
    }
}

/// An in-memory npm registry. A clone is the same registry.
#[derive(Clone)]
pub struct FakeRegistry {
    state: Rc<FakeRegistryState>,
    /// The deps over it. A test may swap one of the functions; [`combined_registry_deps`] reads them at call time.
    pub deps: Rc<RefCell<TsRustInstallerDeps>>,
}
impl Deref for FakeRegistry {
    type Target = FakeRegistryState;
    fn deref(&self) -> &FakeRegistryState {
        &self.state
    }
}
impl FakeRegistry {
    /// `registry.deps`, as they are now.
    pub fn deps(&self) -> TsRustInstallerDeps {
        self.deps.borrow().clone()
    }
}

/// An npm registry over `releases` of one engine (default tsc-rs) and one platform package (default its [`FIXTURE_PLATFORM_PACKAGES`] one),
/// with the real smoke-test runner and a fixed clock (default `2026-10-14T12:00:00.000Z`). Any other package is a 404.
pub fn fake_registry(now: Option<&str>, engine: Option<&'static TsCheckerEngineSpec>, platform_package: Option<&str>) -> FakeRegistry {
    let now = now.unwrap_or("2026-10-14T12:00:00.000Z").to_owned();
    let engine = engine.unwrap_or(&TSC_RS_ENGINE);
    let platform_package = platform_package.unwrap_or(FIXTURE_PLATFORM_PACKAGES[engine.id]).to_owned();
    let base = platform_package.split_once('/').map_or(platform_package.as_str(), |(_, base)| base);
    let tarball_prefix = format!("https://registry.npmjs.org/{platform_package}/-/{base}-");
    let state = Rc::new(FakeRegistryState {
        engine,
        platform_package,
        latest: RefCell::new("0.0.0".to_owned()),
        releases: RefCell::default(),
        calls: RefCell::default(),
        fail_with: RefCell::default(),
    });
    let (json_state, json_prefix) = (state.clone(), tarball_prefix.clone());
    let tarball_state = state.clone();
    let deps = TsRustInstallerDeps {
        fetch_json: Rc::new(move |url, _| {
            let (registry, tarball_prefix) = (json_state.clone(), json_prefix.clone());
            Box::pin(async move { registry.answer(&url, &tarball_prefix) })
        }),
        fetch_tarball: Rc::new(move |url, dest, _| {
            let (registry, tarball_prefix) = (tarball_state.clone(), tarball_prefix.clone());
            Box::pin(async move {
                registry.calls.borrow_mut().tarballs.push(url.clone());
                let version = url.strip_prefix(&tarball_prefix).map(|rest| rest.strip_suffix(".tgz").unwrap_or(rest));
                let release = version.and_then(|version| registry.releases.borrow().get(version).cloned());
                let Some(release) = release else { return Err(Error::new(format!("HTTP 404 from {url}"))) };
                fs::copy_file(&release.tarball.tgz, &dest, 0).await
            })
        }),
        run_smoke_test: Rc::new(|binary, options| Box::pin(async move { run_version_command(&binary, options).await })),
        now: Rc::new(move || Date::parse(&now)),
    };
    FakeRegistry { state, deps: Rc::new(RefCell::new(deps)) }
}

/// One installer deps over several engines' registries: each request goes to the registry of the package it names, through that registry's
/// `deps` as they are at call time (so a test may swap one registry's functions). Panics without a registry.
pub fn combined_registry_deps(registries: &[FakeRegistry]) -> TsRustInstallerDeps {
    let first = registries.first().expect("no registries").clone();
    let clock = first.clone();
    let registries: Rc<[FakeRegistry]> = registries.into();
    let pick = move |url: &str| {
        let names = |registry: &&FakeRegistry| {
            url.starts_with(&format!("{NPM_REGISTRY}/{}/", registry.engine.main_package))
                || url.contains(&format!("{}/", registry.platform_package))
                || url.contains(&format!("{}/", registry.platform_package.replacen('/', "%2f", 1)))
        };
        registries.iter().find(names).map(FakeRegistry::deps).ok_or_else(|| Error::new(format!("HTTP 404 from {url}")))
    };
    let pick_tarball = pick.clone();
    TsRustInstallerDeps {
        fetch_json: Rc::new(move |url, signal| match pick(&url) {
            Ok(deps) => (deps.fetch_json)(url, signal),
            Err(error) => Box::pin(async { Err(error) }),
        }),
        fetch_tarball: Rc::new(move |url, dest, signal| match pick_tarball(&url) {
            Ok(deps) => (deps.fetch_tarball)(url, dest, signal),
            Err(error) => Box::pin(async { Err(error) }),
        }),
        run_smoke_test: Rc::new(move |binary, options| (first.deps().run_smoke_test)(binary, options)),
        now: Rc::new(move || (clock.deps().now)()),
    }
}

/// Options of [`publish`]: [`FixtureOptions`] and the integrity the registry claims.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishOptions {
    pub script: Option<String>,
    pub no_binary: bool,
    pub claimed_integrity: Option<String>,
}

/// Build a release fixture of the registry's engine under `dir` and publish it in `registry`.
pub async fn publish(registry: &FakeRegistry, dir: &str, version: &str, options: PublishOptions) -> Result<()> {
    let PublishOptions { script, no_binary, claimed_integrity } = options;
    let tarball = make_ts_rust_tarball(dir, version, FixtureOptions { script, no_binary }, Some(registry.engine)).await?;
    registry.releases.borrow_mut().insert(version.to_owned(), FakeRelease { tarball, claimed_integrity });
    Ok(())
}

/// A new directory under the system's temporary one. The caller removes it.
pub async fn temp_root(prefix: &str) -> Result<String> {
    fs::mkdtemp(&path::join(&[&os::tmpdir(), prefix])).await
}
