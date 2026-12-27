//! `FileHandle` and `Dir`.
use super::sync::{self, into_text};
use super::sys;
use super::types::{Dirent, FileTime, Kind, ReadFileOptions, Stats, WriteFileOptions};
use super::{ReadStream, ReadStreamOptions, WriteStream, WriteStreamOptions, abortable};
use rt_core::events::{Emitter, Subscription};
use rt_core::promise::{Deferred, Promise};
use rt_core::runtime::blocking;
use rt_core::{Error, Result};
use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::os::fd::RawFd;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

/// A descriptor that lives until the last operation on it is over.
pub(crate) struct File(RawFd);
impl File {
    pub fn new(fd: RawFd) -> Self {
        Self(fd)
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = sys::close(self.0);
    }
}

struct Inner {
    file: RefCell<Option<Arc<File>>>,
    /// -1 once closed.
    fd: Cell<RawFd>,
    /// One for being open, one for each operation or stream under way.
    refs: Cell<usize>,
    closing: RefCell<Option<Promise<Result<()>>>>,
    closed: Deferred<Result<()>>,
    on_close: Emitter<()>,
}
/// `fsPromises.FileHandle`. Clones are the same handle; the file closes with `close`, or with the last clone.
#[derive(Clone)]
pub struct FileHandle(Rc<Inner>);
impl std::fmt::Debug for FileHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FileHandle({})", self.fd())
    }
}

/// An operation under way: `close` waits for it.
struct Operation {
    handle: FileHandle,
    file: Arc<File>,
}
impl Drop for Operation {
    fn drop(&mut self) {
        self.handle.unref();
    }
}

impl FileHandle {
    pub(crate) fn new(file: File) -> Self {
        Self(Rc::new(Inner {
            fd: Cell::new(file.0),
            file: RefCell::new(Some(Arc::new(file))),
            refs: Cell::new(1),
            closing: RefCell::default(),
            closed: Deferred::new(),
            on_close: Emitter::new(),
        }))
    }
    /// `handle.fd`; -1 once closed.
    pub fn fd(&self) -> RawFd {
        self.0.fd.get()
    }
    fn begin(&self, call: &str) -> Result<Operation> {
        crate::testing::file_call_fault(call, self.fd())?;
        let Some(file) = self.0.file.borrow().clone() else {
            return Err(Error::new("file closed").with_code("EBADF").with_prop("syscall", call));
        };
        self.add_ref();
        Ok(Operation { handle: self.clone(), file })
    }
    pub(crate) fn add_ref(&self) {
        self.0.refs.set(self.0.refs.get() + 1);
    }
    pub(crate) fn unref(&self) {
        let left = self.0.refs.get().saturating_sub(1);
        self.0.refs.set(left);
        if left > 0 {
            return;
        }
        self.0.fd.set(-1);
        let Some(file) = self.0.file.borrow_mut().take() else { return };
        let closed = self.0.closed.clone();
        tokio::task::spawn_local(async move {
            // With an abandoned operation still on it, that one closes the file.
            closed.resolve(match Arc::try_unwrap(file) {
                Ok(file) => {
                    let fd = file.0;
                    std::mem::forget(file);
                    blocking(move || sync::close(fd)).await
                }
                Err(_) => Ok(()),
            });
        });
    }
    /// `handle.close()`: starts at once, and resolves when the operations under way are over and the file is closed.
    pub fn close(&self) -> Promise<Result<()>> {
        if self.fd() == -1 {
            return self.0.closing.borrow().clone().unwrap_or_else(|| Promise::resolved(Ok(())));
        }
        if let Some(closing) = self.0.closing.borrow().clone() {
            return closing;
        }
        let promise = self.0.closed.promise();
        *self.0.closing.borrow_mut() = Some(promise.clone());
        self.unref();
        self.0.on_close.emit(&());
        promise
    }
    /// `handle.on("close", f)`.
    pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.on_close.on(move |()| f())
    }
    async fn call<T: Send + 'static>(&self, name: &str, f: impl FnOnce(RawFd) -> Result<T> + Send + 'static) -> Result<T> {
        crate::testing::file_call_held(name, self.fd()).await?;
        let op = self.begin(name)?;
        let file = op.file.clone();
        blocking(move || f(file.0)).await
    }

    /// `(await handle.read(buffer, 0, buffer.length, position)).bytesRead`; 0 at the end of the file.
    /// `None` reads on from where the file is.
    pub async fn read(&self, buffer: &mut [u8], position: Option<i64>) -> Result<usize> {
        let got = self.read_up_to(buffer.len(), position).await?;
        buffer[..got.len()].copy_from_slice(&got);
        Ok(got.len())
    }
    /// The same read into a new buffer, cut to what there was: empty at the end of the file.
    pub async fn read_up_to(&self, length: usize, position: Option<i64>) -> Result<Vec<u8>> {
        let fd = self.fd();
        let read = self
            .call("read", move |fd| {
                let mut buffer = vec![0; length];
                let n = sync::read(fd, &mut buffer, position)?;
                buffer.truncate(n);
                Ok(buffer)
            })
            .await?;
        crate::testing::handle_read(fd, read.len());
        Ok(read)
    }
    /// `(await handle.write(data, 0, data.length, position)).bytesWritten`, which may be fewer than given.
    pub async fn write(&self, data: impl AsRef<[u8]>, position: Option<i64>) -> Result<usize> {
        let data = data.as_ref().to_vec();
        self.call("write", move |fd| if data.is_empty() { Ok(0) } else { sync::write(fd, &data, position) }).await
    }
    /// `handle.readFile()`: from where the file is to its end.
    pub async fn read_file(&self) -> Result<Vec<u8>> {
        self.read_file_with(ReadFileOptions::new()).await
    }
    /// `handle.readFile({ signal })`.
    pub async fn read_file_with(&self, o: ReadFileOptions) -> Result<Vec<u8>> {
        let op = self.begin("readFile")?;
        let file = op.file.clone();
        abortable(o.signal, move |check| sync::read_all(file.0, check)).await
    }
    /// `handle.readFile("utf8")`.
    pub async fn read_file_to_string(&self) -> Result<String> {
        self.read_file().await.map(into_text)
    }
    /// `handle.writeFile(data)`, also `appendFile`: everything, where the file is; it does not truncate.
    pub async fn write_file(&self, data: impl AsRef<[u8]>) -> Result<()> {
        self.write_file_with(data, WriteFileOptions::new()).await
    }
    /// `handle.writeFile(data, { signal })`.
    pub async fn write_file_with(&self, data: impl AsRef<[u8]>, o: WriteFileOptions) -> Result<()> {
        let data = data.as_ref().to_vec();
        let op = self.begin("writeFile")?;
        let file = op.file.clone();
        abortable(o.signal, move |check| sync::write_all(file.0, &data, check)).await
    }
    /// `handle.stat()`.
    pub async fn stat(&self) -> Result<Stats> {
        self.call("fstat", sync::fstat).await
    }
    /// `handle.truncate(len)`.
    pub async fn truncate(&self, len: i64) -> Result<()> {
        self.call("ftruncate", move |fd| sync::ftruncate(fd, len)).await
    }
    /// `handle.sync()`.
    pub async fn sync(&self) -> Result<()> {
        crate::testing::file_syncing(self.fd());
        self.call("fsync", sync::fsync).await
    }
    /// `handle.datasync()`.
    pub async fn datasync(&self) -> Result<()> {
        self.call("fdatasync", sync::fdatasync).await
    }
    /// `handle.chmod(mode)`.
    pub async fn chmod(&self, mode: i64) -> Result<()> {
        self.call("fchmod", move |fd| sync::fchmod(fd, mode)).await
    }
    /// `handle.chown(uid, gid)`.
    pub async fn chown(&self, uid: i64, gid: i64) -> Result<()> {
        self.call("fchown", move |fd| sync::fchown(fd, uid, gid)).await
    }
    /// `handle.utimes(atime, mtime)`: seconds, or `FileTime::date(ms)`.
    pub async fn utimes(&self, atime: impl Into<FileTime>, mtime: impl Into<FileTime>) -> Result<()> {
        let (atime, mtime) = (atime.into(), mtime.into());
        self.call("futimes", move |fd| sync::futimes(fd, atime, mtime)).await
    }
    /// `handle.createReadStream(options)`: closes the handle at its end, unless `auto_close` is false.
    pub fn create_read_stream(&self, options: ReadStreamOptions) -> ReadStream {
        ReadStream::on_handle(self, options)
    }
    /// `handle.createWriteStream(options)`: closes the handle at its end, unless `auto_close` is false.
    pub fn create_write_stream(&self, options: WriteStreamOptions) -> WriteStream {
        WriteStream::on_handle(self, options)
    }
}

