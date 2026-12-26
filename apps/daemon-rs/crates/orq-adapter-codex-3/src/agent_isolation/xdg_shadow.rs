//! Port of apps/daemon/src/agent-isolation/xdg-shadow.ts
//!
//! Agent isolation: an `XDG_CONFIG_HOME` shadow for a profile OpenCode server (spec §6.4).
//!
//! `OPENCODE_CONFIG_DIR` is ADDITIVE: OpenCode still reads `$XDG_CONFIG_HOME/opencode`. A profile server therefore runs with
//! `XDG_CONFIG_HOME=<shadow>`, a directory holding a symlink to every entry of the real `~/.config` except `opencode`, so tools the
//! agent runs (`gh`, git's XDG config, …) keep working while the global OpenCode config is never read.
use rt::Result;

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
    let _ = options;
    todo!()
}
