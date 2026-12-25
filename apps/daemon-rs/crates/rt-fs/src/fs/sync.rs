//! The synchronous functions of `node:fs`: `readFileSync` is `fs::sync::read_file`, and so on.
//! They block the event loop, as in Node. Those on a bare descriptor (`open`, `read`, …) are here too.
use super::sys::{self, Sys};
use super::types::*;
use crate::errors::{Context, node_system_error};
use crate::path;
use rt_core::error::system_error;
use rt_core::{Error, Result};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, OsStr, OsString};
use std::os::fd::RawFd;

/// What `getValidatedPath` refuses.
pub(crate) fn valid(path: &str, name: &str) -> Result<()> {
    if !path.contains('\0') {
        return Ok(());
    }
    let text = format!("The argument '{name}' must be a string, Uint8Array, or URL without null bytes. Received {}", inspect(path));
    Err(Error::node("TypeError", "ERR_INVALID_ARG_VALUE", text))
}
/// Names the call and its paths in what the kernel said.
fn at<T>(r: Sys<T>, syscall: &str, path: &str) -> Result<T> {
    r.map_err(|e| system_error(e, syscall, Some(path), None))
}
fn between<T>(r: Sys<T>, syscall: &str, path: &str, dest: &str) -> Result<T> {
    r.map_err(|e| system_error(e, syscall, Some(path), Some(dest)))
}
fn on_fd<T>(r: Sys<T>, syscall: &str) -> Result<T> {
    r.map_err(|e| system_error(e, syscall, None, None))
}
fn os(s: &str) -> &OsStr {
    OsStr::new(s)
}
fn lossy(s: OsString) -> String {
    s.into_string().unwrap_or_else(|s| s.to_string_lossy().into_owned())
}
fn too_large(size: i64) -> Error {
    Error::node("RangeError", "ERR_FS_FILE_TOO_LARGE", format!("File size ({size}) is greater than 2 GiB"))
}

/// An open descriptor that closes itself.
struct Opened(RawFd);
impl Opened {
    fn close(self) -> Result<()> {
        let fd = self.0;
        std::mem::forget(self);
        close(fd)
    }
}
impl Drop for Opened {
    fn drop(&mut self) {
        let _ = sys::close(self.0);
    }
}

// --- descriptors ---------------------------------------------------------------------------------

/// `openSync(path, flags)`; close the descriptor with `close`.
pub fn open<'a>(path: &str, flags: impl Into<OpenFlags<'a>>) -> Result<RawFd> {
    open_with_mode(path, flags, 0o666)
}
/// `openSync(path, flags, mode)`.
pub fn open_with_mode<'a>(path: &str, flags: impl Into<OpenFlags<'a>>, mode: i64) -> Result<RawFd> {
    valid(path, "path")?;
    at(sys::open(os(path), flags.into().bits()?, mode), "open", path)
}
/// `closeSync(fd)`.
pub fn close(fd: RawFd) -> Result<()> {
    on_fd(sys::close(fd), "close")
}
/// `readSync(fd, buffer, 0, buffer.length, position)`: how many bytes; `None` reads on from where the file is.
pub fn read(fd: RawFd, buffer: &mut [u8], position: Option<i64>) -> Result<usize> {
    if buffer.is_empty() {
        return Ok(0);
    }
    on_fd(sys::read(fd, buffer, position.filter(|p| *p >= 0)), "read")
}
/// `writeSync(fd, data, …, position)`: how many bytes, which may be fewer than given.
pub fn write(fd: RawFd, data: impl AsRef<[u8]>, position: Option<i64>) -> Result<usize> {
    on_fd(sys::write(fd, data.as_ref(), position.filter(|p| *p >= 0)), "write")
}
/// `fstatSync(fd)`.
pub fn fstat(fd: RawFd) -> Result<Stats> {
    on_fd(sys::fstat(fd), "fstat")
}
/// `fsyncSync(fd)`.
pub fn fsync(fd: RawFd) -> Result<()> {
    on_fd(sys::fsync(fd), "fsync")
}
/// `fdatasyncSync(fd)`.
pub fn fdatasync(fd: RawFd) -> Result<()> {
    on_fd(sys::fdatasync(fd), "fdatasync")
}
/// `ftruncateSync(fd, len)`.
pub fn ftruncate(fd: RawFd, len: i64) -> Result<()> {
    on_fd(sys::ftruncate(fd, len.max(0)), "ftruncate")
}
/// `fchmodSync(fd, mode)`.
pub fn fchmod(fd: RawFd, mode: i64) -> Result<()> {
    on_fd(sys::fchmod(fd, mode), "fchmod")
}
/// `fchownSync(fd, uid, gid)`.
pub fn fchown(fd: RawFd, uid: i64, gid: i64) -> Result<()> {
    on_fd(sys::fchown(fd, uid, gid), "fchown")
}
/// `futimesSync(fd, atime, mtime)`.
pub fn futimes(fd: RawFd, atime: impl Into<FileTime>, mtime: impl Into<FileTime>) -> Result<()> {
    on_fd(sys::futimes(fd, atime.into(), mtime.into()), "futime")
}

