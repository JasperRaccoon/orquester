//! The system calls as libuv makes them. Err is the errno; callers add the call's name and paths.
use super::types::{FileTime, Kind, StatFs, Stats};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::mem::MaybeUninit;
use std::os::fd::RawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

pub type Sys<T> = Result<T, i32>;

fn c(path: &OsStr) -> Sys<CString> {
    // Callers refuse such paths first, with Node's error.
    CString::new(path.as_bytes()).map_err(|_| libc::EINVAL)
}
fn errno() -> i32 {
    crate::errors::last_errno()
}
fn check(rc: libc::c_int) -> Sys<libc::c_int> {
    if rc < 0 { Err(errno()) } else { Ok(rc) }
}
fn retry(mut f: impl FnMut() -> isize) -> Sys<usize> {
    loop {
        match usize::try_from(f()) {
            Ok(n) => return Ok(n),
            Err(_) if errno() == libc::EINTR => {}
            Err(_) => return Err(errno()),
        }
    }
}
fn from_io(e: std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}

// SAFETY, for every call below: paths are NUL-terminated CStrings that outlive the call, buffers are passed with their
// own lengths, and out-parameters are read only after the call succeeded.

pub fn open(path: &OsStr, flags: i32, mode: i64) -> Sys<RawFd> {
    let path = c(path)?;
    retry(|| unsafe { libc::open(path.as_ptr(), flags | libc::O_CLOEXEC, mode as libc::c_uint) as isize }).map(|fd| fd as RawFd)
}
pub fn close(fd: RawFd) -> Sys<()> {
    // EINTR and EINPROGRESS still closed it.
    match check(unsafe { libc::close(fd) }) {
        Err(e) if e != libc::EINTR && e != libc::EINPROGRESS => Err(e),
        _ => Ok(()),
    }
}
pub fn read(fd: RawFd, buf: &mut [u8], position: Option<i64>) -> Sys<usize> {
    retry(|| unsafe {
        match position {
            Some(at) => libc::pread(fd, buf.as_mut_ptr().cast(), buf.len(), at),
            None => libc::read(fd, buf.as_mut_ptr().cast(), buf.len()),
        }
    })
}
pub fn write(fd: RawFd, buf: &[u8], position: Option<i64>) -> Sys<usize> {
    retry(|| unsafe {
        match position {
            Some(at) => libc::pwrite(fd, buf.as_ptr().cast(), buf.len(), at),
            None => libc::write(fd, buf.as_ptr().cast(), buf.len()),
        }
    })
}
#[cfg(not(target_os = "macos"))]
pub fn fsync(fd: RawFd) -> Sys<()> {
    check(unsafe { libc::fsync(fd) }).map(drop)
}
#[cfg(not(target_os = "macos"))]
pub fn fdatasync(fd: RawFd) -> Sys<()> {
    check(unsafe { libc::fdatasync(fd) }).map(drop)
}
/// macOS's own `fsync` leaves the data in the drive's cache.
#[cfg(target_os = "macos")]
pub fn fsync(fd: RawFd) -> Sys<()> {
    let full = |how| check(unsafe { libc::fcntl(fd, how) });
    full(libc::F_FULLFSYNC).or_else(|_| full(libc::F_BARRIERFSYNC)).or_else(|_| check(unsafe { libc::fsync(fd) })).map(drop)
}
#[cfg(target_os = "macos")]
pub fn fdatasync(fd: RawFd) -> Sys<()> {
    fsync(fd)
}
pub fn ftruncate(fd: RawFd, len: i64) -> Sys<()> {
    check(unsafe { libc::ftruncate(fd, len) }).map(drop)
}
pub fn fchmod(fd: RawFd, mode: i64) -> Sys<()> {
    check(unsafe { libc::fchmod(fd, mode as libc::mode_t) }).map(drop)
}
pub fn fchown(fd: RawFd, uid: i64, gid: i64) -> Sys<()> {
    check(unsafe { libc::fchown(fd, uid as libc::uid_t, gid as libc::gid_t) }).map(drop)
}

