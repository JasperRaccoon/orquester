//! Port of apps/daemon/src/storage/routes.ts
use super::scan_service::StorageScanService;
use super::types::StorageGuardPort;
use fastify::Fastify;
use std::rc::Rc;

/// What [`register_storage_routes`] needs.
#[derive(Clone)]
pub struct StorageRoutesDeps {
    /// TS `Pick<StorageScanService, "status" | "startScan" | "cancelScan" | "tree">`.
    pub service: Rc<StorageScanService>,
    pub guard: Rc<dyn StorageGuardPort>,
}

/// In UTF-16 units.
const PATH_MAX: usize = 4096;

/// `GET /api/system/storage`, `POST|DELETE /api/system/storage/scan` and `GET /api/system/storage/tree` (contracts in the API's
/// `storage`). Both transports; the bearer hook gates them on HTTP like every `/api` route. Refusals are `{ code, message }`. Off Linux the
/// status says `supported: false` and the others answer 501 STORAGE_UNSUPPORTED.
pub fn register_storage_routes(app: &Fastify, deps: StorageRoutesDeps) {
    todo!()
}
