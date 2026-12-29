//! `ort.InferenceSession` and the Node backend behind it (`inference_session_wrap.cc`).
use crate::api::{self, Handle, Ort, Owned};
use crate::tensor::{Tensor, TensorData, type_id, type_name};
use async_trait::async_trait;
use indexmap::IndexMap;
use rt_core::{Error, Result, blocking, c_string};
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

/// What `InferenceSession::create` reads the model from.
#[derive(Clone, Debug)]
pub enum ModelSource {
    Path(PathBuf),
    Bytes(Arc<Vec<u8>>),
}
macro_rules! from_path {
    ($($t:ty),*) => { $(impl From<$t> for ModelSource { fn from(path: $t) -> Self { Self::Path(path.into()) } })* };
}
from_path!(&str, String, &std::path::Path, PathBuf);
impl From<Vec<u8>> for ModelSource {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(Arc::new(bytes))
    }
}

/// `graphOptimizationLevel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphOptimizationLevel {
    Disabled = 0,
    Basic = 1,
    Extended = 2,
    Layout = 3,
    All = 99,
}
/// `executionMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionMode {
    Sequential = 0,
    Parallel = 1,
}

/// `InferenceSession.SessionOptions`; what is `None` stays ONNX Runtime's default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionOptions {
    /// Only `"cpu"` is available; empty means that. Others are dropped with a warning, or fail
    /// `create` when none is left.
    pub execution_providers: Vec<String>,
    pub intra_op_num_threads: Option<u16>,
    pub inter_op_num_threads: Option<u16>,
    pub graph_optimization_level: Option<GraphOptimizationLevel>,
    pub enable_cpu_mem_arena: Option<bool>,
    pub enable_mem_pattern: Option<bool>,
    pub execution_mode: Option<ExecutionMode>,
    pub log_id: Option<String>,
    /// 0 (verbose) to 4 (fatal).
    pub log_severity_level: Option<u8>,
    /// Where to write the optimised model.
    pub optimized_model_file_path: Option<String>,
    /// `extra`, flattened: `"session.intra_op.allow_spinning"` → `"0"`.
    pub extra: IndexMap<String, String>,
}
/// `InferenceSession.RunOptions`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunOptions {
    pub log_severity_level: Option<u8>,
    pub tag: Option<String>,
}

/// One dimension of a model's input or output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dimension {
    Fixed(i64),
    /// Free, with the model's name for it (possibly empty).
    Symbolic(String),
}
/// `InferenceSession.ValueMetadata`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueMetadata {
    pub name: String,
    /// The element type and shape; `None` when the value is not a tensor (`isTensor: false`).
    pub tensor: Option<(&'static str, Vec<Dimension>)>,
}

/// What an `InferenceSession` runs on: the native session, or a test's fake.
#[async_trait(?Send)]
pub trait InferenceSessionHandler {
    fn input_names(&self) -> Vec<String>;
    fn output_names(&self) -> Vec<String>;
    fn input_metadata(&self) -> Vec<ValueMetadata> {
        Vec::new()
    }
    fn output_metadata(&self) -> Vec<ValueMetadata> {
        Vec::new()
    }
    /// `feeds` holds every input name; `fetches` is the wanted output names.
    async fn run(&self, feeds: IndexMap<String, Tensor>, fetches: Vec<String>, options: RunOptions) -> Result<IndexMap<String, Tensor>>;
    async fn dispose(&self) -> Result<()>;
}

