//! Port of apps/daemon/src/boxes/sync/tar.ts
//!
//! Config sync: a minimal tar writer for bulk pushes (`tar-write` channels): regular files only (POSIX ustar headers, a pax `path` record
//! for names ustar cannot hold), each file's mode and whole-second mtime, owner 0. Directories are not archived: the extracting `tar`
//! creates the parents of every entry itself, and sync creates empty ones on its own.
//!
//! The bytes come from each file's host realpath as it is when the packer reaches it; the header names the size an `fstat` gave at open, and
//! a file that shrinks meanwhile is padded with zeros (its host hash then moves, so the next pass pushes it again). A file that cannot be
//! opened is left out of the archive and of [`pack_tar`]'s `written` map.
use indexmap::IndexMap;
use rt::fs::constants::O_RDONLY;
use rt::fs::FileHandle;
use rt::stream::{Bytes, Generator, Yielder, generator};
use rt::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

const BLOCK: usize = 512;
const READ_CHUNK: i64 = 256 * 1024;

/// One file to archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TarFileEntry {
    /// POSIX path inside the archive (relative, plain names only).
    pub name: String,
    /// Host file the bytes come from.
    pub source: String,
    pub mode: i64,
}

fn octal(value: i64, width: usize) -> Result<String> {
    let digits = format!("{:o}", value.max(0));
    if digits.len() > width - 1 {
        return Err(Error::range_error(format!("tar header field too small for {value}")));
    }
    Ok(format!("{digits:0>width$}\0", width = width - 1))
}

fn header(name: &str, size: i64, mode: i64, mtime_sec: i64, kind: &str) -> Result<Vec<u8>> {
    let mut block = vec![0; BLOCK];
    let mut write = |text: &str, offset: usize| {
        for (slot, byte) in block.iter_mut().skip(offset).zip(text.bytes()) {
            *slot = byte;
        }
    };
    write(name.get(..100).unwrap_or(name), 0);
    write(&octal(mode & 0o7777, 8)?, 100);
    write(&octal(0, 8)?, 108);
    write(&octal(0, 8)?, 116);
    write(&octal(size, 12)?, 124);
    write(&octal(mtime_sec, 12)?, 136);
    write("        ", 148);
    write(kind, 156);
    write("ustar\0", 257);
    write("00", 263);
    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    for (slot, byte) in block.iter_mut().skip(148).zip(format!("{sum:06o}\0 ").bytes()) {
        *slot = byte;
    }
    Ok(block)
}

fn padding(size: i64) -> Vec<u8> {
    vec![0; (size as usize).next_multiple_of(BLOCK) - size as usize]
}

/// A pax record `"<len> <key>=<value>\n"`, `len` counting the whole record.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let body = format!(" {key}={value}\n");
    let mut length = body.len() + 1;
    while length.to_string().len() + body.len() != length {
        length = length.to_string().len() + body.len();
    }
    format!("{length}{body}").into_bytes()
}

/// The header block(s) of one file: a pax extended header first when ustar cannot hold its name. Fails with a `RangeError` when a number does
/// not fit its field.
pub fn file_header(name: &str, size: i64, mode: i64, mtime_ms: f64) -> Result<Vec<u8>> {
    let mtime = (mtime_ms / 1000.0).floor() as i64;
    if name.bytes().all(|byte| matches!(byte, 0x20..=0x7e)) && name.len() <= 100 {
        return header(name, size, mode, mtime, "0");
    }
    let records = pax_record("path", name);
    let fallback: String = name.encode_utf16().map(|unit| u8::try_from(unit).ok().filter(|byte| matches!(byte, 0x20..=0x7e)).map_or('_', char::from)).collect();
    let mut out = header("PaxHeader", records.len() as i64, 0o644, mtime, "x")?;
    let pad = padding(records.len() as i64);
    out.extend(records);
    out.extend(pad);
    out.extend(header(fallback.get(fallback.len().saturating_sub(100)..).unwrap_or(&fallback), size, mode, mtime, "0")?);
    Ok(out)
}

/// The archive of `entries`, as chunks: `Readable::from_stream(pack_tar(..))`. `written` gets each archived entry's byte count (by name);
/// `on_entry` runs after each entry's bytes were handed on.
pub fn pack_tar(entries: Vec<TarFileEntry>, written: Rc<RefCell<IndexMap<String, i64>>>, on_entry: Option<Rc<dyn Fn(&str)>>) -> Generator<Bytes> {
    generator(move |out| async move {
        for entry in &entries {
            // Removed (or unreadable) since the walk: the next pass looks again.
            let Ok(handle) = rt::fs::open(&entry.source, O_RDONLY).await else { continue };
            let packed = pack_file(&handle, entry, &out).await;
            handle.close().await?;
            let Some(size) = packed? else { continue };
            written.borrow_mut().insert(entry.name.clone(), size);
            if let Some(on_entry) = &on_entry {
                on_entry(&entry.name);
            }
        }
        out.put(Bytes::from(vec![0; BLOCK * 2])).await;
        Ok(())
    })
}

/// The entry's bytes; answers their count, or `None` when it is not a regular file.
async fn pack_file(handle: &FileHandle, entry: &TarFileEntry, out: &Yielder<Bytes>) -> Result<Option<i64>> {
    let info = handle.stat().await?;
    if !info.is_file() {
        return Ok(None);
    }
    let size = info.size;
    out.put(file_header(&entry.name, size, entry.mode, info.mtime_ms())?.into()).await;
    let mut left = size;
    while left > 0 {
        let chunk = handle.read_up_to(READ_CHUNK.min(left) as usize, None).await?;
        if chunk.is_empty() {
            out.put(vec![0; left as usize].into()).await;
            break;
        }
        left -= chunk.len() as i64;
        out.put(chunk.into()).await;
    }
    out.put(padding(size).into()).await;
    Ok(Some(size))
}

#[cfg(test)]
#[path = "tar_test.rs"]
mod tar_test;