#[cfg(target_os = "linux")]
fn statx(dir: RawFd, path: &std::ffi::CStr, flags: i32) -> Sys<Stats> {
    let mut out = MaybeUninit::<libc::statx>::zeroed();
    let mask = libc::STATX_BASIC_STATS | libc::STATX_BTIME;
    check(unsafe { libc::statx(dir, path.as_ptr(), flags, mask, out.as_mut_ptr()) })?;
    let s = unsafe { out.assume_init() };
    let ns = |t: libc::statx_timestamp| (t.tv_sec, i64::from(t.tv_nsec));
    Ok(Stats {
        dev: libc::makedev(s.stx_dev_major, s.stx_dev_minor) as i64,
        ino: s.stx_ino as i64,
        mode: s.stx_mode.into(),
        nlink: s.stx_nlink.into(),
        uid: s.stx_uid.into(),
        gid: s.stx_gid.into(),
        rdev: libc::makedev(s.stx_rdev_major, s.stx_rdev_minor) as i64,
        size: s.stx_size as i64,
        blksize: s.stx_blksize.into(),
        blocks: s.stx_blocks as i64,
        atime: ns(s.stx_atime).into(),
        mtime: ns(s.stx_mtime).into(),
        ctime: ns(s.stx_ctime).into(),
        birthtime: ns(s.stx_btime).into(),
    })
}
#[cfg(target_os = "linux")]
pub fn stat(path: &OsStr) -> Sys<Stats> {
    statx(libc::AT_FDCWD, &c(path)?, 0)
}
#[cfg(target_os = "linux")]
pub fn lstat(path: &OsStr) -> Sys<Stats> {
    statx(libc::AT_FDCWD, &c(path)?, libc::AT_SYMLINK_NOFOLLOW)
}
#[cfg(target_os = "linux")]
pub fn fstat(fd: RawFd) -> Sys<Stats> {
    statx(fd, c"", libc::AT_EMPTY_PATH)
}
#[cfg(target_os = "macos")]
fn stat_with(call: impl FnOnce(*mut libc::stat) -> libc::c_int) -> Sys<Stats> {
    let mut out = MaybeUninit::<libc::stat>::zeroed();
    check(call(out.as_mut_ptr()))?;
    let s = unsafe { out.assume_init() };
    Ok(Stats {
        dev: s.st_dev.into(),
        ino: s.st_ino as i64,
        mode: s.st_mode.into(),
        nlink: s.st_nlink.into(),
        uid: s.st_uid.into(),
        gid: s.st_gid.into(),
        rdev: s.st_rdev.into(),
        size: s.st_size,
        blksize: s.st_blksize.into(),
        blocks: s.st_blocks,
        atime: (s.st_atime, s.st_atime_nsec).into(),
        mtime: (s.st_mtime, s.st_mtime_nsec).into(),
        ctime: (s.st_ctime, s.st_ctime_nsec).into(),
        birthtime: (s.st_birthtime, s.st_birthtime_nsec).into(),
    })
}
#[cfg(target_os = "macos")]
pub fn stat(path: &OsStr) -> Sys<Stats> {
    let path = c(path)?;
    stat_with(|out| unsafe { libc::stat(path.as_ptr(), out) })
}
#[cfg(target_os = "macos")]
pub fn lstat(path: &OsStr) -> Sys<Stats> {
    let path = c(path)?;
    stat_with(|out| unsafe { libc::lstat(path.as_ptr(), out) })
}
#[cfg(target_os = "macos")]
pub fn fstat(fd: RawFd) -> Sys<Stats> {
    stat_with(|out| unsafe { libc::fstat(fd, out) })
}
pub fn statfs(path: &OsStr) -> Sys<StatFs> {
    let mut out = MaybeUninit::<libc::statfs>::zeroed();
    check(unsafe { libc::statfs(c(path)?.as_ptr(), out.as_mut_ptr()) })?;
    let s = unsafe { out.assume_init() };
    Ok(StatFs {
        type_: s.f_type.into(),
        bsize: s.f_bsize.into(),
        #[cfg(target_os = "linux")]
        frsize: s.f_frsize,
        #[cfg(target_os = "macos")]
        frsize: s.f_bsize.into(),
        blocks: s.f_blocks as i64,
        bfree: s.f_bfree as i64,
        bavail: s.f_bavail as i64,
        files: s.f_files as i64,
        ffree: s.f_ffree as i64,
    })
}

