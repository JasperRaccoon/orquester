//! Port of apps/daemon/src/plugins/testing.ts
//!
//! Test support for the plugin tests: engine platform tarballs built on the spot in the real layouts (tsc-rs: `package/lib/tsc` beside its lib
//! .d.ts files; tsrs: `package/tsrs` beside them), with a shell script for the binary, and in-memory npm registries serving them. Nothing here
//! touches the network.
use super::ts_rust::installer::{PerEngine, TsCheckerEngineSpec, TsRustInstallerDeps};
use indexmap::IndexMap;
use rt::Result;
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
    todo!()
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
    todo!()
}

/// One installer deps over several engines' registries: each request goes to the registry of the package it names, through that registry's
/// `deps` as they are at call time (so a test may swap one registry's functions). Panics without a registry.
pub fn combined_registry_deps(registries: &[FakeRegistry]) -> TsRustInstallerDeps {
    todo!()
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
    todo!()
}

/// A new directory under the system's temporary one. The caller removes it.
pub async fn temp_root(prefix: &str) -> Result<String> {
    todo!()
}
