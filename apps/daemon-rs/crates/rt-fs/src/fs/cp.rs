//! `fsPromises.cp`.
use super::sync as fs;
use super::sys;
use super::types::{CpOptions, MkdirOptions, Stats};
use crate::errors::{Context, node_system_error};
use crate::path::{dirname, is_absolute, join, resolve};
use rt_core::{Error, Result};
use std::ffi::OsStr;

fn refused(key: &str, prefix: &str, errno: i32, message: String, path: &str) -> Error {
    node_system_error(key, prefix, Context { errno, message: Some(message), syscall: "cp", path: Some(path), dest: None })
}
fn invalid(message: String, dest: &str) -> Error {
    refused("ERR_FS_CP_EINVAL", "Invalid src or dest", libc::EINVAL, message, dest)
}
fn exists_already(dest: &str) -> Error {
    refused("ERR_FS_CP_EEXIST", "Target already exists", libc::EEXIST, format!("{dest} already exists"), dest)
}
fn is(e: &Error, code: &str) -> bool {
    e.code() == Some(code)
}
/// `None` when there is nothing there.
fn unless_missing<T>(r: Result<T>) -> Result<Option<T>> {
    match r {
        Err(e) if is(&e, "ENOENT") => Ok(None),
        r => r.map(Some),
    }
}
fn stats_of(path: &str, o: &CpOptions) -> Result<Stats> {
    if o.dereference { fs::stat(path) } else { fs::lstat(path) }
}
fn same_file(a: &Stats, b: &Stats) -> bool {
    b.ino != 0 && b.dev != 0 && a.ino == b.ino && a.dev == b.dev
}
/// By the text of the paths alone.
fn is_within(src: &str, dest: &str) -> bool {
    let (src, dest) = (resolve(&[src]), resolve(&[dest]));
    let mut dest = dest.split('/').filter(|e| !e.is_empty());
    src.split('/').filter(|e| !e.is_empty()).all(|e| dest.next() == Some(e))
}

