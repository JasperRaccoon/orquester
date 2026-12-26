//! Where a zip's bytes come from (`fd-slicer.js`, `RandomAccessReader`).
use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{LocalBoxStream, StreamExt};
use rt_core::error::system_error;
use rt_core::{Error, Result};
use std::cell::Cell;
use std::os::unix::fs::FileExt;
use std::rc::Rc;
use std::sync::Arc;

/// A readable of the zip library: chunks, then the end or one error.
pub type ReadStream = LocalBoxStream<'static, Result<Bytes>>;

/// The size of one read (the stream's high water mark).
const CHUNK: u64 = 64 * 1024;

/// A zip somewhere else (a box, a URL): only ranged reads are needed.
#[async_trait(?Send)]
pub trait RandomAccessReader {
    /// `_readStreamForRange(start, end)`: bytes `start..end`.
    fn read_stream_for_range(&self, start: u64, end: u64) -> ReadStream;
    /// `length` bytes at `position`; fewer means the end of the data.
    async fn read(&self, position: u64, length: usize) -> Result<Bytes> {
        let mut stream = counted(self.read_stream_for_range(position, position + length as u64), length as u64);
        let mut out = Vec::with_capacity(length);
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out.into())
    }
    /// The stream entry data is read through; the default checks its length.
    fn create_read_stream(&self, start: u64, end: u64) -> ReadStream {
        if start == end { futures::stream::empty().boxed_local() } else { counted(self.read_stream_for_range(start, end), end - start) }
    }
    /// Called once: the zip file and every stream of it are done with the reader.
    fn close(&self) {}
}

/// The reader, closed when the zip file and its streams have all let go of it.
pub(crate) struct Shared(pub Box<dyn RandomAccessReader>);
impl Drop for Shared {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Keeps `reader` open for as long as `stream` lives.
pub(crate) fn holding(reader: Rc<Shared>, stream: ReadStream) -> ReadStream {
    stream
        .map(move |chunk| {
            let _held = &reader;
            chunk
        })
        .boxed_local()
}

/// `AssertByteCountStream`: exactly `expected` bytes, or an error.
pub(crate) fn counted(stream: ReadStream, expected: u64) -> ReadStream {
    futures::stream::unfold(Some((stream, 0u64)), move |state| async move {
        let (mut stream, count) = state?;
        match stream.next().await {
            Some(Ok(chunk)) => {
                let count = count + chunk.len() as u64;
                if count > expected {
                    let message = format!("too many bytes in the stream. expected {}. got at least {count}", crate::number(expected));
                    return Some((Err(Error::new(message)), None));
                }
                Some((Ok(chunk), Some((stream, count))))
            }
            Some(Err(e)) => Some((Err(e), None)),
            None if count < expected => {
                let message = format!("not enough bytes in the stream. expected {}. got only {count}", crate::number(expected));
                Some((Err(Error::new(message)), None))
            }
            None => None,
        }
    })
    .boxed_local()
}

fn io_error(e: &std::io::Error, syscall: &str, path: Option<&str>) -> Error {
    system_error(e.raw_os_error().unwrap_or(0), syscall, path, None)
}

/// A local file (`FdSlicer`). Reads run on the thread pool.
pub(crate) struct FileReader(Arc<std::fs::File>);
impl FileReader {
    pub async fn open(path: &str) -> Result<(Self, u64)> {
        let owned = path.to_string();
        rt_core::blocking(move || {
            if owned.contains('\0') {
                return Err(Error::node(
                    "TypeError",
                    "ERR_INVALID_ARG_VALUE",
                    format!("The argument 'path' must be a string, Uint8Array, or URL without null bytes. Received '{}'", owned.replace('\0', "\\x00")),
                ));
            }
            let file = std::fs::File::open(&owned).map_err(|e| io_error(&e, "open", Some(&owned)))?;
            Self::with_size(file)
        })
        .await
    }
    pub fn with_size(file: std::fs::File) -> Result<(Self, u64)> {
        let size = file.metadata().map_err(|e| io_error(&e, "fstat", None))?.len();
        Ok((Self(Arc::new(file)), size))
    }
    async fn read_at(file: Arc<std::fs::File>, position: u64, length: usize) -> Result<Bytes> {
        const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
        if position > MAX_SAFE_INTEGER {
            let received = separated(position);
            return Err(Error::node(
                "RangeError",
                "ERR_OUT_OF_RANGE",
                format!("The value of \"position\" is out of range. It must be >= -1 && <= 9007199254740991. Received {received}"),
            ));
        }
        rt_core::blocking(move || {
            let mut buffer = vec![0; length];
            loop {
                match file.read_at(&mut buffer, position) {
                    Ok(n) => {
                        buffer.truncate(n);
                        return Ok(buffer.into());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(io_error(&e, "read", None)),
                }
            }
        })
        .await
    }
}
/// A number past 2^32 as Node's range errors print it (`18_446_744_073_709_552_000`).
fn separated(n: u64) -> String {
    let digits = crate::number(n);
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return digits;
    }
    let groups: Vec<&str> = digits.as_bytes().rchunks(3).rev().map(|g| std::str::from_utf8(g).unwrap_or_default()).collect();
    groups.join("_")
}
#[async_trait(?Send)]
impl RandomAccessReader for FileReader {
    fn read_stream_for_range(&self, start: u64, end: u64) -> ReadStream {
        futures::stream::unfold(Some((self.0.clone(), start)), move |state| async move {
            let (file, at) = state?;
            let length = end.saturating_sub(at).min(CHUNK);
            if length == 0 {
                return None;
            }
            match Self::read_at(file.clone(), at, length as usize).await {
                Ok(chunk) if chunk.is_empty() => None,
                Ok(chunk) => {
                    let at = at + chunk.len() as u64;
                    Some((Ok(chunk), Some((file, at))))
                }
                Err(e) => Some((Err(e), None)),
            }
        })
        .boxed_local()
    }
    async fn read(&self, position: u64, length: usize) -> Result<Bytes> {
        Self::read_at(self.0.clone(), position, length).await
    }
    // A short file is the end of the stream, not an error.
    fn create_read_stream(&self, start: u64, end: u64) -> ReadStream {
        self.read_stream_for_range(start, end)
    }
}

/// A zip in memory (`BufferSlicer`).
pub(crate) struct BufferReader(pub Bytes);
impl BufferReader {
    fn range(&self, start: u64, end: u64) -> Bytes {
        let len = self.0.len() as u64;
        let (start, end) = (start.min(len), end.min(len));
        self.0.slice(start as usize..end.max(start) as usize)
    }
}
#[async_trait(?Send)]
impl RandomAccessReader for BufferReader {
    fn read_stream_for_range(&self, start: u64, end: u64) -> ReadStream {
        let mut rest = self.range(start, end);
        futures::stream::poll_fn(move |_| {
            let chunk = rest.split_to(rest.len().min(CHUNK as usize));
            std::task::Poll::Ready((!chunk.is_empty()).then_some(Ok(chunk)))
        })
        .boxed_local()
    }
    async fn read(&self, position: u64, length: usize) -> Result<Bytes> {
        // An entry per call, thousands in a row: let the event loop turn, as `setImmediate` does.
        thread_local!(static READS: Cell<u32> = const { Cell::new(0) });
        if READS.replace(READS.get().wrapping_add(1)).is_multiple_of(64) {
            rt_core::promise::tick().await;
        }
        Ok(self.range(position, position.saturating_add(length as u64)))
    }
    fn create_read_stream(&self, start: u64, end: u64) -> ReadStream {
        self.read_stream_for_range(start, end)
    }
}
