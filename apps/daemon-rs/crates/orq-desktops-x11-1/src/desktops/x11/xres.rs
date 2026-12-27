//! Port of apps/daemon/src/desktops/x11/xres.ts
//!
//! X-Resource extension (XRes 1.2) subset: QueryVersion and QueryClientIds, which gives the pid of the client that owns a
//! window even when the app does not set `_NET_WM_PID`.

use super::protocol::{ExtensionVersion, extension_request, longs, property_uint32s, read32, u16_at};
use rt::Error;

pub const XRES_EXTENSION_NAME: &str = "X-Resource";

const XRES_QUERY_VERSION: u8 = 0;
const XRES_QUERY_CLIENT_IDS: u8 = 4;

/// `XRES_CLIENT_ID_XID_MASK` / `XRES_CLIENT_ID_PID_MASK`.
pub mod x_res_client_id_mask {
    pub const CLIENT_XID: u32 = 1;
    pub const LOCAL_CLIENT_PID: u32 = 2;
}

/// QueryVersion; `client` is the version this client speaks, major and minor (default 1.2).
pub fn encode_x_res_query_version(major_opcode: u8, client: Option<(u8, u8)>) -> Vec<u8> {
    let (client_major, client_minor) = client.unwrap_or((1, 2));
    extension_request(major_opcode, XRES_QUERY_VERSION, &[client_major, client_minor, 0, 0])
}

/// The server's version, from a framed (at least 32-byte) reply.
pub fn decode_x_res_query_version_reply(reply: &[u8]) -> ExtensionVersion {
    ExtensionVersion { major: u16_at(reply, 8).into(), minor: u16_at(reply, 10).into() }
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
    let mut body = longs(&[specs.len() as u32]);
    for spec in specs {
        body.extend(longs(&[spec.client, spec.mask]));
    }
    extension_request(major_opcode, XRES_QUERY_CLIENT_IDS, &body)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XResClientIdValue {
    pub spec: XResClientIdSpec,
    pub values: Vec<u32>,
}

/// The ids in a QueryClientIds reply; fails when it is truncated.
pub fn decode_x_res_query_client_ids_reply(reply: &[u8]) -> rt::Result<Vec<XResClientIdValue>> {
    let truncated = || Error::new("XResQueryClientIds reply is truncated");
    let count = read32(reply, 8)?;
    let mut ids = Vec::new();
    let mut offset = 32;
    for _ in 0..count {
        if offset + 12 > reply.len() {
            return Err(truncated());
        }
        let spec = XResClientIdSpec { client: read32(reply, offset)?, mask: read32(reply, offset + 4)? };
        let length = read32(reply, offset + 8)? as usize;
        offset += 12;
        let value = reply.get(offset..offset + length).ok_or_else(truncated)?;
        ids.push(XResClientIdValue { spec, values: property_uint32s(value) });
        offset += length;
    }
    Ok(ids)
}

/// The pid from a QueryClientIds reply for a `LOCAL_CLIENT_PID` spec, or `None` when the server does not know it.
pub fn pid_from_client_ids(ids: &[XResClientIdValue]) -> Option<i64> {
    ids.iter()
        .filter(|id| id.spec.mask & x_res_client_id_mask::LOCAL_CLIENT_PID != 0)
        .find_map(|id| id.values.first().filter(|pid| **pid > 0))
        .map(|pid| i64::from(*pid))
}
