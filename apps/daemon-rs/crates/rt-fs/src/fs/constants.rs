//! `fs.constants`.
pub const F_OK: i64 = 0;
pub const R_OK: i64 = 4;
pub const X_OK: i64 = 1;

pub const COPYFILE_EXCL: i64 = 1;
pub const COPYFILE_FICLONE: i64 = 2;
pub const COPYFILE_FICLONE_FORCE: i64 = 4;

pub const O_RDONLY: i64 = libc::O_RDONLY as i64;
pub const O_WRONLY: i64 = libc::O_WRONLY as i64;
pub const O_RDWR: i64 = libc::O_RDWR as i64;
pub const O_CREAT: i64 = libc::O_CREAT as i64;
pub const O_EXCL: i64 = libc::O_EXCL as i64;
pub const O_NOFOLLOW: i64 = libc::O_NOFOLLOW as i64;
pub const O_NONBLOCK: i64 = libc::O_NONBLOCK as i64;

pub const S_IFMT: i64 = libc::S_IFMT as i64;
pub const S_IFREG: i64 = libc::S_IFREG as i64;
pub const S_IFDIR: i64 = libc::S_IFDIR as i64;
pub const S_IFCHR: i64 = libc::S_IFCHR as i64;
pub const S_IFBLK: i64 = libc::S_IFBLK as i64;
pub const S_IFIFO: i64 = libc::S_IFIFO as i64;
pub const S_IFLNK: i64 = libc::S_IFLNK as i64;
pub const S_IFSOCK: i64 = libc::S_IFSOCK as i64;
