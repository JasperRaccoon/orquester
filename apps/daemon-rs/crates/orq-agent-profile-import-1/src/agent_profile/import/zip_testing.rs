//! The zip archives of the tests of `zip.rs` and of the import store.

/// An entry of [`make_zip`].
#[derive(Clone, Default)]
pub struct ZipEntrySpec {
    pub name: String,
    pub data: Vec<u8>,
    /// Unix mode (type bits included) put in the external attributes.
    pub mode: Option<u32>,
    pub deflate: bool,
    /// Overrides the uncompressed size the headers declare.
    pub declared_size: Option<u32>,
    pub encrypted: bool,
    /// The local header carries a wrong signature.
    pub bad_local: bool,
    /// Bytes that are no deflated data.
    pub corrupt: bool,
}

/// A stored entry.
pub fn zipped(name: &str, data: impl Into<Vec<u8>>) -> ZipEntrySpec {
    ZipEntrySpec { name: name.into(), data: data.into(), ..Default::default() }
}

/// A minimal zip: stored or deflated entries with unix attributes.
pub fn make_zip(entries: &[ZipEntrySpec]) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    let (u16, u32) = (|n: usize| (n as u16).to_le_bytes(), |n: u32| n.to_le_bytes());
    for entry in entries {
        let data = if entry.corrupt {
            vec![0xff; 4]
        } else if entry.deflate {
            rt::zlib::deflate_raw_sync(&entry.data, Default::default()).unwrap()
        } else {
            entry.data.clone()
        };
        let method = if entry.deflate || entry.corrupt { 8 } else { 0 };
        let mode = entry.mode.unwrap_or(if entry.name.ends_with('/') { 0o040755 } else { 0o100644 });
        let offset = out.len() as u32;
        let mut common = Vec::new();
        common.extend(u16(20));
        common.extend(u16(0x0800 | usize::from(entry.encrypted)));
        common.extend(u16(method));
        common.extend([0; 4]);
        common.extend(u32(rt::zlib::crc32(&entry.data)));
        common.extend(u32(data.len() as u32));
        common.extend(u32(entry.declared_size.unwrap_or(entry.data.len() as u32)));
        common.extend(u16(entry.name.len()));
        common.extend(u16(0));
        out.extend(u32(if entry.bad_local { 1 } else { 0x04034b50 }));
        out.extend(&common);
        out.extend(entry.name.as_bytes());
        out.extend(&data);
        directory.extend(u32(0x02014b50));
        directory.extend(u16(3 << 8 | 20));
        directory.extend(&common);
        directory.extend([0; 6]);
        directory.extend(u32(mode << 16));
        directory.extend(u32(offset));
        directory.extend(entry.name.as_bytes());
    }
    let offset = out.len() as u32;
    out.extend(&directory);
    out.extend(u32(0x06054b50));
    out.extend([0; 4]);
    out.extend(u16(entries.len()));
    out.extend(u16(entries.len()));
    out.extend(u32(directory.len() as u32));
    out.extend(u32(offset));
    out.extend(u16(0));
    out
}
