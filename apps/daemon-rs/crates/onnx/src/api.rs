//! ONNX Runtime's C API (`onnxruntime_c_api.h`, API version 30), out of the shared library the
//! `onnxruntime-node` package ships.
use rt_core::{Error, Result, npm};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, PoisonError};

const API_VERSION: u32 = 30;
/// Names the shared library to load instead of the one in `node_modules`.
pub const LIBRARY_ENV: &str = "ORQUESTER_ONNXRUNTIME_LIB";

/// Every object of the C API (`OrtSession*`, `OrtValue*`, …).
pub(crate) type Handle = *mut c_void;
type Status = *mut c_void;
type Out<T> = *mut T;

/// The functions used, each with its place in the `OrtApi` table (append-only, so fixed).
macro_rules! ort_api {
    ($($name:ident = $index:literal ($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        pub(crate) struct Api { $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl Api {
            /// # Safety
            /// `table` must be an `OrtApi` of at least version 30.
            unsafe fn new(table: *const *const c_void) -> Self {
                // SAFETY: the index and signature of each entry are the header's.
                unsafe { Self { $($name: std::mem::transmute::<*const c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(*table.add($index)),)* } }
            }
        }
    };
}
ort_api! {
    get_error_message = 2 (Status) -> *const c_char;
    create_env = 3 (c_int, *const c_char, Out<Handle>) -> Status;
    create_session = 7 (Handle, *const c_char, Handle, Out<Handle>) -> Status;
    create_session_from_array = 8 (Handle, *const c_void, usize, Handle, Out<Handle>) -> Status;
    run = 9 (Handle, Handle, *const *const c_char, *const Handle, usize, *const *const c_char, usize, Out<Handle>) -> Status;
    create_session_options = 10 (Out<Handle>) -> Status;
    set_optimized_model_file_path = 11 (Handle, *const c_char) -> Status;
    set_session_execution_mode = 13 (Handle, c_int) -> Status;
    enable_mem_pattern = 16 (Handle) -> Status;
    disable_mem_pattern = 17 (Handle) -> Status;
    enable_cpu_mem_arena = 18 (Handle) -> Status;
    disable_cpu_mem_arena = 19 (Handle) -> Status;
    set_session_log_id = 20 (Handle, *const c_char) -> Status;
    set_session_log_severity_level = 22 (Handle, c_int) -> Status;
    set_session_graph_optimization_level = 23 (Handle, c_int) -> Status;
    set_intra_op_num_threads = 24 (Handle, c_int) -> Status;
    set_inter_op_num_threads = 25 (Handle, c_int) -> Status;
    session_get_input_count = 30 (Handle, Out<usize>) -> Status;
    session_get_output_count = 31 (Handle, Out<usize>) -> Status;
    session_get_input_type_info = 33 (Handle, usize, Out<Handle>) -> Status;
    session_get_output_type_info = 34 (Handle, usize, Out<Handle>) -> Status;
    session_get_input_name = 36 (Handle, usize, Handle, Out<*mut c_char>) -> Status;
    session_get_output_name = 37 (Handle, usize, Handle, Out<*mut c_char>) -> Status;
    create_run_options = 39 (Out<Handle>) -> Status;
    run_options_set_run_log_severity_level = 41 (Handle, c_int) -> Status;
    run_options_set_run_tag = 42 (Handle, *const c_char) -> Status;
    create_tensor_as_ort_value = 48 (Handle, *const i64, usize, c_int, Out<Handle>) -> Status;
    create_tensor_with_data_as_ort_value = 49 (Handle, *mut c_void, usize, *const i64, usize, c_int, Out<Handle>) -> Status;
    get_tensor_mutable_data = 51 (Handle, Out<*mut c_void>) -> Status;
    fill_string_tensor = 52 (Handle, *const *const c_char, usize) -> Status;
    get_string_tensor_data_length = 53 (Handle, Out<usize>) -> Status;
    get_string_tensor_content = 54 (Handle, *mut c_void, usize, *mut usize, usize) -> Status;
    cast_type_info_to_tensor_info = 55 (Handle, Out<Handle>) -> Status;
    get_onnx_type_from_type_info = 56 (Handle, Out<c_int>) -> Status;
    get_tensor_element_type = 60 (Handle, Out<c_int>) -> Status;
    get_dimensions_count = 61 (Handle, Out<usize>) -> Status;
    get_dimensions = 62 (Handle, *mut i64, usize) -> Status;
    get_symbolic_dimensions = 63 (Handle, *mut *const c_char, usize) -> Status;
    get_tensor_shape_element_count = 64 (Handle, Out<usize>) -> Status;
    get_type_info = 66 (Handle, Out<Handle>) -> Status;
    create_cpu_memory_info = 69 (c_int, c_int, Out<Handle>) -> Status;
    allocator_free = 76 (Handle, *mut c_void) -> Status;
    get_allocator_with_default_options = 78 (Out<Handle>) -> Status;
    release_status = 93 (Status);
    release_memory_info = 94 (Handle);
    release_session = 95 (Handle);
    release_value = 96 (Handle);
    release_run_options = 97 (Handle);
    release_type_info = 98 (Handle);
    release_session_options = 100 (Handle);
    add_session_config_entry = 130 (Handle, *const c_char, *const c_char) -> Status;
}

/// The loaded library and its one environment, both kept until the process ends, as the binding does.
pub(crate) struct Ort {
    pub api: Api,
    pub env: Handle,
    /// The default allocator, owned by the library.
    pub allocator: Handle,
}
// SAFETY: the environment, the default allocator and every function here are documented thread-safe.
unsafe impl Send for Ort {}
unsafe impl Sync for Ort {}

impl Ort {
    /// The thrown error of a failed call; frees the status.
    pub fn check(&self, status: Status) -> Result<()> {
        if status.is_null() {
            return Ok(());
        }
        // SAFETY: a non-null status is an OrtStatus this call owns.
        unsafe {
            let message = CStr::from_ptr((self.api.get_error_message)(status)).to_string_lossy().into_owned();
            (self.api.release_status)(status);
            Err(Error::new(message))
        }
    }
    /// Runs a call that writes one result, and returns it.
    pub fn get<T>(&self, zero: T, call: impl FnOnce(&Api, *mut T) -> Status) -> Result<T> {
        let mut out = zero;
        self.check(call(&self.api, &mut out))?;
        Ok(out)
    }
    /// `get` for a call that creates an object, released when dropped.
    pub fn create(&'static self, release: unsafe extern "C" fn(Handle), call: impl FnOnce(&Api, *mut Handle) -> Status) -> Result<Owned> {
        Ok(Owned { handle: self.get(ptr::null_mut(), call)?, release })
    }
}

/// An object of the C API, released when dropped.
pub(crate) struct Owned {
    pub handle: Handle,
    pub release: unsafe extern "C" fn(Handle),
}
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: created by the library and owned here.
            unsafe { (self.release)(self.handle) }
        }
    }
}
// SAFETY: ONNX Runtime objects are not tied to the thread that made them.
unsafe impl Send for Owned {}
// SAFETY: only sessions are shared, and `OrtSession` may be used from several threads at once.
unsafe impl Sync for Owned {}

