//! Port of packages/api/src/connection.ts
//!
//! What a client needs to tell "the daemon is unreachable" apart from "this is not an Orquester daemon", "this app and the daemon
//! speak different protocols" and "the daemon is restarting" (the connection diagnosis).

use serde::{Deserialize, Serialize};

/// `HealthResponse.service`: marks an answer as an Orquester daemon's.
pub const ORQUESTER_SERVICE: &str = "orquester";

/// The client↔daemon wire generation. Bump it only for a change an older client or daemon cannot work with; the UI then tells
/// the user which side to update. Absent on daemons that predate it, which count as compatible.
pub const ORQUESTER_PROTOCOL_VERSION: i64 = 1;

/// Event-bus channel and type the daemon publishes just before it stops serving.
pub const DAEMON_EVENTS_CHANNEL: &str = "daemon";

pub const DAEMON_STOPPING_EVENT: &str = "daemon.stopping";

rt::string_enum! {
    /// [`DaemonStoppingPayload::reason`].
    pub enum DaemonStoppingReason { Shutdown = "shutdown", HttpRestart = "http-restart" }
}
default_is!(DaemonStoppingReason::Shutdown);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DaemonStoppingPayload {
    /// `shutdown`: the whole daemon stops (restart, deploy). `http-restart`: only the remote HTTP listener restarts (Remote
    /// access settings changed).
    pub reason: DaemonStoppingReason,
}
