//! Which `libtranscribe` to load: `TRANSCRIBE_LIBRARY`, else the installed platform package.
use crate::errors::error;
use crate::ffi::{OUR_VERSION, PUBLIC_HEADER_HASH, base_version};
use rt_core::{Error, Result, env, npm};
use serde_json::Value;
use std::path::{Path, PathBuf};

const LIB_NAME: &str = if cfg!(target_os = "macos") { "libtranscribe.dylib" } else { "libtranscribe.so" };

pub(crate) struct Resolved {
    pub library_path: PathBuf,
    /// Holds the library and its backend modules.
    pub artifact_dir: PathBuf,
    /// What the package was built with.
    pub backends: Vec<String>,
}

/// The directory holding the native library and its backend modules, found without loading it:
/// that of `TRANSCRIBE_LIBRARY`, else the installed `@transcribe-cpp/<platform>` package.
pub fn artifact_dir() -> Result<String> {
    Ok(resolve_library()?.artifact_dir.to_string_lossy().into_owned())
}

pub(crate) fn resolve_library() -> Result<Resolved> {
    if let Some(path) = env::truthy("TRANSCRIBE_LIBRARY") {
        let library_path = PathBuf::from(&path);
        if !library_path.exists() {
            return Err(error("TranscribeError", format!("TRANSCRIBE_LIBRARY points at a missing file: {path}")));
        }
        let artifact_dir = match library_path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_owned(),
            _ => ".".into(),
        };
        return Ok(Resolved { library_path, artifact_dir, backends: Vec::new() });
    }
    for tuple in preferred_tuples() {
        let provider = format!("@transcribe-cpp/{tuple}");
        if let Some(dir) = provider_dir(&provider) {
            return resolve_provider(dir, &provider);
        }
    }
    Err(error(
        "BackendError",
        format!(
            "No transcribe.cpp native library found: {} Alternatively set TRANSCRIBE_LIBRARY, run `npm run build:native` to build \
             from source, or build the shared library (build-shared/src/{LIB_NAME}).",
            diagnose_missing_provider()
        ),
    ))
}

/// The package `transcribe-cpp` would load, or the platform package installed on its own.
fn provider_dir(provider: &str) -> Option<PathBuf> {
    npm::package_dir("transcribe-cpp").and_then(|dir| npm::package_dir_from(&dir, provider)).or_else(|| npm::package_dir(provider))
}

/// A mismatch is an error, not a reason to try the next package.
pub(crate) fn resolve_provider(dir: PathBuf, provider: &str) -> Result<Resolved> {
    let contract = validate_contract(&dir, provider)?;
    let library_path = dir.join(LIB_NAME);
    if !library_path.exists() {
        let text = format!(
            "provider {provider} at {} is missing {LIB_NAME} — the package is partially installed. Delete node_modules and reinstall.",
            dir.display()
        );
        return Err(error("BackendError", text));
    }
    let backends = contract["backends"].as_array().into_iter().flatten().filter_map(|b| b.as_str().map(str::to_owned)).collect();
    Ok(Resolved { library_path, artifact_dir: dir, backends })
}

fn validate_contract(dir: &Path, provider: &str) -> Result<Value> {
    let file = dir.join("contract.json");
    let path = file.to_string_lossy();
    let read = std::fs::read(&file).map_err(|e| rt_core::error::system_error(e.raw_os_error().unwrap_or(libc::EIO), "open", Some(&path), None));
    let contract: Result<Value> = read.and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| Error::named("SyntaxError", e.to_string())));
    let contract = contract.map_err(|e| error("BackendError", format!("provider {provider} is missing a readable contract.json at {path}: {e}")))?;
    if contract["header_hash"] != PUBLIC_HEADER_HASH {
        let hash = contract["header_hash"].as_str().unwrap_or("undefined");
        let text = format!(
            "provider {provider} was built against header hash {hash} but this binding expects {PUBLIC_HEADER_HASH}. Reinstall matching packages."
        );
        return Err(error("AbiError", text));
    }
    if let Some(version) = contract["version"].as_str().filter(|v| !v.is_empty() && base_version(v) != OUR_VERSION) {
        let text = format!("provider {provider} is version {version} but this binding is {OUR_VERSION}. Pre-1.0 requires an exact base-version match.");
        return Err(error("VersionMismatch", text));
    }
    Ok(contract)
}

/// Node's names for this platform.
fn platform() -> (&'static str, &'static str) {
    let platform = if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    (platform, arch)
}
fn platform_tuple() -> Option<&'static str> {
    match platform() {
        ("darwin", "arm64") => Some("darwin-arm64-metal"),
        ("darwin", "x64") => Some("darwin-x64-cpu"),
        ("linux", "x64") => Some("linux-x64-cpu-vulkan"),
        ("linux", "arm64") => Some("linux-arm64-cpu-vulkan"),
        _ => None,
    }
}
/// The opt-in CUDA package holds everything the default one does, so it goes first where it exists.
fn preferred_tuples() -> Vec<&'static str> {
    let cuda = (platform() == ("linux", "x64")).then_some("linux-x64-cuda");
    cuda.into_iter().chain(platform_tuple()).collect()
}

/// Tells a package never installed from one npm believes it installed.
fn diagnose_missing_provider() -> String {
    let Some(tuple) = platform_tuple() else {
        let (platform, arch) = platform();
        return format!("no prebuilt @transcribe-cpp provider exists for {platform}-{arch}.");
    };
    let provider = format!("@transcribe-cpp/{tuple}");
    let package = npm::package_dir("transcribe-cpp").unwrap_or_default();
    for node_modules in package.ancestors().map(|d| if d.ends_with("node_modules") { d.to_owned() } else { d.join("node_modules") }) {
        let hidden = std::fs::read(node_modules.join(".package-lock.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let recorded = hidden.is_some_and(|h| h["packages"].get(format!("node_modules/{provider}")).is_some());
        if recorded || node_modules.join(&provider).exists() {
            return format!(
                "{provider}@{OUR_VERSION} under {} is partially installed — its files are missing even though the install recorded it as \
                 complete (typically an interrupted download of this large optional dependency). A plain `npm install` will NOT repair \
                 this; delete node_modules and reinstall.",
                node_modules.display()
            );
        }
    }
    format!(
        "{provider}@{OUR_VERSION} is not installed. It is an optional dependency of transcribe-cpp, and package managers skip optional \
         dependencies silently when they are disabled or a download fails; reinstall with `npm install --include=optional`."
    )
}
