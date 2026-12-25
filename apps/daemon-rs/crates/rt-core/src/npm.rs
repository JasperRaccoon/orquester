//! Where an npm package of the TS daemon is installed: some of them carry native libraries this
//! daemon loads too. No JavaScript is resolved or run.
use crate::env;
use std::path::{Path, PathBuf};

/// The real directory of `name` (`@scope/pkg` too), as the daemon's own code would resolve it.
/// Looks in the `node_modules` directory `ORQUESTER_NODE_MODULES` names, then in every
/// `node_modules` and `apps/daemon/node_modules` at or above the binary, the assets directory and
/// the source tree this binary was built from.
pub fn package_dir(name: &str) -> Option<PathBuf> {
    if let Some(found) = env::truthy("ORQUESTER_NODE_MODULES").and_then(|dir| installed(Path::new(&dir), name)) {
        return Some(found);
    }
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_default();
    let starts = [exe.as_path(), crate::assets::root(), Path::new(env!("CARGO_MANIFEST_DIR"))];
    let mut dirs = starts.into_iter().flat_map(Path::ancestors);
    dirs.find_map(|d| installed(&d.join("apps/daemon/node_modules"), name).or_else(|| installed(&d.join("node_modules"), name)))
}

/// `name` as code inside `dir` would resolve it: the `node_modules` of `dir` and of each parent.
pub fn package_dir_from(dir: &Path, name: &str) -> Option<PathBuf> {
    dir.ancestors().find_map(|d| match d.file_name().is_some_and(|n| n == "node_modules") {
        true => installed(d, name),
        false => installed(&d.join("node_modules"), name),
    })
}

fn installed(node_modules: &Path, name: &str) -> Option<PathBuf> {
    let dir = node_modules.join(name).canonicalize().ok()?;
    dir.join("package.json").is_file().then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_resolve_as_the_daemon_would() {
        let onnx = package_dir("onnxruntime-node").expect("a dependency of apps/daemon");
        assert!(onnx.ends_with("onnxruntime-node") && onnx.join("package.json").is_file());
        // Not linked into apps/daemon, but beside the package that depends on it.
        let common = package_dir_from(&onnx, "onnxruntime-common").expect("a dependency of onnxruntime-node");
        assert!(common.ends_with("onnxruntime-common"));
        assert_eq!(package_dir("no-such-package"), None);
        assert_eq!(package_dir_from(&onnx, "no-such-package"), None);
    }

    #[test]
    fn the_override_comes_first() {
        let onnx = package_dir("onnxruntime-node").unwrap();
        let common = package_dir_from(&onnx, "onnxruntime-common").unwrap();
        env::set("ORQUESTER_NODE_MODULES", common.parent().unwrap().to_string_lossy());
        assert_eq!(package_dir("onnxruntime-common"), Some(common));
        env::delete("ORQUESTER_NODE_MODULES");
    }
}
