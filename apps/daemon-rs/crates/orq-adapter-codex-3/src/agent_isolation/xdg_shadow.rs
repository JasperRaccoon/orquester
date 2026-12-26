//! Port of apps/daemon/src/agent-isolation/xdg-shadow.ts
//!
//! Agent isolation: an `XDG_CONFIG_HOME` shadow for a profile OpenCode server (spec §6.4).
//!
//! `OPENCODE_CONFIG_DIR` is ADDITIVE: OpenCode still reads `$XDG_CONFIG_HOME/opencode`. A profile server therefore runs with
//! `XDG_CONFIG_HOME=<shadow>`, a directory holding a symlink to every entry of the real `~/.config` except `opencode`, so tools the
//! agent runs (`gh`, git's XDG config, …) keep working while the global OpenCode config is never read.
use indexmap::IndexSet;
use rt::crypto::random_hex;
use rt::fs::{self, MkdirOptions};
use rt::path::{self, join};
use rt::sort::sort;
use rt::{Error, Result};

/// What a [`build_xdg_config_shadow`] call changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XdgShadowResult {
    /// Links created or retargeted by this call.
    pub linked: Vec<String>,
    /// Links removed: their real entry is gone or now excluded.
    pub removed: Vec<String>,
    /// Real entries not linked because the shadow already holds a non-link entry of that name.
    pub shadowed: Vec<String>,
}

/// What [`build_xdg_config_shadow`] mirrors, and where.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildXdgConfigShadowOptions {
    pub real_config_home: String,
    pub shadow_dir: String,
    pub exclude: Vec<String>,
}

/// Creates or refreshes `shadow_dir` (mode 0700) so it holds `<name> → <real_config_home>/<name>` for every entry of
/// `real_config_home` not in `exclude`. Idempotent. The shadow is Orquester-owned: every SYMLINK in it counts as one this function
/// made, so a stale one (its name gone from the real directory, or excluded) is removed and a wrong one retargeted, while a real
/// file or directory (one a tool created there) is left as it is. Nothing is ever written under `real_config_home`; a missing one
/// yields a shadow with no links. Fails when either path is relative or when the shadow would sit inside the real directory (or the
/// other way round).
pub async fn build_xdg_config_shadow(options: &BuildXdgConfigShadowOptions) -> Result<XdgShadowResult> {
    let BuildXdgConfigShadowOptions { real_config_home, shadow_dir, exclude } = options;
    if !path::is_absolute(real_config_home) || !path::is_absolute(shadow_dir) {
        return Err(Error::new("buildXdgConfigShadow needs absolute paths."));
    }
    assert_disjoint(real_config_home, shadow_dir).await?;
    fs::mkdir(shadow_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;

    let mut real_names = match fs::readdir(real_config_home).await {
        Ok(names) => names,
        Err(error) if error.code() == Some("ENOENT") => Vec::new(),
        Err(error) => return Err(error),
    };
    sort(&mut real_names);
    let wanted: IndexSet<String> = real_names.into_iter().filter(|name| !exclude.contains(name)).collect();
    let mut result = XdgShadowResult::default();

    // Drop stale links first.
    let mut present = fs::readdir(shadow_dir).await?;
    sort(&mut present);
    for name in present {
        let path = join(&[shadow_dir, &name]);
        if link_target(&path).await.is_none() {
            continue;
        }
        if !wanted.contains(&name) {
            fs::unlink(&path).await?;
            result.removed.push(name);
        }
    }

    for name in wanted {
        let path = join(&[shadow_dir, &name]);
        let desired = join(&[real_config_home, &name]);
        let target = link_target(&path).await;
        if target.as_ref() == Some(&desired) {
            continue;
        }
        if target.is_none() && fs::lstat(&path).await.is_ok() {
            result.shadowed.push(name);
            continue;
        }
        // Missing, or a link elsewhere: (re)create it through a rename (atomic replace).
        let tmp = join(&[shadow_dir, &format!(".{name}.link-{}", random_hex(6))]);
        fs::symlink(&desired, &tmp).await?;
        if let Err(error) = fs::rename(&tmp, &path).await {
            let _ = fs::unlink(&tmp).await;
            return Err(error);
        }
        result.linked.push(name);
    }
    Ok(result)
}

async fn link_target(path: &str) -> Option<String> {
    fs::readlink(path).await.ok()
}

/// Canonical form for the containment check: the realpath when the path exists, else the resolved path.
async fn canonical(path: &str) -> String {
    match fs::realpath(path).await {
        Ok(real) => real,
        Err(_) => path::resolve(&[path]),
    }
}

fn inside(child: &str, parent: &str) -> bool {
    let rel = path::relative(parent, child);
    rel.is_empty() || (!rel.starts_with("../") && rel != ".." && !path::is_absolute(&rel))
}

async fn assert_disjoint(real_config_home: &str, shadow_dir: &str) -> Result<()> {
    let real = canonical(real_config_home).await;
    let shadow = canonical(shadow_dir).await;
    if inside(&shadow, &real) || inside(&real, &shadow) {
        return Err(Error::new(format!("The XDG shadow {shadow_dir} must not overlap the real config directory {real_config_home}.")));
    }
    Ok(())
}

#[cfg(test)]
#[path = "xdg_shadow_test.rs"]
mod xdg_shadow_test;
