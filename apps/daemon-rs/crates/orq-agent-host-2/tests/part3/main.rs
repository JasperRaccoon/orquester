//! Port of orchestrator tests that run on the test kit: forks, goals, the account switch, idle compaction, item reads. One module per TS file.
mod common;
mod fork;
mod goal_hold;
mod goal_legacy_handover;
mod goals;
mod identity;
mod idle_compaction;
mod item_reads;
