//! `node:fs/promises` here, the `…Sync` functions of `node:fs` in `sync`.
//! Errors have Node's code, message, `errno`, `syscall` and `path`: test them with `e.code() == Some("ENOENT")`.
//! An operation that was started completes even if its future is dropped, as a Node promise would.
#[cfg(test)]
mod fs_test;
#[cfg(test)]
mod streams_test;
#[cfg(test)]
mod watch_test;
pub mod constants;
mod cp;
mod handle;
mod streams;
pub mod sync;
mod sys;
mod types;
mod watch;

pub use handle::{Dir, FileHandle};
pub use streams::{ReadStream, ReadStreamOptions, WriteStream, WriteStreamOptions, create_read_stream, create_write_stream};
pub use types::*;
pub use watch::{FsEvent, FsWatcher, WatchEvents, WatchOptions, watch, watch_events};

use rt_core::abort::node_abort_error;
use rt_core::runtime::blocking;
use rt_core::abort::AbortSignal;
use rt_core::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Runs `f` off the event loop; an abort makes the check it is given fail, and the whole thing with an `AbortError`.
pub(crate) async fn abortable<T: Send + 'static>(
    signal: Option<AbortSignal>,
    f: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<T> + Send + 'static,
) -> Result<T> {
    let Some(signal) = signal else { return blocking(|| f(&|| Ok(()))).await };
    if signal.aborted() {
        return Err(node_abort_error(signal.reason()));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let id = {
        let stop = stop.clone();
        signal.on_abort(move |_| stop.store(true, Ordering::Relaxed))
    };
    let check = stop.clone();
    let result = blocking(move || f(&|| if check.load(Ordering::Relaxed) { Err(Error::new("aborted")) } else { Ok(()) })).await;
    signal.off(id);
    if result.is_err() && stop.load(Ordering::Relaxed) { Err(node_abort_error(signal.reason())) } else { result }
}
async fn on<T: Send + 'static>(path: &str, f: impl FnOnce(&str) -> Result<T> + Send + 'static) -> Result<T> {
    let path = path.to_owned();
    blocking(move || f(&path)).await
}
async fn on_two<T: Send + 'static>(a: &str, b: &str, f: impl FnOnce(&str, &str) -> Result<T> + Send + 'static) -> Result<T> {
    let (a, b) = (a.to_owned(), b.to_owned());
    blocking(move || f(&a, &b)).await
}

