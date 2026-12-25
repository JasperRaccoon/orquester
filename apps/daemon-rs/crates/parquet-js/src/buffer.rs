//! Where a file's bytes come from (`node.js`, `utils.js`).
use crate::metadata::DEFAULT_INITIAL_FETCH_SIZE;
use crate::reader::array_buffer_slice;
use async_trait::async_trait;
use bytes::Bytes;
use rt_core::error::system_error;
use rt_core::{Error, Promise, Result, spawn};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::rc::Rc;

/// A file read in ranges, possibly over a network.
#[async_trait(?Send)]
pub trait AsyncBuffer {
    fn byte_length(&self) -> u64;
    /// Bytes `start..end`.
    async fn slice(&self, start: u64, end: u64) -> Result<Bytes>;
}

/// `asyncBufferFromFile(filename)`: opened for every read.
pub async fn async_buffer_from_file(filename: &str) -> Result<FileBuffer> {
    let path = filename.to_string();
    let size = rt_core::blocking(move || Ok(std::fs::metadata(&path).map_err(|e| io_error(&e, "stat", Some(&path)))?.len())).await?;
    Ok(FileBuffer { filename: filename.into(), byte_length: size })
}

/// A file on this host.
#[derive(Clone, Debug)]
pub struct FileBuffer {
    filename: Rc<str>,
    byte_length: u64,
}
fn io_error(e: &std::io::Error, syscall: &str, path: Option<&str>) -> Error {
    system_error(e.raw_os_error().unwrap_or(0), syscall, path, None)
}
#[async_trait(?Send)]
impl AsyncBuffer for FileBuffer {
    fn byte_length(&self) -> u64 {
        self.byte_length
    }
    /// One byte more than asked for, when there is one: `createReadStream`'s `end` is inclusive.
    async fn slice(&self, start: u64, end: u64) -> Result<Bytes> {
        if start > end {
            let message = format!("The value of \"start\" is out of range. It must be <= \"end\" (here: {end}). Received {start}");
            return Err(Error::range_error(message).with_code("ERR_OUT_OF_RANGE"));
        }
        let path = self.filename.to_string();
        let length = (end + 1 - start).min(self.byte_length.saturating_sub(start).max(1));
        rt_core::blocking(move || {
            let file = std::fs::File::open(&path).map_err(|e| io_error(&e, "open", Some(&path)))?;
            let mut buffer = vec![0; length as usize];
            let mut read = 0;
            while read < buffer.len() {
                match file.read_at(&mut buffer[read..], start + read as u64) {
                    Ok(0) => break,
                    Ok(n) => read += n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => return Err(io_error(&e, "read", None)),
                }
            }
            buffer.truncate(read);
            Ok(buffer.into())
        })
        .await
    }
}

/// `cachedAsyncBuffer(file, { minSize })`: remembers every slice, or the whole of a file under `min_size` bytes
/// (512 KiB by default), which it starts to read at once. A failed read is remembered too.
pub fn cached_async_buffer(file: impl AsyncBuffer + 'static, min_size: Option<u64>) -> CachedAsyncBuffer {
    let file: Rc<dyn AsyncBuffer> = Rc::new(file);
    let whole = (file.byte_length() < min_size.unwrap_or(DEFAULT_INITIAL_FETCH_SIZE)).then(|| {
        let file = file.clone();
        spawn(async move { file.slice(0, file.byte_length()).await })
    });
    CachedAsyncBuffer { file, whole, slices: RefCell::default() }
}

type Slice = Promise<Result<Bytes>>;
/// See `cached_async_buffer`.
pub struct CachedAsyncBuffer {
    file: Rc<dyn AsyncBuffer>,
    whole: Option<Slice>,
    slices: RefCell<HashMap<(u64, u64), Slice>>,
}
#[async_trait(?Send)]
impl AsyncBuffer for CachedAsyncBuffer {
    fn byte_length(&self) -> u64 {
        self.file.byte_length()
    }
    async fn slice(&self, start: u64, end: u64) -> Result<Bytes> {
        if let Some(whole) = &self.whole {
            return Ok(array_buffer_slice(&whole.clone().await?, start, end));
        }
        if start > end {
            return Err(Error::new(format!("invalid empty range [{start}, {end}]")));
        }
        let known = self.slices.borrow().get(&(start, end)).cloned();
        let slice = known.unwrap_or_else(|| {
            let file = self.file.clone();
            let slice = spawn(async move { file.slice(start, end).await });
            self.slices.borrow_mut().insert((start, end), slice.clone());
            slice
        });
        slice.await
    }
}

/// A file in memory (an `ArrayBuffer`).
#[async_trait(?Send)]
impl AsyncBuffer for Bytes {
    fn byte_length(&self) -> u64 {
        self.len() as u64
    }
    async fn slice(&self, start: u64, end: u64) -> Result<Bytes> {
        Ok(array_buffer_slice(self, start, end))
    }
}