pub fn access(path: &OsStr, mode: i64) -> Sys<()> {
    check(unsafe { libc::access(c(path)?.as_ptr(), mode as i32) }).map(drop)
}
pub fn mkdir(path: &OsStr, mode: i64) -> Sys<()> {
    check(unsafe { libc::mkdir(c(path)?.as_ptr(), mode as libc::mode_t) }).map(drop)
}
pub fn rmdir(path: &OsStr) -> Sys<()> {
    check(unsafe { libc::rmdir(c(path)?.as_ptr()) }).map(drop)
}
pub fn unlink(path: &OsStr) -> Sys<()> {
    check(unsafe { libc::unlink(c(path)?.as_ptr()) }).map(drop)
}
pub fn rename(from: &OsStr, to: &OsStr) -> Sys<()> {
    check(unsafe { libc::rename(c(from)?.as_ptr(), c(to)?.as_ptr()) }).map(drop)
}
pub fn link(from: &OsStr, to: &OsStr) -> Sys<()> {
    check(unsafe { libc::link(c(from)?.as_ptr(), c(to)?.as_ptr()) }).map(drop)
}
pub fn symlink(target: &OsStr, path: &OsStr) -> Sys<()> {
    check(unsafe { libc::symlink(c(target)?.as_ptr(), c(path)?.as_ptr()) }).map(drop)
}
pub fn readlink(path: &OsStr) -> Sys<OsString> {
    std::fs::read_link(Path::new(path)).map(Into::into).map_err(from_io)
}
pub fn realpath(path: &OsStr) -> Sys<OsString> {
    c(path)?;
    std::fs::canonicalize(Path::new(path)).map(Into::into).map_err(from_io)
}
pub fn chmod(path: &OsStr, mode: i64) -> Sys<()> {
    check(unsafe { libc::chmod(c(path)?.as_ptr(), mode as libc::mode_t) }).map(drop)
}
pub fn chown(path: &OsStr, uid: i64, gid: i64) -> Sys<()> {
    check(unsafe { libc::chown(c(path)?.as_ptr(), uid as libc::uid_t, gid as libc::gid_t) }).map(drop)
}
pub fn lchown(path: &OsStr, uid: i64, gid: i64) -> Sys<()> {
    check(unsafe { libc::lchown(c(path)?.as_ptr(), uid as libc::uid_t, gid as libc::gid_t) }).map(drop)
}
/// Creates a directory from `prefix` and six random characters. Err carries the name tried last.
pub fn mkdtemp(prefix: &OsStr) -> Result<OsString, (i32, OsString)> {
    let mut template = prefix.as_bytes().to_vec();
    template.extend(b"XXXXXX");
    let raw = c(OsStr::from_bytes(&template)).map_err(|e| (e, prefix.to_owned()))?.into_raw();
    unsafe {
        let made = libc::mkdtemp(raw);
        let failed = made.is_null().then(errno);
        let path = OsString::from_vec(CString::from_raw(raw).into_bytes());
        match failed {
            Some(e) => Err((e, path)),
            None => Ok(path),
        }
    }
}

fn timespec(time: FileTime) -> libc::timespec {
    let time = time.seconds();
    let mut sec = time as i64;
    let mut nsec = ((time - sec as f64) * 1e9) as i64;
    if nsec < 0 {
        nsec += 1_000_000_000;
        sec -= 1;
    }
    libc::timespec { tv_sec: sec, tv_nsec: nsec }
}
pub fn utimes(path: &OsStr, atime: FileTime, mtime: FileTime, follow: bool) -> Sys<()> {
    let times = [timespec(atime), timespec(mtime)];
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    check(unsafe { libc::utimensat(libc::AT_FDCWD, c(path)?.as_ptr(), times.as_ptr(), flags) }).map(drop)
}
pub fn futimes(fd: RawFd, atime: FileTime, mtime: FileTime) -> Sys<()> {
    let times = [timespec(atime), timespec(mtime)];
    check(unsafe { libc::futimens(fd, times.as_ptr()) }).map(drop)
}

/// The entries of a directory in the order it gives them; the kind asks the file when the directory does not know.
pub fn entries(path: &OsStr) -> Sys<impl Iterator<Item = Sys<(OsString, Kind)>> + Send + use<>> {
    c(path)?;
    let dir = std::fs::read_dir(Path::new(path)).map_err(from_io)?;
    Ok(dir.map(|e| {
        let e = e.map_err(from_io)?;
        let kind = e.file_type().map_or(Kind::Unknown, Kind::from);
        Ok((e.file_name(), kind))
    }))
}
/// An open directory.
struct OpenDir(*mut libc::DIR);
impl Drop for OpenDir {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0) };
    }
}
impl OpenDir {
    /// `ENOTDIR` or `ELOOP`: `name` is something else, maybe a link.
    fn at(parent: RawFd, name: &CStr) -> Sys<Self> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC;
        let fd = retry(|| unsafe { libc::openat(parent, name.as_ptr(), flags) as isize })? as RawFd;
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            let e = errno();
            let _ = close(fd);
            return Err(e);
        }
        Ok(Self(dir))
    }
    fn next(&mut self) -> Sys<Option<CString>> {
        loop {
            unsafe { *crate::errors::errno_at() = 0 };
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                return if errno() == 0 { Ok(None) } else { Err(errno()) };
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if !matches!(name.to_bytes(), b"." | b"..") {
                return Ok(Some(name.to_owned()));
            }
        }
    }
    fn empty(&mut self) -> Sys<()> {
        let fd = unsafe { libc::dirfd(self.0) };
        while let Some(name) = self.next()? {
            let (inside, how) = match Self::at(fd, &name) {
                Ok(mut inside) => {
                    inside.empty()?;
                    (Some(inside), libc::AT_REMOVEDIR)
                }
                Err(libc::ENOTDIR | libc::ELOOP) => (None, 0),
                Err(libc::ENOENT) => continue,
                Err(e) => return Err(e),
            };
            match check(unsafe { libc::unlinkat(fd, name.as_ptr(), how) }) {
                Ok(_) | Err(libc::ENOENT) => {}
                Err(e) => return Err(e),
            }
            // Open until here: a watcher hears of it from its parent first.
            drop(inside);
        }
        Ok(())
    }
}
/// `std::filesystem::remove_all`: goes by descriptors, so no link put in its way leads it out of the tree.
pub fn remove_tree(path: &OsStr) -> Sys<()> {
    match OpenDir::at(libc::AT_FDCWD, c(path)?.as_c_str()) {
        Ok(mut dir) => dir.empty()?,
        Err(libc::ENOTDIR | libc::ELOOP) => return unlink(path),
        Err(e) => return Err(e),
    }
    rmdir(path)
}
/// `uv_fs_scandir`: sorted by byte.
pub fn scandir(path: &OsStr) -> Sys<Vec<(OsString, Kind)>> {
    let mut all = entries(path)?.collect::<Sys<Vec<_>>>()?;
    all.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(all)
}