/// `readFile(path)`.
pub async fn read_file(path: &str) -> Result<Vec<u8>> {
    read_file_with(path, ReadFileOptions::new()).await
}
/// `readFile(path, "utf8")`: invalid bytes read as U+FFFD, a BOM stays.
pub async fn read_file_to_string(path: &str) -> Result<String> {
    read_decoded(path, sync::into_text).await
}
/// `readFile(path, encoding)`.
pub async fn read_file_encoded(path: &str, encoding: Encoding) -> Result<String> {
    read_decoded(path, move |bytes| encoding.decode(&bytes)).await
}
async fn read_decoded(path: &str, decode: impl FnOnce(Vec<u8>) -> String + Send + 'static) -> Result<String> {
    let (text, read) = on(path, |p| sync::read_file(p).map(|bytes| { let read = bytes.len(); (decode(bytes), read) })).await?;
    crate::testing::file_read(path, read);
    Ok(text)
}
/// `readFile(path, { flag, signal })`.
pub async fn read_file_with(path: &str, o: ReadFileOptions) -> Result<Vec<u8>> {
    let file = path.to_owned();
    let bytes = abortable(o.signal, move |check| sync::read_path(&file, o.flag.unwrap_or("r"), check)).await?;
    crate::testing::file_read(path, bytes.len());
    Ok(bytes)
}
/// `writeFile(path, data)`.
pub async fn write_file(path: &str, data: impl AsRef<[u8]>) -> Result<()> {
    write_file_with(path, data, WriteFileOptions::new()).await
}
/// `writeFile(path, data, { mode, flag, flush, signal })`.
pub async fn write_file_with(path: &str, data: impl AsRef<[u8]>, o: WriteFileOptions) -> Result<()> {
    crate::testing::file_write_held(path, data.as_ref()).await?;
    let (path, data) = (path.to_owned(), data.as_ref().to_vec());
    abortable(o.signal, move |check| sync::write_path(&path, &data, o.flag.unwrap_or("w"), o.mode, o.flush, check)).await
}
/// `appendFile(path, data)`.
pub async fn append_file(path: &str, data: impl AsRef<[u8]>) -> Result<()> {
    append_file_with(path, data, WriteFileOptions::new()).await
}
/// `appendFile(path, data, { mode, flag, flush, signal })`.
pub async fn append_file_with(path: &str, data: impl AsRef<[u8]>, mut o: WriteFileOptions) -> Result<()> {
    o.flag = o.flag.or(Some("a"));
    write_file_with(path, data, o).await
}
/// `open(path, flags)`: `"r"`, `"wx"`, … or `constants::O_*` bits.
pub async fn open<'a>(path: &str, flags: impl Into<OpenFlags<'a>>) -> Result<FileHandle> {
    open_with_mode(path, flags, 0o666).await
}
/// `open(path, flags, mode)`.
pub async fn open_with_mode<'a>(path: &str, flags: impl Into<OpenFlags<'a>>, mode: i64) -> Result<FileHandle> {
    sync::valid(path, "path")?;
    let bits = i64::from(flags.into().bits()?);
    on(path, move |p| sync::open_with_mode(p, bits, mode).map(handle::File::new)).await.map(FileHandle::new)
}
/// `opendir(path)`: read entry by entry, in the directory's own order.
pub async fn opendir(path: &str) -> Result<Dir> {
    Dir::open(path).await
}

