//! Port of apps/daemon/src/session-profiles/layout.ts
//!
//! Agent Profiles, the file layout inside one profile's source directory (`session_profile_dir(appdir, profile_id)`, config).
//! Only `store.rs` writes here; preparers read through [`profile_layout`] (via the paths `resolve.rs` hands them).
//!
//! ```text
//! profile.json              manifest (config `session_profiles.rs`), 0600
//! secrets.json              MCP env/header values by item id, 0600
//! instructions.md           the profile's instructions (absent = none)
//! skills/<itemId>/SKILL.md  a skill (+ its other files); the directory is the item ID, not its name
//! commands/<itemId>.md      a command
//! plugins/<itemId>/         a plugin's files: the per-profile plugin cache slot (spec §4.5)
//! ```
//!
//! Every directory is 0700 and every file 0600: the manifest can hold an MCP server's args.
use rt::path::join;

pub const PROFILE_MANIFEST_FILE: &str = "profile.json";
pub const PROFILE_SECRETS_FILE: &str = "secrets.json";
pub const PROFILE_INSTRUCTIONS_FILE: &str = "instructions.md";
pub const PROFILE_SKILL_FILE: &str = "SKILL.md";

pub const PROFILE_DIR_MODE: i64 = 0o700;
pub const PROFILE_FILE_MODE: i64 = 0o600;

/// The paths of one profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileLayout {
    pub dir: String,
    pub manifest: String,
    pub secrets: String,
    pub instructions: String,
    pub skills_dir: String,
    pub commands_dir: String,
    pub plugins_dir: String,
}
impl ProfileLayout {
    pub fn skill_dir(&self, item_id: &str) -> String {
        join(&[&self.skills_dir, item_id])
    }
    pub fn skill_file(&self, item_id: &str) -> String {
        join(&[&self.skills_dir, item_id, PROFILE_SKILL_FILE])
    }
    pub fn command_file(&self, item_id: &str) -> String {
        join(&[&self.commands_dir, &format!("{item_id}.md")])
    }
    pub fn plugin_cache_dir(&self, item_id: &str) -> String {
        join(&[&self.plugins_dir, item_id])
    }
}

/// The layout of the profile whose source directory is `dir`.
pub fn profile_layout(dir: &str) -> ProfileLayout {
    ProfileLayout {
        dir: dir.to_owned(),
        manifest: join(&[dir, PROFILE_MANIFEST_FILE]),
        secrets: join(&[dir, PROFILE_SECRETS_FILE]),
        instructions: join(&[dir, PROFILE_INSTRUCTIONS_FILE]),
        skills_dir: join(&[dir, "skills"]),
        commands_dir: join(&[dir, "commands"]),
        plugins_dir: join(&[dir, "plugins"]),
    }
}