/// `ort.InferenceSession`. Clones are the same session.
#[derive(Clone)]
pub struct InferenceSession {
    handler: Rc<dyn InferenceSessionHandler>,
}
impl InferenceSession {
    /// `InferenceSession.create(source, options)`: loads the model off the event loop.
    pub async fn create(source: impl Into<ModelSource>, options: SessionOptions) -> Result<Self> {
        let source = source.into();
        if let Some(create) = crate::testing::mocked() {
            return create(source, options).await;
        }
        check_providers(&options.execution_providers)?;
        let library = api::library_path()?;
        let native = blocking(move || Native::load(api::load(&library)?, &source, &options)).await?;
        let (inputs, outputs) = (native.inputs.clone(), native.outputs.clone());
        Ok(Self::from_handler(NativeHandler { inputs, outputs, native: RefCell::new(Some(Arc::new(native))) }))
    }
    /// A session over any handler (a test's fake).
    pub fn from_handler(handler: impl InferenceSessionHandler + 'static) -> Self {
        Self { handler: Rc::new(handler) }
    }
    pub fn input_names(&self) -> Vec<String> {
        self.handler.input_names()
    }
    pub fn output_names(&self) -> Vec<String> {
        self.handler.output_names()
    }
    pub fn input_metadata(&self) -> Vec<ValueMetadata> {
        self.handler.input_metadata()
    }
    pub fn output_metadata(&self) -> Vec<ValueMetadata> {
        self.handler.output_metadata()
    }
    /// `session.run(feeds)`: every output, off the event loop. Feeds the model has no input for are ignored.
    pub async fn run(&self, feeds: IndexMap<String, Tensor>) -> Result<IndexMap<String, Tensor>> {
        self.run_with(feeds, None, RunOptions::default()).await
    }
    /// `session.run(feeds, fetches, options)`; `fetches` names the outputs wanted, `None` all of them.
    /// Results are in the model's output order.
    pub async fn run_with(&self, feeds: IndexMap<String, Tensor>, fetches: Option<&[&str]>, options: RunOptions) -> Result<IndexMap<String, Tensor>> {
        let outputs = self.output_names();
        let fetches = match fetches {
            Some([]) => return Err(Error::type_error("'fetches' cannot be an empty array.")),
            Some(names) => names.iter().map(|n| n.to_string()).collect(),
            None => outputs.clone(),
        };
        if let Some(name) = fetches.iter().find(|n| !outputs.contains(n)) {
            return Err(Error::range_error(format!("'fetches' contains invalid output name: {name}.")));
        }
        if let Some(name) = self.input_names().into_iter().find(|n| !feeds.contains_key(n)) {
            return Err(Error::new(format!("input '{name}' is missing in 'feeds'.")));
        }
        self.handler.run(feeds, fetches, options).await
    }
    /// `session.release()`: later runs and a second release fail with "Session already disposed.".
    /// A run in flight finishes; the memory goes after it.
    pub async fn release(&self) -> Result<()> {
        self.handler.dispose().await
    }
}

/// `resolveBackendAndExecutionProviders`, with the CPU backend as the only one.
fn check_providers(requested: &[String]) -> Result<()> {
    let missing: Vec<&String> = requested.iter().filter(|p| *p != "cpu").collect();
    if !missing.is_empty() && missing.len() == requested.len() {
        let errors: Vec<String> = missing.iter().map(|p| format!("[{p}] backend not found.")).collect();
        return Err(Error::new(format!("no available backend found. ERR: {}", errors.join(", "))));
    }
    for provider in missing {
        eprintln!("removing requested execution provider \"{provider}\" from session options because it is not available: backend not found.");
    }
    Ok(())
}

struct NativeHandler {
    inputs: Vec<ValueMetadata>,
    outputs: Vec<ValueMetadata>,
    native: RefCell<Option<Arc<Native>>>,
}
fn disposed() -> Error {
    Error::new("Session already disposed.")
}
#[async_trait(?Send)]
impl InferenceSessionHandler for NativeHandler {
    fn input_names(&self) -> Vec<String> {
        self.inputs.iter().map(|v| v.name.clone()).collect()
    }
    fn output_names(&self) -> Vec<String> {
        self.outputs.iter().map(|v| v.name.clone()).collect()
    }
    fn input_metadata(&self) -> Vec<ValueMetadata> {
        self.inputs.clone()
    }
    fn output_metadata(&self) -> Vec<ValueMetadata> {
        self.outputs.clone()
    }
    async fn run(&self, feeds: IndexMap<String, Tensor>, fetches: Vec<String>, options: RunOptions) -> Result<IndexMap<String, Tensor>> {
        let native = self.native.borrow().clone().ok_or_else(disposed)?;
        blocking(move || native.run(&feeds, &fetches, &options)).await
    }
    async fn dispose(&self) -> Result<()> {
        let native = self.native.take().ok_or_else(disposed)?;
        blocking(move || {
            drop(native);
            Ok(())
        })
        .await
    }
}

/// An `OrtSession`, as `InferenceSessionWrap`. Used off the event loop only.
struct Native {
    ort: &'static Ort,
    session: Owned,
    inputs: Vec<ValueMetadata>,
    outputs: Vec<ValueMetadata>,
}

