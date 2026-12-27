//! Port of apps/daemon/src/agent-host/support/code-stamp.ts
//!
//! The identity of the code the agent host RUNS. The host survives a deploy on purpose (§3.1), so it reports the stamp it
//! started from in `/health`; the daemon computes its own at boot; a difference is the §3.1 case-3 drain-restart.
//!
//! With an `entry`, the stamp names the STATIC import graph reachable from that TypeScript entry (relative imports and the
//! workspace packages' `exports`; a literal `import("…")` is followed too): every reached file's path and bytes,
//! `pnpm-lock.yaml` and the Node major. A specifier that resolves to nothing is skipped. Anything unreadable yields `None`,
//! and a `None` on either side never triggers a restart (the protocol version still does).
//!
//! In Rust the host runs the daemon's own binary, so without an `entry` the code IS the running executable: its bytes take the
//! place of the graph, the lockfile and the Node major (they hold the third-party code and the runtime).

use indexmap::{IndexMap, IndexSet};
use rt::fs::sync as fs;
use rt::{Result, crypto, json, path};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// How far up from the entry the workspace root (`pnpm-workspace.yaml`) is looked for.
const MAX_ROOT_HOPS: usize = 12;

struct CachedFile {
    mtime_ms: f64,
    size: i64,
    digest: String,
    specifiers: Vec<String>,
}

/// What a file's specifiers resolved to while it had this digest.
struct ResolvedTargets {
    digest: String,
    targets: Vec<String>,
}

thread_local! {
    /// A file is read again only when its mtime or size moved.
    static FILE_CACHE: RefCell<HashMap<String, Rc<CachedFile>>> = RefCell::default();
    /// By file: resolving costs a few `stat`s per edge, and the graph has thousands of edges. A target that vanished makes its
    /// read fail, and [`compute_code_stamp`] then walks again with this cleared.
    static RESOLVED_TARGETS: RefCell<HashMap<String, Rc<ResolvedTargets>>> = RefCell::default();
}