// --- whole files ---------------------------------------------------------------------------------

/// Reads from where `fd` is. `check` runs before each chunk, so that a signal can stop it.
pub(crate) fn read_all(fd: RawFd, check: &dyn Fn() -> Result<()>) -> Result<Vec<u8>> {
    const CHUNK: usize = 512 * 1024;
    let stats = fstat(fd)?;
    let size = if stats.is_file() { stats.size } else { 0 };
    if size > i64::from(i32::MAX) {
        return Err(too_large(size));
    }
    // A size of 0 is not to be believed (/proc, pipes); any other one is, even if the file grows meanwhile.
    let mut out = Vec::with_capacity(size as usize);
    loop {
        check()?;
        let have = out.len();
        let want = if size > 0 { (size as usize - have).min(CHUNK) } else { 64 * 1024 };
        out.resize(have + want, 0);
        let n = read(fd, &mut out[have..], None)?;
        out.truncate(have + n);
        if n == 0 || out.len() == size as usize {
            return Ok(out);
        }
    }
}
/// Writes everything where `fd` is.
pub(crate) fn write_all(fd: RawFd, data: &[u8], check: &dyn Fn() -> Result<()>) -> Result<()> {
    const CHUNK: usize = 512 * 1024;
    let mut rest = data;
    while !rest.is_empty() {
        check()?;
        let n = write(fd, &rest[..rest.len().min(CHUNK)], None)?;
        rest = &rest[n..];
    }
    Ok(())
}
pub(crate) fn read_path(path: &str, flag: &str, check: &dyn Fn() -> Result<()>) -> Result<Vec<u8>> {
    let fd = Opened(open(path, flag)?);
    let out = read_all(fd.0, check)?;
    fd.close()?;
    Ok(out)
}
pub(crate) fn write_path(path: &str, data: &[u8], flag: &str, mode: i64, flush: bool, check: &dyn Fn() -> Result<()>) -> Result<()> {
    let fd = Opened(open_with_mode(path, flag, mode)?);
    write_all(fd.0, data, check)?;
    if flush {
        fsync(fd.0)?;
    }
    fd.close()
}
fn unchecked() -> Result<()> {
    Ok(())
}
/// `readFileSync(path)`.
pub fn read_file(path: &str) -> Result<Vec<u8>> {
    read_path(path, "r", &unchecked)
}
/// `readFileSync(path, "utf8")`: invalid bytes read as U+FFFD, a BOM stays.
pub fn read_file_to_string(path: &str) -> Result<String> {
    Ok(into_text(read_file(path)?))
}
/// `readFileSync(path, encoding)`.
pub fn read_file_encoded(path: &str, encoding: Encoding) -> Result<String> {
    Ok(encoding.decode(&read_file(path)?))
}
/// `readFileSync(fd)`: the rest of an open file, which stays open.
pub fn read_file_fd(fd: RawFd) -> Result<Vec<u8>> {
    read_all(fd, &unchecked)
}
pub(crate) fn into_text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}
/// `writeFileSync(path, data)`.
pub fn write_file(path: &str, data: impl AsRef<[u8]>) -> Result<()> {
    write_file_with(path, data, WriteFileOptions::new())
}
/// `writeFileSync(path, data, { mode, flag, flush })`.
pub fn write_file_with(path: &str, data: impl AsRef<[u8]>, o: WriteFileOptions) -> Result<()> {
    write_path(path, data.as_ref(), o.flag.unwrap_or("w"), o.mode, o.flush, &unchecked)
}
/// `appendFileSync(path, data)`.
pub fn append_file(path: &str, data: impl AsRef<[u8]>) -> Result<()> {
    append_file_with(path, data, WriteFileOptions::new())
}
/// `appendFileSync(path, data, { mode, flag, flush })`.
pub fn append_file_with(path: &str, data: impl AsRef<[u8]>, o: WriteFileOptions) -> Result<()> {
    write_path(path, data.as_ref(), o.flag.unwrap_or("a"), o.mode, o.flush, &unchecked)
}
/// `truncateSync(path, len)`.
pub fn truncate(path: &str, len: i64) -> Result<()> {
    let fd = Opened(open(path, "r+")?);
    ftruncate(fd.0, len)?;
    fd.close()
}
/// `copyFileSync(src, dest, mode)`: `mode` is 0 or `COPYFILE_*` bits.
pub fn copy_file(src: &str, dest: &str, mode: i64) -> Result<()> {
    valid(src, "src")?;
    valid(dest, "dest")?;
    between(sys::copy_file(os(src), os(dest), mode), "copyfile", src, dest)
}