// SAFETY, for every `unsafe` block of this impl and `to_tensor`/`from_tensor`: the handles passed are
// alive (owned by an `Owned` in scope or by `self`), pointers and lengths come from live vectors, and
// out-parameters are locals of the C type.
impl Native {
    fn load(ort: &'static Ort, source: &ModelSource, options: &SessionOptions) -> Result<Self> {
        let native_options = parse_options(ort, options)?;
        let env = ort.env;
        let session = ort.create(ort.api.release_session, |api, out| match source {
            ModelSource::Path(path) => {
                let path = c_string(&path.to_string_lossy());
                unsafe { (api.create_session)(env, path.as_ptr(), native_options.handle, out) }
            }
            ModelSource::Bytes(bytes) => {
                // An empty `ArrayBuffer` has no address, and the library says so.
                let data = if bytes.is_empty() { ptr::null() } else { bytes.as_ptr().cast() };
                unsafe { (api.create_session_from_array)(env, data, bytes.len(), native_options.handle, out) }
            }
        })?;
        let api = &ort.api;
        let inputs = values(ort, session.handle, api.session_get_input_count, api.session_get_input_name, api.session_get_input_type_info)?;
        let outputs = values(ort, session.handle, api.session_get_output_count, api.session_get_output_name, api.session_get_output_type_info)?;
        Ok(Self { ort, session, inputs, outputs })
    }

    fn run(&self, feeds: &IndexMap<String, Tensor>, fetches: &[String], options: &RunOptions) -> Result<IndexMap<String, Tensor>> {
        let ort = self.ort;
        // OrtDeviceAllocator, OrtMemTypeDefault.
        let memory = ort.create(ort.api.release_memory_info, |api, out| unsafe { (api.create_cpu_memory_info)(0, 0, out) })?;
        let mut inputs = Vec::new();
        for value in &self.inputs {
            if let Some(tensor) = feeds.get(&value.name) {
                inputs.push((c_string(&value.name), from_tensor(ort, tensor, memory.handle)?));
            }
        }
        let names: Vec<&String> = self.outputs.iter().map(|v| &v.name).filter(|n| fetches.contains(n)).collect();
        let c_names: Vec<CString> = names.iter().map(|n| c_string(n)).collect();
        let input_names: Vec<*const c_char> = inputs.iter().map(|(n, _)| n.as_ptr()).collect();
        let input_values: Vec<Handle> = inputs.iter().map(|(_, v)| v.handle).collect();
        let output_names: Vec<*const c_char> = c_names.iter().map(|n| n.as_ptr()).collect();
        let mut output_values: Vec<Handle> = vec![ptr::null_mut(); names.len()];
        let run_options = ort.create(ort.api.release_run_options, |api, out| unsafe { (api.create_run_options)(out) })?;
        if let Some(level) = options.log_severity_level {
            ort.check(unsafe { (ort.api.run_options_set_run_log_severity_level)(run_options.handle, level.into()) })?;
        }
        if let Some(tag) = &options.tag {
            ort.check(unsafe { (ort.api.run_options_set_run_tag)(run_options.handle, c_string(tag).as_ptr()) })?;
        }
        let status = unsafe {
            (ort.api.run)(
                self.session.handle,
                run_options.handle,
                input_names.as_ptr(),
                input_values.as_ptr(),
                input_values.len(),
                output_names.as_ptr(),
                output_names.len(),
                output_values.as_mut_ptr(),
            )
        };
        // Owned before the status is looked at: a failed run may have made some of them.
        let outputs: Vec<Owned> = output_values.into_iter().map(|handle| Owned { handle, release: ort.api.release_value }).collect();
        ort.check(status)?;
        names.into_iter().zip(&outputs).map(|(name, value)| Ok((name.clone(), to_tensor(ort, value.handle)?))).collect()
    }
}

type CountFn = unsafe extern "C" fn(Handle, *mut usize) -> *mut c_void;
type NameFn = unsafe extern "C" fn(Handle, usize, Handle, *mut *mut c_char) -> *mut c_void;
type TypeFn = unsafe extern "C" fn(Handle, usize, *mut Handle) -> *mut c_void;