/// `uv_fs_copyfile`.
pub fn copy_file(src: &OsStr, dest: &OsStr, flags: i64) -> Sys<()> {
    struct Fd(RawFd);
    impl Drop for Fd {
        fn drop(&mut self) {
            let _ = close(self.0);
        }
    }
    let from = Fd(open(src, libc::O_RDONLY, 0)?);
    let stats = fstat(from.0)?;
    let exclusive = flags & super::constants::COPYFILE_EXCL != 0;
    let to = Fd(open(dest, libc::O_WRONLY | libc::O_CREAT | if exclusive { libc::O_EXCL } else { 0 }, stats.mode)?);
    let copy = || -> Sys<()> {
        if !exclusive {
            let old = fstat(to.0)?;
            if old.dev == stats.dev && old.ino == stats.ino {
                return Ok(());
            }
            match ftruncate(to.0, 0) {
                Err(e) if e != libc::EINVAL => return Err(e),
                _ => {}
            }
        }
        // The times stay only on an empty file: writing the bytes sets them again.
        #[cfg(target_os = "macos")]
        {
            let time = |t: super::types::StatTime| libc::timespec { tv_sec: t.ns().div_euclid(1_000_000_000), tv_nsec: t.ns().rem_euclid(1_000_000_000) };
            check(unsafe { libc::futimens(to.0, [time(stats.atime), time(stats.mtime)].as_ptr()) })?;
            let _ = fchown(to.0, stats.uid, stats.gid);
        }
        fchmod(to.0, stats.mode)?;
        // libuv knows no clone on macOS.
        #[cfg(target_os = "macos")]
        if flags & super::constants::COPYFILE_FICLONE_FORCE != 0 {
            return Err(libc::ENOSYS);
        }
        #[cfg(target_os = "linux")]
        let clone = super::constants::COPYFILE_FICLONE | super::constants::COPYFILE_FICLONE_FORCE;
        #[cfg(target_os = "linux")]
        if flags & clone != 0 {
            match check(unsafe { libc::ioctl(to.0, libc::FICLONE, from.0) }) {
                Ok(_) => return Ok(()),
                Err(e) if flags & super::constants::COPYFILE_FICLONE_FORCE != 0 => return Err(e),
                Err(_) => {}
            }
        }
        send(from.0, to.0, stats.size)
    };
    let result = copy();
    if result.is_err() {
        let _ = unlink(dest);
    }
    result
}
#[cfg(target_os = "linux")]
fn send_in_kernel(from: RawFd, to: RawFd, len: usize) -> Sys<usize> {
    retry(|| unsafe { libc::sendfile(to, from, std::ptr::null_mut(), len) })
}
/// macOS's `sendfile` writes to sockets only.
#[cfg(target_os = "macos")]
fn send_in_kernel(_: RawFd, _: RawFd, _: usize) -> Sys<usize> {
    Err(libc::ENOTSOCK)
}
/// Copies `len` bytes; the end of a file that shrank ends it too.
fn send(from: RawFd, to: RawFd, len: i64) -> Sys<()> {
    let mut left = len as usize;
    let mut buffer = Vec::new();
    while left > 0 {
        let sent = if buffer.is_empty() {
            send_in_kernel(from, to, left)
        } else {
            let want = left.min(buffer.len());
            read(from, &mut buffer[..want], None).and_then(|n| {
                let mut at = 0;
                while at < n {
                    at += write(to, &buffer[at..n], None)?;
                }
                Ok(n)
            })
        };
        match sent {
            Ok(0) => break,
            Ok(n) => left -= n,
            // Not something the kernel copies by itself.
            Err(libc::EINVAL | libc::ENOSYS | libc::EIO | libc::ENOTSOCK | libc::EXDEV | libc::EOPNOTSUPP) if buffer.is_empty() => {
                buffer = vec![0; 65536];
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