// --- paths ---------------------------------------------------------------------------------------

/// `existsSync(path)`.
pub fn exists(path: &str) -> bool {
    sys::access(os(path), super::constants::F_OK).is_ok()
}
/// `accessSync(path, mode)`: `mode` is `constants::F_OK`, `R_OK`, ….
pub fn access(path: &str, mode: i64) -> Result<()> {
    valid(path, "path")?;
    at(sys::access(os(path), mode), "access", path)
}
/// `statSync(path)`.
pub fn stat(path: &str) -> Result<Stats> {
    valid(path, "path")?;
    at(sys::stat(os(path)), "stat", path)
}
/// `lstatSync(path)`.
pub fn lstat(path: &str) -> Result<Stats> {
    valid(path, "path")?;
    at(sys::lstat(os(path)), "lstat", path)
}
/// `statSync(path, { throwIfNoEntry: false })`.
pub fn stat_opt(path: &str) -> Result<Option<Stats>> {
    valid(path, "path")?;
    match sys::stat(os(path)) {
        Err(libc::ENOENT | libc::ENOTDIR) => Ok(None),
        r => at(r, "stat", path).map(Some),
    }
}
/// `lstatSync(path, { throwIfNoEntry: false })`.
pub fn lstat_opt(path: &str) -> Result<Option<Stats>> {
    valid(path, "path")?;
    match sys::lstat(os(path)) {
        Err(libc::ENOENT) => Ok(None),
        r => at(r, "lstat", path).map(Some),
    }
}
/// `statfsSync(path)`.
pub fn statfs(path: &str) -> Result<StatFs> {
    valid(path, "path")?;
    at(sys::statfs(os(path)), "statfs", path)
}
/// `renameSync(oldPath, newPath)`.
pub fn rename(old_path: &str, new_path: &str) -> Result<()> {
    valid(old_path, "oldPath")?;
    valid(new_path, "newPath")?;
    between(sys::rename(os(old_path), os(new_path)), "rename", old_path, new_path)
}
/// `linkSync(existingPath, newPath)`.
pub fn link(existing_path: &str, new_path: &str) -> Result<()> {
    valid(existing_path, "existingPath")?;
    valid(new_path, "newPath")?;
    between(sys::link(os(existing_path), os(new_path)), "link", existing_path, new_path)
}
/// `symlinkSync(target, path)`. Node's third argument means nothing outside Windows.
pub fn symlink(target: &str, path: &str) -> Result<()> {
    valid(target, "target")?;
    valid(path, "path")?;
    between(sys::symlink(os(target), os(path)), "symlink", target, path)
}
/// `readlinkSync(path)`.
pub fn readlink(path: &str) -> Result<String> {
    valid(path, "path")?;
    at(sys::readlink(os(path)), "readlink", path).map(lossy)
}
/// `unlinkSync(path)`.
pub fn unlink(path: &str) -> Result<()> {
    valid(path, "path")?;
    at(sys::unlink(os(path)), "unlink", path)
}
/// `rmdirSync(path)`: an empty directory.
pub fn rmdir(path: &str) -> Result<()> {
    valid(path, "path")?;
    at(sys::rmdir(os(path)), "rmdir", path)
}
/// `chmodSync(path, mode)`.
pub fn chmod(path: &str, mode: i64) -> Result<()> {
    valid(path, "path")?;
    at(sys::chmod(os(path), mode), "chmod", path)
}
/// `chownSync(path, uid, gid)`; -1 leaves one as it is.
pub fn chown(path: &str, uid: i64, gid: i64) -> Result<()> {
    valid(path, "path")?;
    at(sys::chown(os(path), uid, gid), "chown", path)
}
/// `lchownSync(path, uid, gid)`: a link itself.
pub fn lchown(path: &str, uid: i64, gid: i64) -> Result<()> {
    valid(path, "path")?;
    at(sys::lchown(os(path), uid, gid), "lchown", path)
}
/// `utimesSync(path, atime, mtime)`: seconds, or `FileTime::date(ms)`.
pub fn utimes(path: &str, atime: impl Into<FileTime>, mtime: impl Into<FileTime>) -> Result<()> {
    valid(path, "path")?;
    at(sys::utimes(os(path), atime.into(), mtime.into(), true), "utime", path)
}
/// `lutimesSync(path, atime, mtime)`: a link itself.
pub fn lutimes(path: &str, atime: impl Into<FileTime>, mtime: impl Into<FileTime>) -> Result<()> {
    valid(path, "path")?;
    at(sys::utimes(os(path), atime.into(), mtime.into(), false), "lutime", path)
}
/// `mkdtempSync(prefix)`: the directory it made, `prefix` and six random characters.
pub fn mkdtemp(prefix: &str) -> Result<String> {
    valid(prefix, "prefix")?;
    sys::mkdtemp(os(prefix)).map(lossy).map_err(|(e, tried)| system_error(e, "mkdtemp", Some(&lossy(tried)), None))
}