type Entries = Box<dyn Iterator<Item = Result<(OsString, Kind), i32>> + Send>;
/// `fs.Dir`, from `opendir`. Reads ahead 32 entries at a time.
pub struct Dir {
    path: String,
    entries: Arc<Mutex<Option<Entries>>>,
    buffer: std::collections::VecDeque<Dirent>,
    closed: bool,
}
impl Dir {
    pub(crate) async fn open(path: &str) -> Result<Self> {
        sync::valid(path, "path")?;
        let name = path.to_owned();
        let open = move || sys::entries(OsStr::new(&name)).map_err(|e| rt_core::error::system_error(e, "opendir", Some(&name), None).frameless());
        let entries: Entries = Box::new(blocking(open).await?);
        Ok(Self { path: path.to_owned(), entries: Arc::new(Mutex::new(Some(entries))), buffer: Default::default(), closed: false })
    }
    /// `dir.path`.
    pub fn path(&self) -> &str {
        &self.path
    }
    fn check(&self) -> Result<()> {
        if self.closed { Err(Error::node("Error", "ERR_DIR_CLOSED", "Directory handle was closed")) } else { Ok(()) }
    }
    /// `dir.read()`: the next entry, `None` at the end. `while let Some(entry) = dir.read().await?` is `for await`.
    pub async fn read(&mut self) -> Result<Option<Dirent>> {
        self.check()?;
        if self.buffer.is_empty() {
            let (entries, path) = (self.entries.clone(), self.path.clone());
            let more = blocking(move || {
                let mut entries = entries.lock().unwrap_or_else(PoisonError::into_inner);
                let next = entries.iter_mut().flatten().take(32);
                let named = |e| rt_core::error::system_error(e, "scandir", Some(&path), None).frameless();
                next.map(|e| e.map(|(name, kind)| sync::dirent(&path, name, kind)).map_err(named)).collect::<Result<Vec<_>>>()
            });
            self.buffer.extend(more.await?);
        }
        Ok(self.buffer.pop_front())
    }
    /// `dir.close()`; dropping a `Dir` closes it as well.
    pub async fn close(&mut self) -> Result<()> {
        self.check()?;
        self.closed = true;
        let entries = self.entries.clone();
        blocking(move || {
            *entries.lock().unwrap_or_else(PoisonError::into_inner) = None;
            Ok(())
        })
        .await
    }
}