/// `access(path, mode)`: `mode` is `constants::F_OK`, `R_OK`, ….
pub async fn access(path: &str, mode: i64) -> Result<()> {
    on(path, move |p| sync::access(p, mode)).await
}
/// Whether `access(path)` succeeds.
pub async fn exists(path: &str) -> bool {
    on(path, |p| Ok(sync::exists(p))).await.unwrap_or(false)
}
/// `stat(path)`.
pub async fn stat(path: &str) -> Result<Stats> {
    on(path, sync::stat).await
}
/// `lstat(path)`: a link itself.
pub async fn lstat(path: &str) -> Result<Stats> {
    on(path, sync::lstat).await
}
/// `stat(path)`, `None` where nothing is.
pub async fn stat_opt(path: &str) -> Result<Option<Stats>> {
    on(path, sync::stat_opt).await
}
/// `lstat(path)`, `None` where nothing is.
pub async fn lstat_opt(path: &str) -> Result<Option<Stats>> {
    on(path, sync::lstat_opt).await
}
/// `statfs(path)`.
pub async fn statfs(path: &str) -> Result<StatFs> {
    on(path, sync::statfs).await
}
/// `mkdir(path, options)`: with `recursive`, the first directory it had to make, if any.
pub async fn mkdir(path: &str, options: MkdirOptions) -> Result<Option<String>> {
    on(path, move |p| sync::mkdir_promise(p, options)).await
}
/// `mkdtemp(prefix)`: the directory it made, `prefix` and six random characters.
pub async fn mkdtemp(prefix: &str) -> Result<String> {
    on(prefix, sync::mkdtemp).await
}
/// `rm(path, options)`.
pub async fn rm(path: &str, options: RmOptions) -> Result<()> {
    on(path, move |p| {
        sync::valid(p, "path")?;
        sync::rm_promise(p, &options).map_err(Error::frameless)
    })
    .await
}
/// `rmdir(path)`: an empty directory.
pub async fn rmdir(path: &str) -> Result<()> {
    on(path, sync::rmdir).await
}
/// `unlink(path)`.
pub async fn unlink(path: &str) -> Result<()> {
    on(path, sync::unlink).await
}
/// `rename(oldPath, newPath)`.
pub async fn rename(old_path: &str, new_path: &str) -> Result<()> {
    on_two(old_path, new_path, sync::rename).await
}
/// `copyFile(src, dest, mode)`: `mode` is 0 or `COPYFILE_*` bits.
pub async fn copy_file(src: &str, dest: &str, mode: i64) -> Result<()> {
    on_two(src, dest, move |a, b| sync::copy_file(a, b, mode)).await
}
/// `cp(src, dest, options)`: a file, or with `recursive` a tree.
pub async fn cp(src: &str, dest: &str, options: CpOptions) -> Result<()> {
    on_two(src, dest, move |a, b| sync::cp(a, b, options)).await
}
/// `link(existingPath, newPath)`.
pub async fn link(existing_path: &str, new_path: &str) -> Result<()> {
    on_two(existing_path, new_path, sync::link).await
}
/// `symlink(target, path)`. Node's third argument means nothing outside Windows.
pub async fn symlink(target: &str, path: &str) -> Result<()> {
    on_two(target, path, sync::symlink).await
}
/// `readlink(path)`.
pub async fn readlink(path: &str) -> Result<String> {
    on(path, |p| {
        sync::valid(p, "oldPath")?;
        sync::readlink(p)
    })
    .await
}
/// `realpath(path)`.
pub async fn realpath(path: &str) -> Result<String> {
    on(path, sync::realpath_native).await
}
/// `readdir(path)`: names, sorted by byte.
pub async fn readdir(path: &str) -> Result<Vec<String>> {
    on(path, sync::readdir).await
}
/// `readdir(path, { withFileTypes: true })`.
pub async fn readdir_types(path: &str) -> Result<Vec<Dirent>> {
    on(path, sync::readdir_types).await
}
/// `readdir(path, { recursive: true })`: paths relative to `path`. Follows links to directories.
pub async fn readdir_recursive(path: &str) -> Result<Vec<String>> {
    on(path, |p| {
        sync::valid(p, "path")?;
        sync::readdir_recursive_promise(p)
    })
    .await
}
/// `readdir(path, { recursive: true, withFileTypes: true })`. Does not follow links.
pub async fn readdir_types_recursive(path: &str) -> Result<Vec<Dirent>> {
    on(path, |p| {
        sync::valid(p, "path")?;
        sync::readdir_types_recursive_promise(p)
    })
    .await
}
/// `chmod(path, mode)`.
pub async fn chmod(path: &str, mode: i64) -> Result<()> {
    on(path, move |p| sync::chmod(p, mode)).await
}
/// `chown(path, uid, gid)`; -1 leaves one as it is.
pub async fn chown(path: &str, uid: i64, gid: i64) -> Result<()> {
    on(path, move |p| sync::chown(p, uid, gid)).await
}
/// `lchown(path, uid, gid)`: a link itself.
pub async fn lchown(path: &str, uid: i64, gid: i64) -> Result<()> {
    on(path, move |p| sync::lchown(p, uid, gid)).await
}
/// `utimes(path, atime, mtime)`: seconds, or `FileTime::date(ms)`.
pub async fn utimes(path: &str, atime: impl Into<FileTime>, mtime: impl Into<FileTime>) -> Result<()> {
    let (atime, mtime) = (atime.into(), mtime.into());
    on(path, move |p| sync::utimes(p, atime, mtime)).await
}
/// `lutimes(path, atime, mtime)`: a link itself.
pub async fn lutimes(path: &str, atime: impl Into<FileTime>, mtime: impl Into<FileTime>) -> Result<()> {
    let (atime, mtime) = (atime.into(), mtime.into());
    on(path, move |p| sync::lutimes(p, atime, mtime)).await
}
/// `truncate(path, len)`.
pub async fn truncate(path: &str, len: i64) -> Result<()> {
    on(path, move |p| sync::truncate(p, len)).await
}
