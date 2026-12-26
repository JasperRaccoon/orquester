//! Port of apps/daemon/src/knowledge/transfer/zip-pack-worker.ts
//!
//! The zip writer's worker (`ZipFileWriter::add_many` starts one per call): reads and deflates the files several at a time, then writes the
//! batch's records into the zip at the next offsets in one write, in the order given. Answers the new offset and the central directory
//! records; the main thread only writes the end of the zip.
use super::zip_writer::{ZipPackReply, ZipPackRequest};
use orq_root_5::ts_worker::WorkerPort;
use rt::Result;

/// The worker's module, for `start_ts_worker`: answers its one request.
pub async fn zip_pack_worker(port: WorkerPort<ZipPackRequest, ZipPackReply>) -> Result<()> {
    todo!()
}
