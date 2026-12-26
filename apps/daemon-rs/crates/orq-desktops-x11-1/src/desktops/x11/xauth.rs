//! Port of apps/daemon/src/desktops/x11/xauth.ts
//!
//! Xauthority file format (read and written by libXau): repeated entries of a big-endian u16 family followed by address,
//! display number, auth name and auth data, each a big-endian u16 length plus bytes.

use super::protocol::XAuthData;

pub const MIT_MAGIC_COOKIE: &str = "MIT-MAGIC-COOKIE-1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XauthEntry {
    pub family: u16,
    pub address: Vec<u8>,
    /// Display number as written (ASCII digits), or "" for any display.
    pub number: String,
    pub name: String,
    pub data: Vec<u8>,
}

/// Every entry of an authority file; fails when the last one is cut off.
pub fn parse_xauthority(buf: &[u8]) -> rt::Result<Vec<XauthEntry>> {
    let _ = buf;
    todo!()
}

/// The first MIT-MAGIC-COOKIE-1 entry for `display` (or for any display).
pub fn find_mit_cookie(entries: &[XauthEntry], display: i64) -> Option<XAuthData> {
    let _ = (entries, display);
    todo!()
}

/// [`find_mit_cookie`] in the authority file at `path`.
pub async fn read_xauth_cookie(path: &str, display: i64) -> rt::Result<Option<XAuthData>> {
    let _ = (path, display);
    todo!()
}

/// One Xauthority entry (the daemon writes a single FamilyWild entry). Used by tests and host setup.
pub fn encode_xauth_entry(entry: &XauthEntry) -> Vec<u8> {
    let _ = entry;
    todo!()
}

/// A fresh authority file's bytes: one 16-byte MIT cookie. FamilyWild and an empty display number match whatever `-displayfd`
/// picks.
pub fn new_xauthority() -> Vec<u8> {
    todo!()
}
