//! Loading the library and starting its compute backends, once per process and off the event loop.
use crate::errors::{self, ERR_BACKEND, OK};
use crate::ffi::{Lib, Ptr};
use crate::loader::{Resolved, resolve_library};
use rt_core::{Result, blocking, env};
use std::ffi::{CString, c_int};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// How the backend start ended: the library allows one attempt per process.
static STARTED: OnceLock<Result<&'static Lib>> = OnceLock::new();
/// The library once loaded; held while loading and starting, so concurrent callers share one attempt.
static LOADED: Mutex<Option<&'static Lib>> = Mutex::new(None);

/// `initialize()`. A failed load is retried by the next call; a failed backend start is final.
pub(crate) async fn initialize() -> Result<&'static Lib> {
    if let Some(done) = STARTED.get() {
        return done.clone();
    }
    let resolved = resolve_library()?;
    let cuda = env::truthy("TRANSCRIBE_CUDA_RUNTIME_DIR").filter(|_| resolved.backends.iter().any(|b| b == "cuda"));
    blocking(move || start(&resolved, cuda.map(PathBuf::from))).await
}

fn start(resolved: &Resolved, cuda: Option<PathBuf>) -> Result<&'static Lib> {
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(done) = STARTED.get() {
        return done.clone();
    }
    let lib = match *loaded {
        Some(lib) => lib,
        None => {
            if let Some(dir) = cuda {
                preload_cuda_runtime(&dir);
            }
            let lib: &'static Lib = Box::leak(Box::new(Lib::open(&resolved.library_path)?));
            *loaded = Some(lib);
            lib
        }
    };
    let dir = c_string(&resolved.artifact_dir.to_string_lossy());
    // SAFETY: `dir` outlives the call; the mutex makes this the only start.
    let status = unsafe {
        let mut status = (lib.f.init_backends)(dir.as_ptr());
        if status != OK {
            status = (lib.f.init_backends_default)();
        }
        // Counting forces every device's own start-up, even where nothing was scanned.
        if status == OK && (lib.f.device_count)() <= 0 { ERR_BACKEND } else { status }
    };
    let outcome = match status {
        OK => Ok(lib),
        _ => Err(errors::with_status(
            "BackendError",
            format!(
                "transcribe_init_backends found no usable compute device in {}: {} (status {status})",
                resolved.artifact_dir.display(),
                lib.status_string(status)
            ),
            status,
            None,
        )),
    };
    STARTED.get_or_init(|| outcome).clone()
}

/// The CUDA package leaves the CUDA runtime to the user, who names its directory; loading it with
/// global symbols lets the library's cuda module find it. A missing one is a missing driver: the
/// other backends still work.
fn preload_cuda_runtime(dir: &Path) {
    use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_NOW};
    for (package, name) in [("cuda_runtime", "libcudart.so.12"), ("cublas", "libcublasLt.so.12"), ("cublas", "libcublas.so.12")] {
        let candidates = [dir.join(name), dir.join(package).join("lib").join(name)];
        if let Some(found) = candidates.iter().find(|p| p.exists()) {
            // SAFETY: NVIDIA's runtime, named by the user; its initialisers have no preconditions.
            std::mem::forget(unsafe { Library::open(Some(found), RTLD_NOW | RTLD_GLOBAL) });
        }
    }
}

/// As C gets a JavaScript string: up to its first NUL.
pub(crate) fn c_string(s: &str) -> CString {
    CString::new(s.split('\0').next().unwrap_or_default()).unwrap_or_default()
}

/// A `transcribe_model*`, freed when the last user (a session, a call in flight) lets go.
pub(crate) struct NativeModel {
    pub lib: &'static Lib,
    pub ptr: Ptr,
}
impl Drop for NativeModel {
    fn drop(&mut self) {
        // SAFETY: owned, and every session made from it holds it, so all of them are gone.
        unsafe { (self.lib.f.model_free)(self.ptr) }
    }
}
/// A session handle of either role, freed when its last user lets go.
pub(crate) struct NativeSession {
    pub ptr: Ptr,
    pub free: unsafe extern "C" fn(Ptr),
    pub _model: Arc<NativeModel>,
}
impl Drop for NativeSession {
    fn drop(&mut self) {
        // SAFETY: owned; a call in flight holds its own reference, so none is running.
        unsafe { (self.free)(self.ptr) }
    }
}
// SAFETY: the library's objects are not tied to a thread. It allows one compute per model at a time,
// which the model's `Lock` ensures; the getters read immutable state or run under that lock.
unsafe impl Send for NativeModel {}
unsafe impl Sync for NativeModel {}
unsafe impl Send for NativeSession {}
unsafe impl Sync for NativeSession {}

/// Runs a `…_init` that returns its object through a pointer.
pub(crate) fn out_pointer(lib: &Lib, context: &str, f: impl FnOnce(*mut Ptr) -> c_int) -> Result<Ptr> {
    let mut out: Ptr = std::ptr::null_mut();
    lib.check(f(&mut out), context)?;
    Ok(out)
}
