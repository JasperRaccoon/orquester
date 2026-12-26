//! Port of apps/daemon/src/boxes/sync/index.ts
//!
//! Config and transcript sync for boxes (spec §8.3, §8.5). Module map:
//!
//! | File | Role |
//! |---|---|
//! | [`rules`] | Per-agent include/exclude lists, root kinds, the hard deny list, "executable" rules. |
//! | [`codecs`] | Host file ↔ box copy: raw, MCP-secret-blanking JSON(C)/TOML, Codex's `config.toml` (trust stays in the box), Claude's `.claude.json` subset. |
//! | [`host_fs`] | Host walks (links followed), cached view hashes, writes through links. |
//! | [`box_fs`] | Box walks over `fs.*`, hashing with one `exec` per batch, file transfer. |
//! | [`tar`] | The tar writer of bulk pushes. |
//! | [`store`] | `config-changes.json` (change sets) and the per-box sync baselines. |
//! | [`config_sync`] | [`BoxConfigSyncService`] (`BoxConfigSync`): passes, watches, change sets, decisions. |
//! | [`transcripts`] | [`BoxTranscriptSyncService`] (`BoxTranscriptSync`): pull after a turn, push before a resume. |
//! | [`routes`] | `box_routes::CONFIG_CHANGES` / `config_change(id)` and the `BOX_CONFIG_CHANGES_EVENT` publisher. |
//! | [`watches`] | [`BoxConfigWatches`]: the standing watches of every scope a live project box was synced with. |
//! | [`testing`] | `mapped_box_connection` (a box file system under its own dir), `fake_box_hub`. |
pub mod box_fs;
pub mod codecs;
pub mod config_sync;
pub mod host_fs;
pub mod routes;
pub mod rules;
pub mod store;
pub mod tar;
pub mod testing;
pub mod transcripts;
pub mod watches;

pub use box_fs::{BoxHasher, exec_box_hasher};
pub use config_sync::{BoxConfigSyncOptions, BoxConfigSyncService, BoxSyncError, BoxSyncLogger, wire_change_set};
pub use routes::{BoxConfigChangeRoutesDeps, box_config_changes_publisher, register_box_config_change_routes};
pub use transcripts::{BoxTranscriptSyncOptions, BoxTranscriptSyncService, HostRunner, TranscriptRequest, claude_project_dir_name};
pub use watches::{BoxConfigWatches, BoxConfigWatchesOptions};
