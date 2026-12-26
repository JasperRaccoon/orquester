//! Port of apps/daemon/src/storage/routes.ts
use super::errors::{StorageError, storage_errors};
use super::scan_service::StorageScanService;
use super::tree::SubtreeQuery;
use super::types::StorageGuardPort;
use fastify::{Fastify, Payload, Query, Reply, Request};
use orq_api_5::api_pkg::{StorageStatusResponse, StorageTreeResponse, storage_routes};
use rt::http::HeaderValue;
use rt::{Result, str16};
use serde::Serialize;
use serde_json::json;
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

/// The result, or a [`StorageError`] as `{ code, message }`; any other error goes on.
fn answer(reply: &Reply, result: Result<impl Serialize>) -> Result<Payload> {
    let error = match result {
        Ok(response) => return Ok(Payload::json(&response)),
        Err(error) => error,
    };
    match error.downcast_ref::<StorageError>() {
        Some(refused) => reply.code(i64::from(refused.status)).send(json!({ "code": refused.code, "message": refused.message })),
        None => Err(error),
    }
}

/// A volume of a request.
fn volume_of(value: Option<&str>) -> Result<&str> {
    let volume = value.filter(|volume| volume.starts_with('/') && str16::len(volume) <= PATH_MAX);
    volume.ok_or_else(|| storage_errors::invalid("`volume` must be a volume's mount point.").into())
}

async fn start_scan(service: &StorageScanService, request: &Request) -> Result<StorageStatusResponse> {
    let body = request.body();
    let volume = volume_of(body.get("volume").and_then(|volume| volume.as_str()))?;
    service.start_scan(volume, None).await
}

async fn tree(deps: &StorageRoutesDeps, query: &Query) -> Result<StorageTreeResponse> {
    let volume = volume_of(query.get("volume"))?;
    let path = query.value("path").map(HeaderValue::as_str);
    if path.is_some_and(|path| !path.is_some_and(|path| path.starts_with('/') && str16::len(path) <= PATH_MAX)) {
        return Err(storage_errors::invalid("`path` must be an absolute path.").into());
    }
    let depth = match query.value("depth").map(HeaderValue::as_str) {
        None => None,
        Some(depth) => {
            let levels = depth.filter(|depth| rt::re!(r"^\d{1,3}$").test(depth)).and_then(|depth| depth.parse().ok());
            Some(levels.ok_or_else(|| storage_errors::invalid("`depth` must be a whole number."))?)
        }
    };
    let path = path.flatten().map(|path| if path == "/" { path } else { path.trim_end_matches('/') }.to_owned());
    deps.service.tree(volume, SubtreeQuery { path, depth, guard: deps.guard.clone() }).await
}

/// `GET /api/system/storage`, `POST|DELETE /api/system/storage/scan` and `GET /api/system/storage/tree` (contracts in the API's
/// `storage`). Both transports; the bearer hook gates them on HTTP like every `/api` route. Refusals are `{ code, message }`. Off Linux the
/// status says `supported: false` and the others answer 501 STORAGE_UNSUPPORTED.
pub fn register_storage_routes(app: &Fastify, deps: StorageRoutesDeps) {
    let service = deps.service.clone();
    app.get(storage_routes::STATUS, move |_, _| {
        let service = service.clone();
        async move { Ok(Payload::json(&service.status().await?)) }
    });
    let service = deps.service.clone();
    app.post(storage_routes::SCAN, move |request, reply| {
        let service = service.clone();
        async move { answer(&reply, start_scan(&service, &request).await) }
    });
    let service = deps.service.clone();
    app.delete(storage_routes::SCAN, move |_, reply| {
        let service = service.clone();
        async move { answer(&reply, service.cancel_scan().await) }
    });
    app.get(storage_routes::TREE, move |request, reply| {
        let deps = deps.clone();
        async move { answer(&reply, tree(&deps, &request.query()).await) }
    });
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
