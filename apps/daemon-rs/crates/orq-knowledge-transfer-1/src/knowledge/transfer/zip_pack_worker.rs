//! Port of apps/daemon/src/knowledge/transfer/zip-pack-worker.ts
//!
//! The zip writer's worker (`ZipFileWriter::add_many` starts one per call): reads and deflates the files several at a time, then writes the
//! batch's records into the zip at the next offsets in one write, in the order given. Answers the new offset and the central directory
//! records; the main thread only writes the end of the zip.
use super::zip_writer::{END_RECORDS_MAX, ZipItem, ZipPackReply, ZipPackRequest, ZipTooLargeError};
use orq_root_3::zip_records::{ZipEntryRecords, zip_entry_records};
use orq_root_5::ts_worker::WorkerPort;
use rt::fs::{FileHandle, open, read_file};
use rt::zlib::{self, ZlibOptions};
use rt::{Result, promise};
use std::rc::Rc;

/// Files read and deflated at once.
const BATCH: usize = 16;

/// An item, read and deflated.
struct Prepared {
    name: String,
    data: Vec<u8>,
    deflated: Vec<u8>,
}

/// `None`: its file is gone since it was listed, as if it had never been there.
async fn prepare(item: ZipItem, level: i32) -> Result<Option<Rc<Prepared>>> {
    let (name, data) = match item {
        ZipItem::Data { name, data } => (name, data),
        ZipItem::Path { name, path } => match read_file(&path).await {
            Ok(data) => (name, data),
            Err(error) if error.code() == Some("ENOENT") => return Ok(None),
            Err(error) => return Err(error),
        },
    };
    let deflated = if data.is_empty() { Vec::new() } else { zlib::deflate_raw(data.clone(), ZlibOptions::level(level)).await? };
    Ok(Some(Rc::new(Prepared { name, data, deflated })))
}

async fn pack(request: ZipPackRequest) -> Result<ZipPackReply> {
    let file = open(&request.path, "r+").await?;
    let packed = pack_into(&file, request).await;
    file.close().await?;
    packed
}

async fn pack_into(file: &FileHandle, request: ZipPackRequest) -> Result<ZipPackReply> {
    let ZipPackRequest { mut offset, central_bytes, max_bytes, stamp, level, items, .. } = request;
    let mut centrals: Vec<u8> = Vec::new();
    let mut entries = 0;
    let mut items = items.into_iter();
    while items.len() > 0 {
        let prepared = promise::all(items.by_ref().take(BATCH).map(|item| prepare(item, level))).await?;
        let mut records: Vec<u8> = Vec::new();
        for entry in prepared.into_iter().flatten() {
            let at = offset + records.len() as i64;
            let ZipEntryRecords { record, central } = zip_entry_records(&entry.name, &entry.data, &entry.deflated, at, stamp, 0o644)?;
            // The end records are counted too: the finished file never passes the limit.
            if at + record.len() as i64 + central_bytes + (centrals.len() + central.len()) as i64 + END_RECORDS_MAX > max_bytes {
                return Err(ZipTooLargeError { max_bytes }.into());
            }
            records.extend_from_slice(&record);
            centrals.extend_from_slice(&central);
            entries += 1;
        }
        if !records.is_empty() {
            let written = records.len() as i64;
            file.write(records, Some(offset)).await?;
            offset += written;
        }
    }
    Ok(ZipPackReply::Packed { offset, centrals, entries })
}

/// The worker's module, for `start_ts_worker`: answers its one request.
pub async fn zip_pack_worker(mut port: WorkerPort<ZipPackRequest, ZipPackReply>) -> Result<()> {
    let Some(request) = port.next().await else { return Ok(()) };
    let reply = pack(request).await;
    port.post_message(reply.unwrap_or_else(|error| ZipPackReply::Failed { too_large: error.is::<ZipTooLargeError>(), error: error.message().to_owned() }));
    Ok(())
}