/// Every specifier `source` imports. An import spelled inside a comment or a string counts when it resolves to a file.
fn specifiers_of(source: &str) -> Vec<String> {
    // `import … from "x"`, `export … from "x"` (types included). No quote or semicolon between the keyword and `from`, so a
    // match never spans two statements or strings.
    let from = rt::re!(r#"\b(?:import|export)\b[^;'"`]*?\bfrom\s*(["'])([^"'\n]+)\1"#, "g");
    // `import "x"` (side effect) and a literal `import("x")`.
    let bare = rt::re!(r#"\bimport\s*(?:\(\s*)?(["'])([^"'\n]+)\1"#, "g");
    let found: IndexSet<&str> = [from, bare].into_iter().flat_map(|pattern| pattern.match_all(source)).filter_map(|m| m.get(2)).collect();
    found.into_iter().map(str::to_owned).collect()
}

/// The digest (and, for source, the specifiers) of a file, through the cache.
fn read_file_entry(file: &str, parse: bool) -> Result<Rc<CachedFile>> {
    let info = fs::stat(file)?;
    let cached = FILE_CACHE.with_borrow(|cache| cache.get(file).cloned());
    if let Some(cached) = cached.filter(|cached| cached.mtime_ms == info.mtime_ms() && cached.size == info.size) {
        return Ok(cached);
    }
    let (digest, specifiers) = if parse {
        let bytes = fs::read_file(file)?;
        (crypto::sha256_hex(&bytes), specifiers_of(&String::from_utf8_lossy(&bytes)))
    } else {
        (digest_of(file)?, Vec::new())
    };
    let entry = Rc::new(CachedFile { mtime_ms: info.mtime_ms(), size: info.size, digest, specifiers });
    FILE_CACHE.with_borrow_mut(|cache| cache.insert(file.to_owned(), entry.clone()));
    Ok(entry)
}

/// The sha256 of a file, read a piece at a time: the daemon's executable takes many megabytes.
fn digest_of(file: &str) -> Result<String> {
    let fd = fs::open(file, "r")?;
    let mut hash = crypto::sha256();
    let mut piece = vec![0; 1024 * 1024];
    let read = loop {
        match fs::read(fd, &mut piece, None) {
            Ok(0) => break Ok(()),
            Ok(n) => hash.push(&piece[..n]),
            Err(error) => break Err(error),
        }
    };
    fs::close(fd)?;
    read.map(|()| hash.digest_hex())
}

fn is_file(file: &str) -> Result<bool> {
    Ok(fs::stat_opt(file)?.is_some_and(|info| info.is_file()))
}

/// The file a relative specifier names: as written, a `.js` spelling's `.ts`, or with an extension or index added.
fn resolve_file(base: &str) -> Result<Option<String>> {
    let mut candidates = vec![base.to_owned()];
    if let Some(js) = rt::re!(r"\.(m|c)?js$").exec(base) {
        candidates.extend([format!("{}.{}ts", js.before(), js.str(1)), format!("{}.tsx", js.before())]);
    }
    candidates.extend([format!("{base}.ts"), format!("{base}.tsx"), path::join(&[base, "index.ts"]), path::join(&[base, "index.tsx"])]);
    for candidate in candidates {
        if is_file(&candidate)? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn find_workspace_root(from: &str) -> Option<String> {
    let mut cursor = path::dirname(from);
    for _ in 0..MAX_ROOT_HOPS {
        if fs::exists(&path::join(&[&cursor, "pnpm-workspace.yaml"])) {
            return Some(cursor);
        }
        let parent = path::dirname(&cursor);
        if parent == cursor {
            return None;
        }
        cursor = parent;
    }
    None
}

struct WorkspacePackage {
    dir: String,
    exports: Option<Value>,
    main: Option<Value>,
}

/// Every workspace package by name, from `pnpm-workspace.yaml`'s `dir/*` patterns (the only shape this repository uses).
fn workspace_packages(root: &str) -> Result<IndexMap<String, WorkspacePackage>> {
    let mut packages = IndexMap::new();
    let manifest = fs::read_file_to_string(&path::join(&[root, "pnpm-workspace.yaml"]))?;
    for line in manifest.split('\n') {
        let Some(pattern) = rt::re!(r#"^\s*-\s*["']?([^"'\s]+)\/\*["']?\s*$"#).exec(line) else { continue };
        let parent = path::join(&[root, pattern.str(1)]);
        let Ok(names) = fs::readdir(&parent) else { continue };
        for name in names {
            let dir = path::join(&[&parent, &name]);
            // Not a package (no or unreadable `package.json`): nothing imports it by name.
            let Ok(package) = fs::read_file_to_string(&path::join(&[&dir, "package.json"])).and_then(|text| json::parse(&text)) else { continue };
            if let Some(name) = json::get_str(&package, &["name"]) {
                let (exports, main) = (package.get("exports").cloned(), package.get("main").cloned());
                packages.insert(name.to_owned(), WorkspacePackage { dir, exports, main });
            }
        }
    }
    Ok(packages)
}

/// A subpath's target in a package's `exports`: a string, or a conditions object's `import`/`default`.
fn export_target<'a>(exports: Option<&'a Value>, subpath: &str) -> Option<&'a str> {
    match exports? {
        Value::String(target) => (subpath == ".").then_some(target),
        Value::Object(map) => match map.get(subpath)? {
            Value::String(target) => Some(target),
            Value::Object(conditions) => ["import", "default", "node"].iter().find_map(|key| conditions.get(*key)?.as_str()),
            _ => None,
        },
        _ => None,
    }
}

fn resolve_workspace_import(specifier: &str, packages: &IndexMap<String, WorkspacePackage>) -> Result<Option<String>> {
    let parts: Vec<&str> = specifier.split('/').collect();
    let (name, rest) = parts.split_at(parts.len().min(if specifier.starts_with('@') { 2 } else { 1 }));
    let Some(package) = packages.get(&name.join("/")) else { return Ok(None) };
    let rest = rest.join("/");
    let subpath = if rest.is_empty() { ".".to_owned() } else { format!("./{rest}") };
    let main = || package.main.as_ref().filter(|_| subpath == ".").and_then(Value::as_str);
    let target = export_target(package.exports.as_ref(), &subpath).or_else(main);
    match target.or_else(|| package.exports.is_none().then_some(subpath.as_str())) {
        Some(target) => resolve_file(&path::resolve(&[&package.dir, target])),
        None => Ok(None),
    }
}

/// What [`compute_code_stamp`] stamps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeStampInput {
    /// The host entry of a TypeScript checkout; the running executable by default.
    pub entry: Option<String>,
    /// The Node major a TypeScript host runs under; `rt::process::node_version()`'s by default.
    pub node_major: Option<i64>,
}

/// The stamp of the code `input` names, or `None` when it cannot be computed. Deterministic: the same files, lockfile and
/// Node major always give the same stamp, whatever order the graph was walked in. Files are cached per process by mtime and
/// size.
pub fn compute_code_stamp(input: &CodeStampInput) -> Option<String> {
    let stamp = || match &input.entry {
        Some(entry) => walk_and_hash(entry, input.node_major),
        None => hash_executable().map(Some),
    };
    stamp()
        .or_else(|_| {
            // A file the cache resolved to was removed since: once more from the disk.
            RESOLVED_TARGETS.with_borrow_mut(HashMap::clear);
            stamp()
        })
        .ok()
        .flatten()
}

/// The running executable, whatever a deploy has put at its path since.
fn hash_executable() -> Result<String> {
    let file = if cfg!(target_os = "linux") { "/proc/self/exe".to_owned() } else { rt::process::exec_path() };
    Ok(read_file_entry(&file, false)?.digest.clone())
}

fn walk_and_hash(entry: &str, node_major: Option<i64>) -> Result<Option<String>> {
    let entry = path::resolve(&[entry]);
    if !is_file(&entry)? {
        return Ok(None);
    }
    let Some(root) = find_workspace_root(&entry) else { return Ok(None) };
    let packages = workspace_packages(&root)?;
    let mut reached: HashMap<String, String> = HashMap::new();
    let mut pending = vec![entry];
    while let Some(file) = pending.pop() {
        if reached.contains_key(&file) {
            continue;
        }
        let cached = read_file_entry(&file, rt::re!(r"\.(m|c)?[jt]sx?$").test(&file))?;
        reached.insert(file.clone(), cached.digest.clone());
        let resolved = resolved_targets(&file, &cached, &packages)?;
        pending.extend(resolved.targets.iter().filter(|target| !reached.contains_key(*target)).cloned());
    }
    let lockfile = path::join(&[&root, "pnpm-lock.yaml"]);
    let locked = if is_file(&lockfile)? { read_file_entry(&lockfile, false)?.digest.clone() } else { "absent".to_owned() };
    let running = || rt::process::node_version().trim_start_matches('v').split('.').next().and_then(|major| major.parse().ok());
    let major = node_major.or_else(running).unwrap_or(0);
    let mut hash = crypto::sha256().update(format!("node-major\0{major}\0pnpm-lock.yaml\0{locked}\0"));
    let mut files: Vec<(String, String)> = reached.into_iter().map(|(file, digest)| (path::relative(&root, &file), digest)).collect();
    files.sort_by(|(a, _), (b, _)| rt::str16::compare(a, b));
    for (file, digest) in files {
        hash.push(format!("{file}\0{digest}\0"));
    }
    Ok(Some(hash.digest_hex()))
}

fn resolved_targets(file: &str, cached: &CachedFile, packages: &IndexMap<String, WorkspacePackage>) -> Result<Rc<ResolvedTargets>> {
    let known = RESOLVED_TARGETS.with_borrow(|known| known.get(file).cloned());
    if let Some(known) = known.filter(|known| known.digest == cached.digest) {
        return Ok(known);
    }
    let mut targets = Vec::new();
    for specifier in &cached.specifiers {
        let target = if specifier.starts_with("./") || specifier.starts_with("../") {
            resolve_file(&path::resolve(&[&path::dirname(file), specifier]))?
        } else if !specifier.starts_with("node:") {
            resolve_workspace_import(specifier, packages)?
        } else {
            None
        };
        targets.extend(target);
    }
    let resolved = Rc::new(ResolvedTargets { digest: cached.digest.clone(), targets });
    RESOLVED_TARGETS.with_borrow_mut(|known| known.insert(file.to_owned(), resolved.clone()));
    Ok(resolved)
}

/// The stamp of the agent-host code this process runs (see [`compute_code_stamp`]).
pub fn read_code_stamp() -> Option<String> {
    compute_code_stamp(&CodeStampInput::default())
}

/// True when two stamps are both known and differ. Unknown on either side is never a mismatch: the protocol version remains
/// the hard gate.
pub fn code_stamps_differ(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b)
}

#[cfg(test)]
#[path = "code_stamp_test.rs"]
mod code_stamp_test;
