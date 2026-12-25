//! Values and options of `node:fs`.
use super::constants as k;
use rt_core::abort::AbortSignal;
use rt_core::{Error, Result};

/// One time of a `Stats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct StatTime {
    sec: i64,
    nsec: i64,
}
impl From<(i64, i64)> for StatTime {
    fn from((sec, nsec): (i64, i64)) -> Self {
        Self { sec, nsec }
    }
}
impl StatTime {
    /// `stats.mtimeMs`: with its fraction.
    pub fn ms(self) -> f64 {
        self.sec as f64 * 1000.0 + self.nsec as f64 / 1_000_000.0
    }
    /// `stats.mtime.getTime()`.
    pub fn date(self) -> i64 {
        (self.ms() + 0.5).floor() as i64
    }
    /// `stats.mtimeNs` of a `bigint` stat.
    pub fn ns(self) -> i64 {
        self.sec * 1_000_000_000 + self.nsec
    }
}

/// `fs.Stats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub dev: i64,
    pub ino: i64,
    /// The type and the permissions (`stats.mode & 0o777`).
    pub mode: i64,
    pub nlink: i64,
    pub uid: i64,
    pub gid: i64,
    pub rdev: i64,
    pub size: i64,
    pub blksize: i64,
    pub blocks: i64,
    /// `stats.atime`: `.date()` is the Date, `.ms()` is `atimeMs`.
    pub atime: StatTime,
    /// `stats.mtime`: `.date()` is the Date, `.ms()` is `mtimeMs`.
    pub mtime: StatTime,
    /// `stats.ctime`: `.date()` is the Date, `.ms()` is `ctimeMs`.
    pub ctime: StatTime,
    /// `stats.birthtime`: `.date()` is the Date, `.ms()` is `birthtimeMs`.
    pub birthtime: StatTime,
}
impl Stats {
    /// `stats.mtimeMs`.
    pub fn mtime_ms(&self) -> f64 {
        self.mtime.ms()
    }
    /// `stats.atimeMs`.
    pub fn atime_ms(&self) -> f64 {
        self.atime.ms()
    }
    /// `stats.ctimeMs`.
    pub fn ctime_ms(&self) -> f64 {
        self.ctime.ms()
    }
    /// `stats.birthtimeMs`.
    pub fn birthtime_ms(&self) -> f64 {
        self.birthtime.ms()
    }
}
macro_rules! kinds {
    ($($(#[$doc:meta])* $name:ident $bits:ident $kind:ident;)*) => {
        impl Stats { $($(#[$doc])* pub fn $name(&self) -> bool { self.mode & k::S_IFMT == k::$bits })* }
        impl Dirent { $($(#[$doc])* pub fn $name(&self) -> bool { self.kind == Kind::$kind })* }
    };
}
kinds! {
    /// `isFile()`.
    is_file S_IFREG File;
    /// `isDirectory()`.
    is_directory S_IFDIR Dir;
    /// `isSymbolicLink()`: only `lstat` and directory entries see one.
    is_symbolic_link S_IFLNK Link;
    /// `isFIFO()`.
    is_fifo S_IFIFO Fifo;
    /// `isSocket()`.
    is_socket S_IFSOCK Socket;
    /// `isCharacterDevice()`.
    is_character_device S_IFCHR Char;
    /// `isBlockDevice()`.
    is_block_device S_IFBLK Block;
}

/// `fs.StatFs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatFs {
    pub type_: i64,
    pub bsize: i64,
    pub frsize: i64,
    pub blocks: i64,
    pub bfree: i64,
    pub bavail: i64,
    pub files: i64,
    pub ffree: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    Link,
    Fifo,
    Socket,
    Char,
    Block,
    Unknown,
}
impl From<std::fs::FileType> for Kind {
    fn from(t: std::fs::FileType) -> Self {
        use std::os::unix::fs::FileTypeExt;
        match () {
            () if t.is_file() => Kind::File,
            () if t.is_dir() => Kind::Dir,
            () if t.is_symlink() => Kind::Link,
            () if t.is_fifo() => Kind::Fifo,
            () if t.is_socket() => Kind::Socket,
            () if t.is_char_device() => Kind::Char,
            () if t.is_block_device() => Kind::Block,
            () => Kind::Unknown,
        }
    }
}
/// `fs.Dirent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirent {
    pub name: String,
    /// `dirent.parentPath`: the directory it was read from, as given.
    pub parent_path: String,
    pub(crate) kind: Kind,
}

/// A time for `utimes`: seconds as a number, or a `Date` through `FileTime::date(ms)`.
#[derive(Clone, Copy, Debug)]
pub enum FileTime {
    /// Negative means now, as in Node.
    Seconds(f64),
    /// Milliseconds since the epoch.
    Date(i64),
}
impl FileTime {
    /// `new Date(ms)`.
    pub fn date(ms: i64) -> Self {
        FileTime::Date(ms)
    }
    pub(crate) fn seconds(self) -> f64 {
        match self {
            FileTime::Seconds(n) if n < 0.0 => rt_core::time::now_ms() as f64 / 1000.0,
            FileTime::Seconds(n) => n,
            FileTime::Date(ms) => ms as f64 / 1000.0,
        }
    }
}
impl From<f64> for FileTime {
    fn from(n: f64) -> Self {
        FileTime::Seconds(n)
    }
}
impl From<i64> for FileTime {
    fn from(n: i64) -> Self {
        FileTime::Seconds(n as f64)
    }
}
impl From<StatTime> for FileTime {
    fn from(t: StatTime) -> Self {
        FileTime::Date(t.date())
    }
}

/// The `flags` of `open`: `"r"`, `"wx"`, … or `constants::O_*` bits.
#[derive(Clone, Copy, Debug)]
pub enum OpenFlags<'a> {
    Text(&'a str),
    Bits(i64),
}
impl<'a> From<&'a str> for OpenFlags<'a> {
    fn from(s: &'a str) -> Self {
        OpenFlags::Text(s)
    }
}
impl From<i64> for OpenFlags<'_> {
    fn from(n: i64) -> Self {
        OpenFlags::Bits(n)
    }
}
impl OpenFlags<'_> {
    pub(crate) fn bits(self) -> Result<i32> {
        use libc::{O_APPEND, O_CREAT, O_EXCL, O_RDONLY, O_RDWR, O_SYNC, O_TRUNC, O_WRONLY};
        let text = match self {
            OpenFlags::Bits(n) => return Ok(n as i32),
            OpenFlags::Text(t) => t,
        };
        Ok(match text {
            "r" => O_RDONLY,
            "rs" | "sr" => O_RDONLY | O_SYNC,
            "r+" => O_RDWR,
            "rs+" | "sr+" => O_RDWR | O_SYNC,
            "w" => O_TRUNC | O_CREAT | O_WRONLY,
            "wx" | "xw" => O_TRUNC | O_CREAT | O_WRONLY | O_EXCL,
            "w+" => O_TRUNC | O_CREAT | O_RDWR,
            "wx+" | "xw+" => O_TRUNC | O_CREAT | O_RDWR | O_EXCL,
            "a" => O_APPEND | O_CREAT | O_WRONLY,
            "ax" | "xa" => O_APPEND | O_CREAT | O_WRONLY | O_EXCL,
            "as" | "sa" => O_APPEND | O_CREAT | O_WRONLY | O_SYNC,
            "a+" => O_APPEND | O_CREAT | O_RDWR,
            "ax+" | "xa+" => O_APPEND | O_CREAT | O_RDWR | O_EXCL,
            "as+" | "sa+" => O_APPEND | O_CREAT | O_RDWR | O_SYNC,
            other => {
                return Err(Error::node("TypeError", "ERR_INVALID_ARG_VALUE", format!("The argument 'flags' is invalid. Received {}", inspect(other))));
            }
        })
    }
}
/// `util.inspect` of a string, cut as `ERR_INVALID_ARG_VALUE` cuts it.
pub(crate) fn inspect(s: &str) -> String {
    let quote = match (s.contains('\''), s.contains('"'), s.contains('`') || s.contains("${")) {
        (true, false, _) => '"',
        (true, true, false) => '`',
        _ => '\'',
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\x{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    let units: Vec<u16> = out.encode_utf16().take(129).collect();
    if units.len() > 128 { format!("{}...", String::from_utf16_lossy(&units[..128])) } else { out }
}

macro_rules! options {
    ($(#[$doc:meta])* $T:ident { $($(#[$fdoc:meta])* $field:ident: $t:ty = $default:expr => $setter:ident($v:ident: $vt:ty) $set:expr;)* }) => {
        $(#[$doc])*
        #[derive(Clone, Debug)]
        pub struct $T { $($(#[$fdoc])* pub $field: $t,)* }
        impl $T {
            /// Every option at Node's default.
            pub const fn new() -> Self { Self { $($field: $default,)* } }
            $($(#[$fdoc])* pub fn $setter(mut self, $v: $vt) -> Self { self.$field = $set; self })*
        }
        impl Default for $T { fn default() -> Self { Self::new() } }
    };
}
options! {
    /// Options of `mkdir`.
    MkdirOptions {
        /// Make the parents too, and be content when it is there.
        recursive: bool = false => recursive(v: bool) v;
        /// Default 0o777, less the umask.
        mode: i64 = 0o777 => mode(v: i64) v;
    }
}
impl MkdirOptions {
    /// `{ recursive: true }`.
    pub const RECURSIVE: Self = Self { recursive: true, mode: 0o777 };
}
options! {
    /// Options of `rm`.
    RmOptions {
        recursive: bool = false => recursive(v: bool) v;
        /// Nothing there is no error.
        force: bool = false => force(v: bool) v;
        /// How often `EBUSY`, `EMFILE`, `ENFILE`, `ENOTEMPTY` and `EPERM` are tried again, with `recursive`.
        max_retries: i64 = 0 => max_retries(v: i64) v;
        /// The wait before a retry, in ms; it grows by as much each time.
        retry_delay: i64 = 100 => retry_delay(v: i64) v;
    }
}
impl RmOptions {
    /// `{ recursive: true, force: true }`.
    pub const RECURSIVE_FORCE: Self = Self { recursive: true, force: true, max_retries: 0, retry_delay: 100 };
    /// `{ force: true }`.
    pub const FORCE: Self = Self { recursive: false, force: true, max_retries: 0, retry_delay: 100 };
    /// `{ recursive: true }`.
    pub const RECURSIVE: Self = Self { recursive: true, force: false, max_retries: 0, retry_delay: 100 };
}
options! {
    /// Options of `cp`. There is no `filter`: the daemon never passes one.
    CpOptions {
        recursive: bool = false => recursive(v: bool) v;
        /// Overwrite what is there.
        force: bool = true => force(v: bool) v;
        /// Without `force`: fail instead of skipping what is there.
        error_on_exist: bool = false => error_on_exist(v: bool) v;
        /// Keep a link's text instead of making it absolute.
        verbatim_symlinks: bool = false => verbatim_symlinks(v: bool) v;
        dereference: bool = false => dereference(v: bool) v;
        preserve_timestamps: bool = false => preserve_timestamps(v: bool) v;
        /// `COPYFILE_*` bits for each file.
        mode: i64 = 0 => mode(v: i64) v;
    }
}
options! {
    /// Options of `writeFile` and `appendFile`.
    WriteFileOptions {
        /// The mode of a file it creates; default 0o666, less the umask.
        mode: i64 = 0o666 => mode(v: i64) v;
        /// Default `"w"`, or `"a"` when appending.
        flag: Option<&'static str> = None => flag(v: &'static str) Some(v);
        /// fsync before closing.
        flush: bool = false => flush(v: bool) v;
        signal: Option<AbortSignal> = None => signal(v: &AbortSignal) Some(v.clone());
    }
}
options! {
    /// Options of `readFile`.
    ReadFileOptions {
        /// Default `"r"`.
        flag: Option<&'static str> = None => flag(v: &'static str) Some(v);
        signal: Option<AbortSignal> = None => signal(v: &AbortSignal) Some(v.clone());
    }
}
/// An encoding `readFile` and streams decode to text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Latin1,
    Base64,
    Hex,
}
impl Encoding {
    /// `buffer.toString(encoding)`.
    pub fn decode(self, bytes: &[u8]) -> String {
        match self {
            Encoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
            Encoding::Latin1 => bytes.iter().map(|b| *b as char).collect(),
            Encoding::Base64 => base64(bytes),
            Encoding::Hex => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        }
    }
}
fn base64(bytes: &[u8]) -> String {
    const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (0..3).fold(0, |n, i| n << 8 | u32::from(chunk.get(i).copied().unwrap_or(0)));
        for i in 0..4 {
            let c = CHARS[(n >> (18 - 6 * i) & 63) as usize] as char;
            out.push(if i <= chunk.len() { c } else { '=' });
        }
    }
    out
}
