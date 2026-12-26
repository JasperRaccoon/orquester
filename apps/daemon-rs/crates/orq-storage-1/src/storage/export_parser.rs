//! Port of apps/daemon/src/storage/export-parser.ts
//!
//! Streaming reader for gdu's ncdu-format JSON export:
//!
//! ```text
//! [1, 2, {"progname":"gdu","progver":"v5.39.0",…},
//!  [{"name":"<abs root>","asize":…,"dsize":…,"read_error":true?}, child, …]]
//! ```
//!
//! where a file child is an object (`name`, `asize`, `dsize`, and `ino` + `hlnkc` for a multiply-linked inode) and a subdirectory child
//! is an array `[{dirinfo}, child, …]`. The export is tokenized chunk by chunk and pruned as each directory closes: memory stays bounded
//! by the kept tree, the open path and the hard-link inode set, never by the export.
//!
//! Sizes are recomputed from the children: disk usage from `dsize`, apparent from `asize`, every multiply-linked inode counted once (the
//! first link in export order, as gdu does). A directory's own blocks are what gdu's total for it exceeds the sum of its children by.
use super::tree::ScanNodeRef;
use rt::Result;
use rt::abort::AbortSignal;
use rt::stream::Readable;

/// What [`parse_gdu_export`] read. A clone shares the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedScan {
    pub root: ScanNodeRef,
    /// gdu's `progver`, e.g. "v5.39.0"; `None` when the export carried none.
    pub scanner_version: Option<String>,
    /// Directories marked `read_error` (contents missing from the totals).
    pub unreadable_dirs: i64,
}

/// What [`parse_gdu_export`] keeps.
#[derive(Clone, Debug, Default)]
pub struct PruneOptions {
    /// Entries (files, or directories in total) smaller than this are folded into their directory's `smaller` aggregate instead of being
    /// kept.
    pub min_keep_bytes: i64,
    /// Small unreadable directories are kept anyway (so the map can flag them), up to this many per scan. Default 2000.
    pub max_unreadable_kept: Option<i64>,
    /// Stop with this signal's reason between chunks.
    pub signal: Option<AbortSignal>,
}

/// Parse and prune a gdu export read from `source` (e.g. `create_read_stream(file)`, or `Readable::from_chunks` of texts or bytes).
pub async fn parse_gdu_export(source: Readable, options: PruneOptions) -> Result<ParsedScan> {
    todo!()
}