/// `mkdirSync(path, options)`: with `recursive`, the first directory it had to make, if any.
pub fn mkdir(path: &str, options: MkdirOptions) -> Result<Option<String>> {
    valid(path, "path")?;
    if !options.recursive {
        return at(sys::mkdir(os(path), options.mode), "mkdir", path).map(|()| None);
    }
    mkdirp(path, options.mode, false).map_err(|(e, _)| system_error(e, "mkdir", Some(path), None))
}
/// `fsPromises.mkdir`, whose errors name the directory that could not be made on the way.
pub(crate) fn mkdir_promise(path: &str, options: MkdirOptions) -> Result<Option<String>> {
    if !options.recursive {
        return mkdir(path, options);
    }
    valid(path, "path")?;
    mkdirp(path, options.mode, true).map_err(|(e, at)| system_error(e, "mkdir", Some(at), None))
}
/// What comes before the last slash.
fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(dir, _)| dir)
}
/// Err: the errno and the directory it was about. `promise`: how the asynchronous one takes a link to nothing.
fn mkdirp(path: &str, mode: i64, promise: bool) -> Result<Option<String>, (i32, &str)> {
    let mut first = None;
    let mut todo = vec![path];
    let mut missing = None;
    while let Some(next) = todo.pop() {
        match sys::mkdir(os(next), mode) {
            Ok(()) => {
                first.get_or_insert_with(|| next.to_owned());
            }
            Err(e @ (libc::EACCES | libc::ENOSPC | libc::ENOTDIR | libc::EPERM)) => return Err((e, next)),
            // Its parent is there and it still cannot be made, as under /proc: Node tries forever.
            Err(libc::ENOENT) if missing == Some(next) => return Err((libc::ENOENT, next)),
            Err(libc::ENOENT) => {
                missing = Some(next);
                match parent_path(next) {
                    Some(parent) => todo.extend([next, parent]),
                    None if todo.is_empty() => return Err((libc::ENOENT, next)),
                    None => {}
                }
            }
            Err(e) => {
                let within = e == libc::EEXIST && !todo.is_empty();
                match sys::stat(os(next)) {
                    Ok(s) if s.is_directory() => {}
                    Ok(_) if !within => return Err((libc::EEXIST, next)),
                    Err(e) if !within || !promise => return Err((e, next)),
                    _ => return Err((libc::ENOTDIR, next)),
                }
            }
        }
    }
    Ok(first)
}