/// The names, types and shapes of a session's inputs or outputs.
fn values(ort: &'static Ort, session: Handle, count: CountFn, name: NameFn, type_info: TypeFn) -> Result<Vec<ValueMetadata>> {
    let count = ort.get(0, |_, out| unsafe { count(session, out) })?;
    let mut values = Vec::with_capacity(count);
    for i in 0..count {
        let raw = ort.get(ptr::null_mut(), |_, out| unsafe { name(session, i, ort.allocator, out) })?;
        let name = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        ort.check(unsafe { (ort.api.allocator_free)(ort.allocator, raw.cast()) })?;
        let info = ort.create(ort.api.release_type_info, |_, out| unsafe { type_info(session, i, out) })?;
        let Some((element, dims, symbols)) = tensor_info(ort, info.handle)? else {
            values.push(ValueMetadata { name, tensor: None });
            continue;
        };
        let kind = type_name(element).ok_or_else(|| Error::new(format!("Unsupported data type: {element}")))?;
        let shape = dims.into_iter().zip(symbols).map(|(dim, symbol)| match dim {
            -1 => Ok(Dimension::Symbolic(symbol)),
            0.. => Ok(Dimension::Fixed(dim)),
            _ => Err(Error::new(format!("Invalid dimension: {dim}"))),
        });
        values.push(ValueMetadata { name, tensor: Some((kind, shape.collect::<Result<_>>()?)) });
    }
    Ok(values)
}

/// Element type, dimensions and their symbolic names.
type TensorInfo = (c_int, Vec<i64>, Vec<String>);

/// The shape of an `OrtTypeInfo`; `None` when the value is not a tensor.
fn tensor_info(ort: &'static Ort, info: Handle) -> Result<Option<TensorInfo>> {
    // ONNX_TYPE_TENSOR
    if ort.get(0, |api, out| unsafe { (api.get_onnx_type_from_type_info)(info, out) })? != 1 {
        return Ok(None);
    }
    // Part of `info`: not released on its own.
    let tensor = ort.get(ptr::null_mut(), |api, out| unsafe { (api.cast_type_info_to_tensor_info)(info, out) })?;
    let element = ort.get(0, |api, out| unsafe { (api.get_tensor_element_type)(tensor, out) })?;
    let count = ort.get(0, |api, out| unsafe { (api.get_dimensions_count)(tensor, out) })?;
    let mut dims = vec![0i64; count];
    let mut symbols = vec![ptr::null::<c_char>(); count];
    ort.check(unsafe { (ort.api.get_dimensions)(tensor, dims.as_mut_ptr(), count) })?;
    ort.check(unsafe { (ort.api.get_symbolic_dimensions)(tensor, symbols.as_mut_ptr(), count) })?;
    let symbols = symbols.into_iter().map(|s| match s.is_null() {
        true => String::new(),
        false => unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned(),
    });
    Ok(Some((element, dims, symbols.collect())))
}

/// `ParseSessionOptions`.
fn parse_options(ort: &'static Ort, options: &SessionOptions) -> Result<Owned> {
    let native = ort.create(ort.api.release_session_options, |api, out| unsafe { (api.create_session_options)(out) })?;
    let (api, handle) = (&ort.api, native.handle);
    unsafe {
        if let Some(n) = options.intra_op_num_threads {
            ort.check((api.set_intra_op_num_threads)(handle, n.into()))?;
        }
        if let Some(n) = options.inter_op_num_threads {
            ort.check((api.set_inter_op_num_threads)(handle, n.into()))?;
        }
        if let Some(level) = options.graph_optimization_level {
            ort.check((api.set_session_graph_optimization_level)(handle, level as c_int))?;
        }
        if let Some(on) = options.enable_cpu_mem_arena {
            ort.check((if on { api.enable_cpu_mem_arena } else { api.disable_cpu_mem_arena })(handle))?;
        }
        if let Some(on) = options.enable_mem_pattern {
            ort.check((if on { api.enable_mem_pattern } else { api.disable_mem_pattern })(handle))?;
        }
        if let Some(path) = &options.optimized_model_file_path {
            ort.check((api.set_optimized_model_file_path)(handle, c_string(path).as_ptr()))?;
        }
        for (key, value) in &options.extra {
            ort.check((api.add_session_config_entry)(handle, c_string(key).as_ptr(), c_string(value).as_ptr()))?;
        }
        if let Some(mode) = options.execution_mode {
            ort.check((api.set_session_execution_mode)(handle, mode as c_int))?;
        }
        if let Some(id) = &options.log_id {
            ort.check((api.set_session_log_id)(handle, c_string(id).as_ptr()))?;
        }
        if let Some(level) = options.log_severity_level {
            ort.check((api.set_session_log_severity_level)(handle, level.into()))?;
        }
    }
    Ok(native)
}

