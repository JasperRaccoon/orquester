//! Port of apps/daemon/src/desktops/x11/xauth.ts
//!
//! Xauthority file format (read and written by libXau): repeated entries of a big-endian u16 family followed by address,
//! display number, auth name and auth data, each a big-endian u16 length plus bytes.

use super::protocol::XAuthData;
use rt::Error;
use rt::buffer::{from_latin1, to_latin1};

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

fn take_u16(rest: &mut &[u8]) -> Option<u16> {
    let (bytes, after) = rest.split_first_chunk()?;
    *rest = after;
    Some(u16::from_be_bytes(*bytes))
}
fn take_field<'b>(rest: &mut &'b [u8]) -> Option<&'b [u8]> {
    let length = take_u16(rest)?;
    let (value, after) = rest.split_at_checked(length.into())?;
    *rest = after;
    Some(value)
}

/// Every entry of an authority file; fails when the last one is cut off.
pub fn parse_xauthority(buf: &[u8]) -> rt::Result<Vec<XauthEntry>> {
    let truncated = || Error::new("Xauthority entry is truncated");
    let mut rest = buf;
    let mut entries = Vec::new();
    while !rest.is_empty() {
        let family = take_u16(&mut rest).ok_or_else(truncated)?;
        let address = take_field(&mut rest).ok_or_else(truncated)?.to_vec();
        let number = to_latin1(take_field(&mut rest).ok_or_else(truncated)?);
        let name = to_latin1(take_field(&mut rest).ok_or_else(truncated)?);
        let data = take_field(&mut rest).ok_or_else(truncated)?.to_vec();
        entries.push(XauthEntry { family, address, number, name, data });
    }
    Ok(entries)
}

/// The first MIT-MAGIC-COOKIE-1 entry for `display` (or for any display).
pub fn find_mit_cookie(entries: &[XauthEntry], display: i64) -> Option<XAuthData> {
    let display = display.to_string();
    let entry = entries.iter().find(|e| e.name == MIT_MAGIC_COOKIE && (e.number.is_empty() || e.number == display))?;
    Some(XAuthData { name: entry.name.clone(), data: entry.data.clone() })
}

/// [`find_mit_cookie`] in the authority file at `path`.
pub async fn read_xauth_cookie(path: &str, display: i64) -> rt::Result<Option<XAuthData>> {
    Ok(find_mit_cookie(&parse_xauthority(&rt::fs::read_file(path).await?)?, display))
}

/// One Xauthority entry (the daemon writes a single FamilyWild entry). Used by tests and host setup.
pub fn encode_xauth_entry(entry: &XauthEntry) -> Vec<u8> {
    let mut bytes = entry.family.to_be_bytes().to_vec();
    for value in [&entry.address, &from_latin1(&entry.number), &from_latin1(&entry.name), &entry.data] {
        bytes.extend((value.len() as u16).to_be_bytes());
        bytes.extend_from_slice(value);
    }
    bytes
}

/// A fresh authority file's bytes: one 16-byte MIT cookie. FamilyWild and an empty display number match whatever `-displayfd`
/// picks.
pub fn new_xauthority() -> Vec<u8> {
    encode_xauth_entry(&XauthEntry {
        family: 0xffff,
        address: Vec::new(),
        number: String::new(),
        name: MIT_MAGIC_COOKIE.into(),
        data: rt::crypto::random_bytes(16),
    })
}

#[cfg(test)]
#[path = "xauth_test.rs"]
mod xauth_test;