// --- directories ---------------------------------------------------------------------------------

fn list(path: &str) -> Result<Vec<(OsString, Kind)>> {
    at(sys::scandir(os(path)), "scandir", path)
}
pub(crate) fn dirent(parent: &str, name: OsString, kind: Kind) -> Dirent {
    Dirent { name: lossy(name), parent_path: parent.to_owned(), kind }
}
fn is_dir(path: &str) -> bool {
    sys::stat(os(path)).is_ok_and(|s| s.is_directory())
}
/// `readdirSync(path)`: names, sorted by byte.
pub fn readdir(path: &str) -> Result<Vec<String>> {
    valid(path, "path")?;
    Ok(list(path)?.into_iter().map(|(name, _)| lossy(name)).collect())
}
/// `readdirSync(path, { withFileTypes: true })`.
pub fn readdir_types(path: &str) -> Result<Vec<Dirent>> {
    valid(path, "path")?;
    Ok(list(path)?.into_iter().map(|(name, kind)| dirent(path, name, kind)).collect())
}
/// `readdirSync(path, { recursive: true })`: paths relative to `path`. Follows links to directories.
pub fn readdir_recursive(path: &str) -> Result<Vec<String>> {
    valid(path, "path")?;
    let mut out = Vec::new();
    let mut todo = VecDeque::from([path.to_owned()]);
    while let Some(dir) = todo.pop_front() {
        for (name, _) in list(&dir)? {
            let full = path::join(&[&dir, &lossy(name)]);
            out.push(path::relative(path, &full));
            if is_dir(&full) {
                todo.push_back(full);
            }
        }
    }
    Ok(out)
}
/// `readdirSync(path, { recursive: true, withFileTypes: true })`. Follows links to directories.
pub fn readdir_types_recursive(path: &str) -> Result<Vec<Dirent>> {
    valid(path, "path")?;
    let mut out = Vec::new();
    let mut todo = VecDeque::from([path.to_owned()]);
    while let Some(dir) = todo.pop_front() {
        for (name, kind) in list(&dir)? {
            let entry = dirent(&dir, name, kind);
            let full = path::join(&[&dir, &entry.name]);
            if entry.is_directory() || is_dir(&full) {
                todo.push_back(full);
            }
            out.push(entry);
        }
    }
    Ok(out)
}
/// The promise version of `readdir_recursive`: the same names, deepest directory last first.
pub(crate) fn readdir_recursive_promise(path: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut todo = vec![(path.to_owned(), list(path)?)];
    while let Some((dir, entries)) = todo.pop() {
        for (name, _) in entries {
            let full = path::join(&[&dir, &lossy(name)]);
            out.push(path::relative(path, &full));
            if is_dir(&full) {
                let entries = list(&full)?;
                todo.push((full, entries));
            }
        }
    }
    Ok(out)
}
/// The promise version of `readdir_types_recursive`, which does not follow links.
pub(crate) fn readdir_types_recursive_promise(path: &str) -> Result<Vec<Dirent>> {
    let mut out = Vec::new();
    let mut todo = vec![(path.to_owned(), list(path)?)];
    while let Some((dir, entries)) = todo.pop() {
        for (name, kind) in entries {
            let entry = dirent(&dir, name, kind);
            if entry.is_directory() {
                let full = path::join(&[&dir, &entry.name]);
                let entries = list(&full)?;
                todo.push((full, entries));
            }
            out.push(entry);
        }
    }
    Ok(out)
}