pub(crate) fn c_string(s: &str) -> CString {
    // C++ passes `c_str()`, which ends at the first NUL.
    CString::new(s.split('\0').next().unwrap_or_default()).unwrap_or_default()
}

/// The shared library `create` loads: `ORQUESTER_ONNXRUNTIME_LIB`, or the one in the installed
/// `onnxruntime-node` package. Fails with `MODULE_NOT_FOUND` when this platform has none.
pub fn library_path() -> Result<PathBuf> {
    if let Some(path) = rt_core::env::truthy(LIBRARY_ENV) {
        return Ok(path.into());
    }
    let not_found = |what: String| Error::new(what).with_code("MODULE_NOT_FOUND");
    let package = npm::package_dir("onnxruntime-node").ok_or_else(|| not_found("Cannot find package 'onnxruntime-node'".into()))?;
    let (platform, files): (_, &[&str]) = match std::env::consts::OS {
        "macos" => ("darwin", &["libonnxruntime.1.dylib", "libonnxruntime.1.30.0.dylib"]),
        other => (other, &["libonnxruntime.so.1"]),
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let dir = package.join("bin/napi-v6").join(platform).join(arch);
    let found = files.iter().map(|f| dir.join(f)).find(|p| p.is_file());
    found.ok_or_else(|| not_found(format!("Cannot find module '{}'", dir.join(files[0]).display())))
}

/// The library, loaded from `path` by the first call; later calls get the same one.
pub(crate) fn load(path: &std::path::Path) -> Result<&'static Ort> {
    static LOADED: Mutex<Option<&'static Ort>> = Mutex::new(None);
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(ort) = *loaded {
        return Ok(ort);
    }
    #[repr(C)]
    struct ApiBase {
        get_api: unsafe extern "C" fn(u32) -> *const *const c_void,
        get_version_string: unsafe extern "C" fn() -> *const c_char,
    }
    let failed = |e: libloading::Error| Error::new(e.to_string()).with_code("ERR_DLOPEN_FAILED");
    // SAFETY: the file is ONNX Runtime by contract; its initialisers have no preconditions, and
    // `OrtGetApiBase` returns a static table.
    let ort = unsafe {
        let library = Box::leak(Box::new(libloading::Library::new(path).map_err(failed)?));
        let base = library.get::<unsafe extern "C" fn() -> *const ApiBase>(b"OrtGetApiBase\0").map_err(failed)?();
        let table = ((*base).get_api)(API_VERSION);
        if table.is_null() {
            let version = CStr::from_ptr(((*base).get_version_string)()).to_string_lossy();
            return Err(Error::new(format!("{} is ONNX Runtime {version}, older than the API version {API_VERSION} needed", path.display())));
        }
        let mut ort = Ort { api: Api::new(table), env: ptr::null_mut(), allocator: ptr::null_mut() };
        ort.env = ort.get(ptr::null_mut(), |api, out| (api.create_env)(2, c"onnxruntime-node".as_ptr(), out))?;
        ort.allocator = ort.get(ptr::null_mut(), |api, out| (api.get_allocator_with_default_options)(out))?;
        ort
    };
    let ort: &'static Ort = Box::leak(Box::new(ort));
    *loaded = Some(ort);
    Ok(ort)
}
