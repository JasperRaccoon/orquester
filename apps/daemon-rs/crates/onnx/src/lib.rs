//! What the daemon runs its embedding model with: `onnxruntime-node` 1.30 (over the C API of the
//! shared library that package ships) and `@huggingface/tokenizers` 0.2.0.
//!
//! ```text
//! let session = InferenceSession::create(path, SessionOptions { intra_op_num_threads: Some(2), ..Default::default() }).await?;
//! let feeds = IndexMap::from([("input_ids".to_string(), Tensor::new("int64", ids, &[rows, width])?)]);
//! let result = session.run(feeds).await?;
//! let hidden: &[f32] = result["last_hidden_state"].data.as_f32().unwrap_or_default();
//! ```
//!
//! The library is found through `rt_core::npm`, or named by `ORQUESTER_ONNXRUNTIME_LIB`; it is loaded
//! by the first `create` and kept. Not covered, because the daemon does not use it: execution
//! providers other than `cpu`, `externalData`, `preferredOutputLocation`, fetches and run options, the
//! other session options, string tensors, and profiling.
mod api;
mod session;
mod tensor;
pub mod testing;
pub mod tokenizers;

pub use api::{LIBRARY_ENV, library_path};
pub use session::{
    Dimension, GraphOptimizationLevel, InferenceSession, InferenceSessionHandler, ModelSource, SessionOptions, ValueMetadata,
};
pub use tensor::{Tensor, TensorData};