/// `NapiValueToOrtValue`. The value points into `tensor`, which must outlive it.
fn from_tensor(ort: &'static Ort, tensor: &Tensor, memory: Handle) -> Result<Owned> {
    let (dims, count) = (tensor.dims.as_ptr(), tensor.dims.len());
    let element = type_id(tensor.kind).ok_or_else(|| Error::type_error(format!("Tensor.type is not supported: {}", tensor.kind)))?;
    let release = ort.api.release_value;
    if let Some((data, bytes)) = tensor.data.bytes() {
        return ort.create(release, |api, out| unsafe {
            // Declared mutable, but inputs are only read.
            (api.create_tensor_with_data_as_ort_value)(memory, data.cast_mut().cast(), bytes, dims, count, element, out)
        });
    }
    let value = ort.create(release, |api, out| unsafe { (api.create_tensor_as_ort_value)(ort.allocator, dims, count, element, out) })?;
    let strings: Vec<CString> = tensor.data.as_strings().unwrap_or_default().iter().map(|s| c_string(s)).collect();
    if !strings.is_empty() {
        let pointers: Vec<*const c_char> = strings.iter().map(|s| s.as_ptr()).collect();
        ort.check(unsafe { (ort.api.fill_string_tensor)(value.handle, pointers.as_ptr(), pointers.len()) })?;
    }
    Ok(value)
}

/// `OrtValueToNapiValue`: a copy.
fn to_tensor(ort: &'static Ort, value: Handle) -> Result<Tensor> {
    let info = ort.create(ort.api.release_type_info, |api, out| unsafe { (api.get_type_info)(value, out) })?;
    let Some((element, dims, _)) = tensor_info(ort, info.handle)? else {
        return Err(Error::new("Non tensor type is temporarily not supported."));
    };
    let kind = type_name(element).filter(|_| element < 14).ok_or_else(|| Error::new(format!("Tensor type ({element}) is not supported.")))?;
    let tensor_info = ort.get(ptr::null_mut(), |api, out| unsafe { (api.cast_type_info_to_tensor_info)(info.handle, out) })?;
    let size = ort.get(0, |api, out| unsafe { (api.get_tensor_shape_element_count)(tensor_info, out) })?;
    if kind == "string" {
        return Tensor::new(kind, strings(ort, value, size)?, &dims);
    }
    let raw = ort.get(ptr::null_mut(), |api, out| unsafe { (api.get_tensor_mutable_data)(value, out) })?;
    fn copy<T: Copy>(raw: *const c_void, size: usize) -> TensorData
    where
        Vec<T>: Into<TensorData>,
    {
        match size {
            0 => Vec::new().into(),
            // SAFETY: the library holds `size` aligned elements of the C type `T` there.
            _ => unsafe { std::slice::from_raw_parts(raw.cast::<T>(), size) }.to_vec().into(),
        }
    }
    let data = match element {
        1 => copy::<f32>(raw, size),
        2 | 9 => copy::<u8>(raw, size),
        3 => copy::<i8>(raw, size),
        4 | 10 => copy::<u16>(raw, size),
        5 => copy::<i16>(raw, size),
        6 => copy::<i32>(raw, size),
        7 => copy::<i64>(raw, size),
        11 => copy::<f64>(raw, size),
        12 => copy::<u32>(raw, size),
        _ => copy::<u64>(raw, size),
    };
    Tensor::new(kind, data, &dims)
}

fn strings(ort: &'static Ort, value: Handle, size: usize) -> Result<Vec<String>> {
    if size == 0 {
        return Ok(Vec::new());
    }
    let length = ort.get(0, |api, out| unsafe { (api.get_string_tensor_data_length)(value, out) })?;
    let (mut bytes, mut offsets) = (vec![0u8; length + 1], vec![0usize; size]);
    ort.check(unsafe { (ort.api.get_string_tensor_content)(value, bytes.as_mut_ptr().cast(), length, offsets.as_mut_ptr(), size) })?;
    offsets.push(length);
    let text = offsets.windows(2).map(|w| String::from_utf8_lossy(bytes.get(w[0]..w[1]).unwrap_or_default()).into_owned());
    Ok(text.collect())
}

#[cfg(test)]
#[path = "session_test.rs"]
mod session_test;
