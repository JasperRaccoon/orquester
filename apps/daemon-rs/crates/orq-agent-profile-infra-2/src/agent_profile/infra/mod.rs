//! Port of apps/daemon/src/agent-profile/infra/index.ts
//!
//! Shared infrastructure for native agent configuration files. Next to the TS barrel's names stand the option types their Rust
//! signatures need.
pub mod cli_runner;
pub mod hash;
pub mod secret_digest;
pub mod stash;

pub use cli_runner::{
    AgentCliEnvOptions, AgentCliResult, AgentCliRun, RedactCliOutputOptions, RunAgentCliFn, build_agent_cli_env, redact_cli_output, run_agent_cli,
    run_agent_cli_or_throw,
};
pub use hash::{HashInput, ItemIdParts, content_hash, hashable_toml, hook_item_id, item_id, parse_item_id, stable_stringify};
pub use orq_agent_profile_infra_1::agent_profile::infra::backups::{BackupStore, ProfileBackups, ProfileBackupsOptions};
pub use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{
    Frontmatter, FrontmatterYaml, FrontmatterYamlOptions, MarkdownDocument, frontmatter_from_json, frontmatter_to_json, merge_frontmatter,
    parse_markdown_document, serialize_markdown_document,
};
pub use orq_agent_profile_infra_1::agent_profile::infra::fs_write::{
    ProfileWriteOptions, ProfileWriteResult, RemovedProfilePath, VerifiedWriteOptions, read_text_if_exists, remove_profile_path, resolve_write_target,
    write_profile_file, write_profile_file_verified,
};
pub use orq_agent_profile_infra_1::agent_profile::infra::markdown_items::{
    MarkdownItemDraft, MarkdownWriteOptions, SKILL_FILE, ScanCommandsOptions, ScannedCommand, ScannedSkill, frontmatter_description, line_count,
    read_skill_files, scan_commands, scan_skills, write_command, write_skill,
};
pub use orq_agent_profile_infra_1::agent_profile::infra::names::{
    KeepBothTakenSets, assert_command_name, assert_inside, assert_mcp_server_name, assert_safe_segment, assert_skill_name, is_valid_command_name,
    is_valid_mcp_server_name, is_valid_skill_name, keep_both_taken_sets, unique_name, unique_name_async,
};
pub use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyResult, CopyTreeOptions, PathKind, copy_tree, path_kind};
pub use secret_digest::SecretDigester;
pub use stash::{ProfileStash, ProfileStashOptions, StashEntry, StashOriginal};