pub(super) fn cp(src: &str, dest: &str, o: &CpOptions) -> Result<()> {
    if o.dereference && o.verbatim_symlinks {
        let text = "Option \"dereference\" cannot be used in combination with option \"verbatimSymlinks\"";
        return Err(Error::node("TypeError", "ERR_INCOMPATIBLE_OPTION_PAIR", text));
    }
    let (src_stat, dest_stat) = check_paths(src, dest, o)?;
    check_parents(src, &src_stat, dest)?;
    let parent = dirname(dest);
    if unless_missing(fs::stat(&parent))?.is_none() {
        fs::mkdir_promise(&parent, MkdirOptions::RECURSIVE)?;
    }
    copy(dest_stat, src, dest, o)
}
fn check_paths(src: &str, dest: &str, o: &CpOptions) -> Result<(Stats, Option<Stats>)> {
    let src_stat = stats_of(src, o)?;
    let dest_stat = unless_missing(stats_of(dest, o))?;
    if let Some(d) = &dest_stat {
        if same_file(&src_stat, d) {
            return Err(invalid("src and dest cannot be the same".into(), dest));
        }
        if src_stat.is_directory() && !d.is_directory() {
            let message = format!("cannot overwrite non-directory {dest} with directory {src}");
            return Err(refused("ERR_FS_CP_DIR_TO_NON_DIR", "Cannot overwrite non-directory with directory", libc::EISDIR, message, dest));
        }
        if !src_stat.is_directory() && d.is_directory() {
            let message = format!("cannot overwrite directory {dest} with non-directory {src}");
            return Err(refused("ERR_FS_CP_NON_DIR_TO_DIR", "Cannot overwrite directory with non-directory", libc::ENOTDIR, message, dest));
        }
    }
    if src_stat.is_directory() && is_within(src, dest) {
        return Err(invalid(format!("cannot copy {src} to a subdirectory of self {dest}"), dest));
    }
    Ok((src_stat, dest_stat))
}
/// Whether any parent of `dest` is `src` itself, whatever links it goes through.
fn check_parents(src: &str, src_stat: &Stats, dest: &str) -> Result<()> {
    let src_parent = resolve(&[&dirname(src)]);
    let mut dest = dest.to_owned();
    loop {
        let parent = resolve(&[&dirname(&dest)]);
        if parent == src_parent || parent == "/" {
            return Ok(());
        }
        let Some(stats) = unless_missing(fs::stat(&parent))? else { return Ok(()) };
        if same_file(src_stat, &stats) {
            return Err(invalid(format!("cannot copy {src} to a subdirectory of self {dest}"), &dest));
        }
        dest = parent;
    }
}
fn copy(dest_stat: Option<Stats>, src: &str, dest: &str, o: &CpOptions) -> Result<()> {
    let stats = stats_of(src, o)?;
    let not_copied = |key, prefix, what: &str| Err(refused(key, prefix, libc::EINVAL, format!("cannot copy {what}: {dest}"), dest));
    if stats.is_directory() {
        if !o.recursive {
            let message = format!("{src} is a directory (not copied)");
            return Err(refused("ERR_FS_EISDIR", "Path is a directory", libc::EISDIR, message, src));
        }
        copy_dir(&stats, dest_stat.is_some(), src, dest, o)
    } else if stats.is_file() || stats.is_character_device() || stats.is_block_device() {
        copy_file(&stats, dest_stat.is_some(), src, dest, o)
    } else if stats.is_symbolic_link() {
        copy_link(dest_stat.is_some(), src, dest, o)
    } else if stats.is_socket() {
        not_copied("ERR_FS_CP_SOCKET", "Cannot copy a socket file", "a socket file")
    } else if stats.is_fifo() {
        not_copied("ERR_FS_CP_FIFO_PIPE", "Cannot copy a FIFO pipe", "a FIFO pipe")
    } else {
        not_copied("ERR_FS_CP_UNKNOWN", "Cannot copy an unknown file type", "an unknown file type")
    }
}
fn copy_file(stats: &Stats, there: bool, src: &str, dest: &str, o: &CpOptions) -> Result<()> {
    if there {
        if !o.force {
            return if o.error_on_exist { Err(exists_already(dest)) } else { Ok(()) };
        }
        fs::unlink(dest)?;
    }
    fs::copy_file(src, dest, o.mode)?;
    if o.preserve_timestamps {
        // `utimes` needs a file it may write.
        if stats.mode & 0o200 == 0 {
            fs::chmod(dest, stats.mode | 0o200)?;
        }
        copy_times(src, dest)?;
    }
    fs::chmod(dest, stats.mode)
}
fn copy_times(src: &str, dest: &str) -> Result<()> {
    let stats = fs::stat(src)?;
    fs::utimes(dest, stats.atime, stats.mtime)
}
fn copy_dir(stats: &Stats, there: bool, src: &str, dest: &str, o: &CpOptions) -> Result<()> {
    if there && o.error_on_exist && !o.force {
        return Err(exists_already(dest));
    }
    if !there {
        fs::mkdir(dest, MkdirOptions::new())?;
    }
    let named = |e: i32| rt_core::error::system_error(e, "opendir", Some(src), None);
    for entry in sys::entries(OsStr::new(src)).map_err(named)? {
        let name = entry.map_err(named)?.0;
        let name = name.to_string_lossy();
        let (from, to) = (join(&[src, &name]), join(&[dest, &name]));
        let (_, dest_stat) = check_paths(&from, &to, o)?;
        copy(dest_stat, &from, &to, o)?;
    }
    if o.preserve_timestamps {
        copy_times(src, dest)?;
    }
    if there { Ok(()) } else { fs::chmod(dest, stats.mode) }
}
fn copy_link(there: bool, src: &str, dest: &str, o: &CpOptions) -> Result<()> {
    let absolute = |link: String, of: &str| if is_absolute(&link) { link } else { resolve(&[&dirname(of), &link]) };
    let mut target = fs::readlink(src)?;
    if !o.verbatim_symlinks {
        target = absolute(target, src);
    }
    if !there {
        return fs::symlink(&target, dest);
    }
    let old = match fs::readlink(dest) {
        // Not a link: `symlink` says so.
        Err(e) if is(&e, "EINVAL") => return fs::symlink(&target, dest),
        r => absolute(r?, dest),
    };
    let src_is_dir = sys::stat(OsStr::new(src)).is_ok_and(|s| s.is_directory());
    if src_is_dir && is_within(&target, &old) {
        return Err(invalid(format!("cannot copy {target} to a subdirectory of self {old}"), dest));
    }
    // Unlinking `dest` would take the contents of `src` with it.
    if fs::stat(src)?.is_directory() && is_within(&old, &target) {
        let prefix = "Cannot overwrite symlink in subdirectory of self";
        return Err(refused("ERR_FS_CP_SYMLINK_TO_SUBDIRECTORY", prefix, libc::EINVAL, format!("cannot overwrite {old} with {target}"), dest));
    }
    fs::unlink(dest)?;
    fs::symlink(&target, dest)
}
