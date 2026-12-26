//! Port of apps/daemon/src/desktops/x11/xres.ts
//!
//! X-Resource extension (XRes 1.2) subset: QueryVersion and QueryClientIds, which gives the pid of the client that owns a
//! window even when the app does not set `_NET_WM_PID`.

use super::protocol::ExtensionVersion;

pub const XRES_EXTENSION_NAME: &str = "X-Resource";

/// `XRES_CLIENT_ID_XID_MASK` / `XRES_CLIENT_ID_PID_MASK`.
pub mod x_res_client_id_mask {
    pub const CLIENT_XID: u32 = 1;
    pub const LOCAL_CLIENT_PID: u32 = 2;
}

/// QueryVersion; `client` is the version this client speaks, major and minor (default 1.2).
pub fn encode_x_res_query_version(major_opcode: u8, client: Option<(u8, u8)>) -> Vec<u8> {
    let _ = (major_opcode, client);
    todo!()
}

/// The server's version, from a framed (at least 32-byte) reply.
pub fn decode_x_res_query_version_reply(reply: &[u8]) -> ExtensionVersion {
    let _ = reply;
    todo!()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XResClientIdSpec {
    /// Any XID owned by the client (for example a window), or 0 for every client.
    pub client: u32,
    /// Bits of [`x_res_client_id_mask`].
    pub mask: u32,
}

/// QueryClientIds for `specs`.
pub fn encode_x_res_query_client_ids(major_opcode: u8, specs: &[XResClientIdSpec]) -> Vec<u8> {
    let _ = (major_opcode, specs);
    todo!()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XResClientIdValue {
    pub spec: XResClientIdSpec,
    pub values: Vec<u32>,
}

/// The ids in a QueryClientIds reply; fails when it is truncated.
pub fn decode_x_res_query_client_ids_reply(reply: &[u8]) -> rt::Result<Vec<XResClientIdValue>> {
    let _ = reply;
    todo!()
}

/// The pid from a QueryClientIds reply for a `LOCAL_CLIENT_PID` spec, or `None` when the server does not know it.
pub fn pid_from_client_ids(ids: &[XResClientIdValue]) -> Option<i64> {
    let _ = ids;
    todo!()
}