/// `realpathSync(path)`: Node's own walk, whose errors name the element that is missing.
pub fn realpath(path: &str) -> Result<String> {
    valid(path, "path")?;
    let mut p = path::resolve(&[path]);
    let mut links: HashMap<(i64, i64), String> = HashMap::new();
    let mut hard: HashSet<String> = HashSet::new();
    // Where the walk is: `p[..pos]` is resolved.
    let mut pos = 1;
    let mut at_pipe = false;
    while pos < p.len() {
        let previous = p[..pos].to_owned();
        let end = p[pos..].find('/').map(|n| pos + n);
        let base = p[..end.unwrap_or(p.len())].to_owned();
        pos = end.map_or(p.len(), |n| n + 1);
        if hard.contains(&base) {
            if at_pipe {
                break;
            }
            continue;
        }
        let stats = at(sys::lstat(os(&base)), "lstat", &base)?;
        if !stats.is_symbolic_link() {
            hard.insert(base);
            continue;
        }
        let id = (stats.dev, stats.ino);
        let target = match links.get(&id) {
            Some(target) => target.clone(),
            None => {
                let stats = at(sys::stat(os(&base)), "stat", &base)?;
                at_pipe = stats.is_fifo() || stats.is_socket();
                let target = at(sys::readlink(os(&base)), "readlink", &base).map(lossy)?;
                links.insert(id, target.clone());
                target
            }
        };
        p = path::resolve(&[&path::resolve(&[&previous, &target]), &p[pos..]]);
        pos = 1;
    }
    Ok(p)
}
/// `realpathSync.native(path)`, and the promise version.
pub fn realpath_native(path: &str) -> Result<String> {
    valid(path, "path")?;
    at(sys::realpath(os(path)), "realpath", path).map(lossy)
}

// --- rm ------------------------------------------------------------------------------------------

fn is_a_directory(path: &str) -> Error {
    let context = Context { errno: libc::EISDIR, message: Some("is a directory".into()), syscall: "rm", path: Some(path), dest: None };
    node_system_error("ERR_FS_EISDIR", "Path is a directory", context)
}
fn retried(errno: i32) -> bool {
    matches!(errno, libc::EBUSY | libc::EMFILE | libc::ENFILE | libc::ENOTEMPTY | libc::EPERM)
}
fn pause(ms: i64) {
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    }
}
/// `rmSync(path, options)`.
pub fn rm(path: &str, o: RmOptions) -> Result<()> {
    valid(path, "path")?;
    if !o.force || !o.recursive {
        let stats = if o.force { lstat_opt(path)? } else { Some(lstat(path)?) };
        if stats.is_some_and(|s| s.is_directory()) && !o.recursive {
            return Err(is_a_directory(path));
        }
    }
    if matches!(sys::lstat(os(path)), Err(libc::ENOTDIR)) {
        return Ok(());
    }
    let mut tries = 1;
    let errno = loop {
        match remove_all(os(path), o.recursive) {
            Ok(()) | Err(libc::ENOENT) => return Ok(()),
            Err(e) if retried(e) => {
                // The last failure waits too, as in Node.
                pause(tries * o.retry_delay);
                if tries > o.max_retries {
                    break e;
                }
                tries += 1;
            }
            Err(e) => break e,
        }
    };
    let (errno, what) = match errno {
        libc::EPERM => (libc::EPERM, "Operation not permitted"),
        libc::ENOTEMPTY => (libc::EACCES, "Directory not empty"),
        libc::ENOTDIR => (libc::ENOTDIR, "Not a directory"),
        libc::EACCES => (libc::EACCES, "Permission denied"),
        e => {
            let text = unsafe { CStr::from_ptr(libc::strerror(e)) }.to_string_lossy();
            let e = Error::new(format!(", Unknown error: {text} '{path}'")).with_code("");
            return Err(e.with_prop("errno", -4094).with_prop("path", path).with_prop("syscall", "rm"));
        }
    };
    let code = rt_core::error::errno_code(errno).unwrap_or_default();
    let e = Error::new(format!("{code}, {what}: '{path}'")).with_code(code);
    Err(e.with_prop("errno", errno).with_prop("path", path).with_prop("syscall", "rm"))
}
/// `std::filesystem::remove_all`, or `remove`.
fn remove_all(path: &OsStr, recursive: bool) -> Sys<()> {
    match sys::lstat(path) {
        Ok(s) if s.is_directory() => {}
        Ok(_) | Err(libc::ELOOP) => return sys::unlink(path),
        Err(e) => return Err(e),
    }
    if recursive {
        for (name, _) in sys::entries(path)?.collect::<Sys<Vec<_>>>()? {
            match remove_all(&child(path, &name), true) {
                Err(libc::ENOENT) | Ok(()) => {}
                Err(e) => return Err(e),
            }
        }
    }
    sys::rmdir(path)
}
fn child(dir: &OsStr, name: &OsStr) -> OsString {
    let mut full = dir.to_owned();
    full.push("/");
    full.push(name);
    full
}

