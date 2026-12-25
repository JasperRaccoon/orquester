//! `fs.constants`.
pub const F_OK: i64 = 0;
pub const R_OK: i64 = 4;
pub const W_OK: i64 = 2;
pub const X_OK: i64 = 1;

pub const COPYFILE_EXCL: i64 = 1;
pub const COPYFILE_FICLONE: i64 = 2;
pub const COPYFILE_FICLONE_FORCE: i64 = 4;

pub const O_RDONLY: i64 = libc::O_RDONLY as i64;
pub const O_WRONLY: i64 = libc::O_WRONLY as i64;
pub const O_RDWR: i64 = libc::O_RDWR as i64;
pub const O_CREAT: i64 = libc::O_CREAT as i64;
pub const O_EXCL: i64 = libc::O_EXCL as i64;
pub const O_NOCTTY: i64 = libc::O_NOCTTY as i64;
pub const O_TRUNC: i64 = libc::O_TRUNC as i64;
pub const O_APPEND: i64 = libc::O_APPEND as i64;
pub const O_DIRECTORY: i64 = libc::O_DIRECTORY as i64;
pub const O_NOFOLLOW: i64 = libc::O_NOFOLLOW as i64;
pub const O_NONBLOCK: i64 = libc::O_NONBLOCK as i64;
pub const O_SYNC: i64 = libc::O_SYNC as i64;
pub const O_DSYNC: i64 = libc::O_DSYNC as i64;

pub const S_IFMT: i64 = libc::S_IFMT as i64;
pub const S_IFREG: i64 = libc::S_IFREG as i64;
pub const S_IFDIR: i64 = libc::S_IFDIR as i64;
pub const S_IFCHR: i64 = libc::S_IFCHR as i64;
pub const S_IFBLK: i64 = libc::S_IFBLK as i64;
pub const S_IFIFO: i64 = libc::S_IFIFO as i64;
pub const S_IFLNK: i64 = libc::S_IFLNK as i64;
pub const S_IFSOCK: i64 = libc::S_IFSOCK as i64;
pub const S_IRWXU: i64 = 0o700;
pub const S_IRUSR: i64 = 0o400;
pub const S_IWUSR: i64 = 0o200;
pub const S_IXUSR: i64 = 0o100;
pub const S_IRWXG: i64 = 0o070;
pub const S_IRGRP: i64 = 0o040;
pub const S_IWGRP: i64 = 0o020;
pub const S_IXGRP: i64 = 0o010;
pub const S_IRWXO: i64 = 0o007;
pub const S_IROTH: i64 = 0o004;
pub const S_IWOTH: i64 = 0o002;
pub const S_IXOTH: i64 = 0o001;
