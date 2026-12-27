//! Port of apps/daemon/src/ts-worker.test-fixture.ts
use crate::ts_worker::WorkerPort;
use rt::Result;

/// The worker module of `ts_worker_test.rs`: posts "loaded 42".
pub async fn run(port: WorkerPort<(), String>) -> Result<()> {
    port.post_message("loaded 42".to_owned());
    Ok(())
}