/// `fsPromises.rm`: Node's `rimraf`, whose errors name the entry that would not go.
pub(crate) fn rm_promise(path: &str, o: &RmOptions) -> Result<()> {
    match lstat(path) {
        Err(e) if o.force && e.code() == Some("ENOENT") => {}
        Err(e) => return Err(e),
        Ok(s) if s.is_directory() && !o.recursive => return Err(is_a_directory(path)),
        Ok(_) => {}
    }
    rimraf(os(path), o).map_err(|f| system_error(f.errno, f.syscall, Some(&f.path.to_string_lossy()), None))
}
struct Failed {
    errno: i32,
    syscall: &'static str,
    path: OsString,
}
fn rimraf(path: &OsStr, o: &RmOptions) -> Result<(), Failed> {
    let mut retries = 0;
    loop {
        match rimraf_once(path, o) {
            Err(f) if f.errno == libc::ENOENT => return Ok(()),
            Err(f) if retried(f.errno) && retries < o.max_retries => {
                retries += 1;
                pause(retries * o.retry_delay);
            }
            r => return r,
        }
    }
}
fn rimraf_once(path: &OsStr, o: &RmOptions) -> Result<(), Failed> {
    let failed = |syscall, errno| Failed { errno, syscall, path: path.to_owned() };
    match sys::lstat(path) {
        Err(libc::ENOENT) => return Ok(()),
        Ok(s) if s.is_directory() => return rimraf_dir(path, o, None),
        _ => {}
    }
    match sys::unlink(path) {
        Ok(()) | Err(libc::ENOENT) => Ok(()),
        Err(e @ (libc::EISDIR | libc::EPERM)) => rimraf_dir(path, o, Some(e)),
        Err(e) => Err(failed("unlink", e)),
    }
}
fn rimraf_dir(path: &OsStr, o: &RmOptions, unlinking: Option<i32>) -> Result<(), Failed> {
    let failed = |syscall, errno| Failed { errno, syscall, path: path.to_owned() };
    match sys::rmdir(path) {
        Ok(()) => return Ok(()),
        Err(libc::ENOTEMPTY | libc::EEXIST | libc::EPERM) => {}
        Err(libc::ENOTDIR) => return unlinking.map_or(Ok(()), |e| Err(failed("unlink", e))),
        Err(e) => return Err(failed("rmdir", e)),
    }
    // Every child goes that can; the first failure is the one told.
    let mut result = Ok(());
    for (name, _) in sys::scandir(path).map_err(|e| failed("scandir", e))? {
        result = result.and(rimraf(&child(path, &name), o));
    }
    result?;
    sys::rmdir(path).map_err(|e| failed("rmdir", e))
}
/// `cpSync(src, dest, options)`: copies as `fsPromises.cp` does.
pub fn cp(src: &str, dest: &str, options: CpOptions) -> Result<()> {
    valid(src, "src")?;
    valid(dest, "dest")?;
    super::cp::cp(src, dest, &options)
}
