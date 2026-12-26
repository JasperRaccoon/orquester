//! Port of apps/daemon/src/agent-profile/import/zip.ts
//!
//! Agent profile imports: extracting an uploaded `.zip` (spec §6) with `zip_js` (yauzl), refusing the whole archive on any entry that
//! could land outside the destination or is not a plain file or directory:
//!
//! - absolute paths, drive letters, `..` segments, NUL (yauzl's own `validateFileName` runs first; backslashes are read as `/`);
//! - symlinks (unix mode `0o120000` in the external attributes), encrypted entries;
//! - more than `max_entries` entries, or more than `max_bytes` uncompressed: counted from the declared sizes AND from the bytes
//!   actually inflated, so a lying header is caught too.
//!
//! Files are created with `wx` (never overwriting, never through a link: the tree holds none) and mode 0644, or 0755 when the entry was
//! executable. `__MACOSX/` resource-fork entries are skipped. On a refusal the caller removes the destination.

use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use rt::fs::{MkdirOptions, WriteStreamOptions, create_write_stream, mkdir};
use rt::path::join;
use rt::promise::Deferred;
use rt::stream::{Readable, Transform, TransformOptions, pipeline};
use std::cell::Cell;
use std::rc::Rc;
use zip_js::{ReadStreamOptions, ZipFile};

/// [`extract_zip`]'s limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZipLimits {
    pub max_entries: i64,
    pub max_bytes: i64,
}

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;

fn refuse(message: impl AsRef<str>) -> rt::Error {
    profile_errors::import_failed(format!("The zip file was refused: {}", message.as_ref())).into()
}

/// The entry's path segments; fails on anything that is not a plain relative path.
fn zip_entry_segments(file_name: &str) -> rt::Result<Vec<&str>> {
    if file_name.contains(['\0', '\\']) {
        return Err(refuse(format!("\"{}\" has an invalid name.", file_name.replace('\0', "\\0"))));
    }
    if file_name.starts_with('/') || rt::re!(r"^[A-Za-z]:").test(file_name) {
        return Err(refuse(format!("\"{file_name}\" is an absolute path.")));
    }
    let segments: Vec<&str> = file_name.split('/').filter(|segment| !segment.is_empty()).collect();
    if segments.iter().any(|segment| *segment == ".." || *segment == ".") {
        return Err(refuse(format!("\"{file_name}\" leaves the archive's folder.")));
    }
    Ok(segments)
}

/// Extracts `file` into the existing, empty directory `dest`. Refusals are `AgentProfileError`s (400 `IMPORT_FAILED`). Also run on the
/// knowledge transfer's worker thread: it uses nothing of the daemon's shared state.
pub async fn extract_zip(file: &str, dest: &str, limits: ZipLimits) -> rt::Result<()> {
    let options = zip_js::Options { auto_close: true, decode_strings: true, validate_entry_sizes: true, strict_file_names: false };
    let zip = match zip_js::open(file, options).await {
        Ok(zip) => zip,
        Err(error) => return Err(profile_errors::import_failed(format!("The upload is not a readable zip file ({}).", error.message())).into()),
    };
    let result = extract_entries(&zip, dest, limits).await.map_err(|error| {
        if error.is::<AgentProfileError>() {
            return error;
        }
        if matches!(error.code(), Some("EEXIST" | "ENOTDIR")) {
            return refuse("two entries share one path.");
        }
        profile_errors::import_failed(format!("The zip file could not be extracted ({}).", error.message())).into()
    });
    zip.close();
    result
}

async fn extract_entries(zip: &ZipFile, dest: &str, limits: ZipLimits) -> rt::Result<()> {
    let ZipLimits { max_entries, max_bytes } = limits;
    let too_many = || refuse(format!("it has more than {max_entries} entries."));
    // The declared numbers are 64-bit and the archive's own: compared and added as JS numbers.
    if zip.entry_count() as f64 > max_entries as f64 {
        return Err(too_many());
    }
    let mut count = 0;
    let mut declared = 0.0;
    let inflated = Rc::new(Cell::new(0));
    let mut entries = zip.each_entry()?;
    while let Some(entry) = entries.next().await? {
        count += 1;
        if count > max_entries {
            return Err(too_many());
        }
        let name = entry.file_name.as_str();
        let segments = zip_entry_segments(name)?;
        let mode = (entry.external_file_attributes >> 16) & 0o177777;
        let r#type = mode & S_IFMT;
        if r#type == S_IFLNK {
            return Err(refuse(format!("\"{name}\" is a symlink.")));
        }
        let is_dir = name.ends_with('/') || r#type == S_IFDIR;
        if r#type != 0 && r#type != S_IFREG && r#type != S_IFDIR {
            return Err(refuse(format!("\"{name}\" is not a file or folder.")));
        }
        if entry.is_encrypted() {
            return Err(refuse(format!("\"{name}\" is encrypted.")));
        }
        let Some((_, parents)) = segments.split_last().filter(|_| segments[0] != "__MACOSX") else { continue };
        let inside = |segments: &[&str]| join(&[&[dest], segments].concat());
        if is_dir {
            make_dir(&inside(&segments), name).await?;
            continue;
        }
        declared += entry.uncompressed_size as f64;
        if declared > max_bytes as f64 {
            return Err(refuse(format!("it holds more than {max_bytes} bytes uncompressed.")));
        }
        make_dir(&inside(parents), name).await?;
        let total = inflated.clone();
        let counter = Transform::new(TransformOptions::new().transform(move |_, chunk, done| {
            total.set(total.get() + chunk.len() as i64);
            if total.get() > max_bytes {
                done.err(refuse(format!("it holds more than {max_bytes} bytes uncompressed.")));
            } else {
                done.push(chunk);
            }
        }));
        let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
        let out = create_write_stream(&inside(&segments), WriteStreamOptions { flags: Some("wx"), mode: Some(mode), ..WriteStreamOptions::default() });
        let opened = Deferred::<rt::Result<()>>::new();
        let _ready = out.on_ready({
            let opened = opened.clone();
            move || _ = opened.resolve(Ok(()))
        });
        let _failed = out.on_error({
            let opened = opened.clone();
            move |error| _ = opened.resolve(Err(error.clone()))
        });
        let data = match zip.open_read_stream(&entry, ReadStreamOptions::default()).await {
            Ok(data) => Readable::from_stream(data),
            Err(error) => {
                out.destroy();
                return Err(error);
            }
        };
        // A file that cannot be made is refused for that, whatever its data turns out to be. TS leaves this to a race that its open, on its
        // way before the first byte of data is asked for, wins.
        opened.promise().await?;
        pipeline(&[&data, &counter, &out]).await?;
    }
    Ok(())
}

async fn make_dir(path: &str, shown: &str) -> rt::Result<()> {
    match mkdir(path, MkdirOptions::new().recursive(true).mode(0o755)).await {
        Err(error) if matches!(error.code(), Some("EEXIST" | "ENOTDIR")) => Err(refuse(format!("\"{shown}\" clashes with a file of the same name."))),
        made => made.map(|_| ()),
    }
}

#[cfg(test)]
#[path = "zip_test.rs"]
mod zip_test;
