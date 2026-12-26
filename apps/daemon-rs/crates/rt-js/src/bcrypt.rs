//! `bcryptjs` 3: `$2a$`, `$2b$`, `$2y$` and `$2$` hashes. Only the first 72 bytes of a password count.
use crate::{crypto, num, str16};
use blowfish::Blowfish;
use rt_core::events::Subscription;
use rt_core::{Error, Result, blocking};
use std::cell::RefCell;

const ALPHABET: &[u8; 64] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const SALT_LEN: usize = 16;
const DEFAULT_ROUNDS: i64 = 10;
/// "OrpheanBeholderScryDoubt".
const MAGIC: [u32; 6] = [0x4f727068, 0x65616e42, 0x65686f6c, 0x64657253, 0x63727944, 0x6f756274];

/// The second argument of `hash`: a number of rounds (log2) to make a salt with, or a salt.
#[derive(Clone, Debug, PartialEq)]
pub enum Salt {
    Rounds(i64),
    Text(String),
}
impl From<i64> for Salt {
    fn from(rounds: i64) -> Self {
        Self::Rounds(rounds)
    }
}
impl From<i32> for Salt {
    fn from(rounds: i32) -> Self {
        Self::Rounds(rounds.into())
    }
}
impl From<&str> for Salt {
    fn from(salt: &str) -> Self {
        Self::Text(salt.into())
    }
}
impl From<&String> for Salt {
    fn from(salt: &String) -> Self {
        Self::Text(salt.clone())
    }
}
impl From<String> for Salt {
    fn from(salt: String) -> Self {
        Self::Text(salt)
    }
}

thread_local!(static MOCK_SALT: RefCell<Option<String>> = const { RefCell::new(None) });

/// `t.mock.method(bcrypt, "genSaltSync", () => salt)`: every [`gen_salt_sync`] on this thread returns `salt` until `off()`.
pub fn mock_gen_salt_sync(salt: &str) -> Subscription {
    MOCK_SALT.set(Some(salt.into()));
    Subscription::new(|| MOCK_SALT.set(None))
}

/// `genSaltSync(rounds)`: a `$2b$` salt; 0 means the default of 10, the rest is clamped to 4..=31.
pub fn gen_salt_sync(rounds: i64) -> String {
    MOCK_SALT.with_borrow(Clone::clone).unwrap_or_else(|| new_salt(rounds))
}
/// `genSalt(rounds)`.
pub async fn gen_salt(rounds: i64) -> String {
    new_salt(rounds)
}
fn new_salt(rounds: i64) -> String {
    let rounds = if rounds == 0 { DEFAULT_ROUNDS } else { rounds.clamp(4, 31) };
    format!("$2b${rounds:02}${}", encode64(&crypto::random_bytes(SALT_LEN)))
}

/// `hashSync(password, salt)`: on this thread (some 200 ms at 12 rounds).
pub fn hash_sync(password: &str, salt: impl Into<Salt>) -> Result<String> {
    digest(password, &text_of(salt.into()))
}
/// `hash(password, salt)`: off the event loop, which bcryptjs keeps free by working in slices.
pub async fn hash(password: &str, salt: impl Into<Salt>) -> Result<String> {
    let (password, salt) = (password.to_owned(), text_of(salt.into()));
    blocking(move || digest(&password, &salt)).await
}
fn text_of(salt: Salt) -> String {
    match salt {
        Salt::Rounds(rounds) => new_salt(rounds),
        Salt::Text(text) => text,
    }
}

/// `compareSync(password, hash)`: false for a hash that is not 60 characters long, an error for one it cannot read.
pub fn compare_sync(password: &str, hash: &str) -> Result<bool> {
    if str16::len(hash) != 60 {
        return Ok(false);
    }
    Ok(same(&digest(password, &str16::substring(hash, 0, 29))?, hash))
}
/// `compare(password, hash)`: off the event loop.
pub async fn compare(password: &str, hash: &str) -> Result<bool> {
    let (password, hash) = (password.to_owned(), hash.to_owned());
    blocking(move || compare_sync(&password, &hash)).await
}
fn same(known: &str, unknown: &str) -> bool {
    subtle::ConstantTimeEq::ct_eq(known.as_bytes(), unknown.as_bytes()).into()
}

/// `getRounds(hash)`; `None` where it is NaN.
pub fn get_rounds(hash: &str) -> Option<i64> {
    let rounds = num::parse_int(hash.split('$').nth(2)?, 10);
    (!rounds.is_nan()).then_some(rounds as i64)
}
/// `getSalt(hash)`: its first 29 characters.
pub fn get_salt(hash: &str) -> Result<String> {
    match str16::len(hash) {
        60 => Ok(str16::substring(hash, 0, 29).into_owned()),
        n => Err(Error::new(format!("Illegal hash length: {n} != 60"))),
    }
}
/// `truncates(password)`: whether some of it is past the 72 bytes that count.
pub fn truncates(password: &str) -> bool {
    password.len() > 72
}
/// `encodeBase64(bytes, length)` in bcrypt's own alphabet; `Illegal len` for 0 or more than there are.
pub fn encode_base64(bytes: &[u8], length: usize) -> Result<String> {
    match length {
        0 => Err(illegal_length(0)),
        n => bytes.get(..n).map(encode64).ok_or_else(|| illegal_length(n)),
    }
}
/// `decodeBase64(text, length)`: at most `length` bytes, up to the first character that is not of the alphabet.
pub fn decode_base64(text: &str, length: usize) -> Result<Vec<u8>> {
    if length == 0 { Err(illegal_length(0)) } else { Ok(decode64(&str16::units(text), length)) }
}
fn illegal_length(n: usize) -> Error {
    Error::new(format!("Illegal len: {n}"))
}

fn encode64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 2);
    for group in bytes.chunks(3) {
        let at = |i: usize| group.get(i).copied().unwrap_or(0) as u32;
        let word = at(0) << 16 | at(1) << 8 | at(2);
        (0..=group.len()).for_each(|i| out.push(ALPHABET[(word >> (18 - 6 * i) & 63) as usize] as char));
    }
    out
}
fn decode64(text: &[u16], length: usize) -> Vec<u8> {
    let value = |unit: u16| ALPHABET.iter().position(|c| *c as u16 == unit);
    let mut out = Vec::new();
    for group in text.chunks(4) {
        let mut v = [0usize; 4];
        for (i, unit) in group.iter().enumerate() {
            v[i] = match (value(*unit), i) {
                (Some(n), _) => n,
                // The original ORs its -1 into the byte.
                (None, 3) => 0xff,
                (None, _) => {
                    out.extend((i == 2).then(|| byte(v[0] << 2 | v[1] >> 4)));
                    out.truncate(length);
                    return out;
                }
            };
        }
        let bytes = [byte(v[0] << 2 | v[1] >> 4), byte(v[1] << 4 | v[2] >> 2), byte(v[2] << 6 | v[3])];
        out.extend(&bytes[..group.len() - 1]);
        if out.len() >= length {
            break;
        }
    }
    out.truncate(length);
    out
}
fn byte(n: usize) -> u8 {
    (n & 0xff) as u8
}

/// `_hash`.
fn digest(password: &str, salt: &str) -> Result<String> {
    let units = str16::units(salt);
    let at = |i: usize| units.get(i).copied();
    let is = |i: usize, c: char| at(i) == Some(c as u16);
    if !is(0, '$') || !is(1, '2') {
        return Err(Error::new(format!("Invalid salt version: {}", str16::substring(salt, 0, 2))));
    }
    let (minor, offset) = match at(2) {
        Some(0x24) => ("", 3),
        Some(0x61) if is(3, '$') => ("a", 4),
        Some(0x62) if is(3, '$') => ("b", 4),
        Some(0x79) if is(3, '$') => ("y", 4),
        _ => return Err(Error::new(format!("Invalid salt revision: {}", str16::substring(salt, 2, 4)))),
    };
    if at(offset + 2).is_some_and(|c| c > '$' as u16) {
        return Err(Error::new("Missing salt rounds"));
    }
    // What is no digit makes the cost NaN, which the original lets through as a single round.
    let digit = |i| at(i).and_then(|c| char::from_u32(c.into())?.to_digit(10));
    let cost = digit(offset).zip(digit(offset + 1)).map(|(tens, ones)| tens * 10 + ones);
    let salt = decode64(units.get(offset + 3..units.len().min(offset + 25)).unwrap_or_default(), SALT_LEN);
    if let Some(cost) = cost.filter(|c| !(4..=31).contains(c)) {
        return Err(Error::new(format!("Illegal number of rounds (4-31): {cost}")));
    }
    if salt.len() != SALT_LEN {
        return Err(Error::new(format!("Illegal salt length: {} != {SALT_LEN}", salt.len())));
    }
    let mut key = password.as_bytes().to_vec();
    if !minor.is_empty() || key.is_empty() {
        key.push(0);
    }
    key.truncate(72);
    let hash = crypt(&key, &salt, cost.map_or(1, |c| 1u64 << c));
    let cost = cost.map_or_else(|| "NaN".into(), |c| format!("{c:02}"));
    Ok(format!("$2{minor}${cost}${}{}", encode64(&salt), encode64(&hash[..23])))
}
fn crypt(key: &[u8], salt: &[u8], rounds: u64) -> [u8; 24] {
    let mut state = Blowfish::bc_init_state();
    state.salted_expand_key(salt, key);
    for _ in 0..rounds {
        state.bc_expand_key(key);
        state.bc_expand_key(salt);
    }
    let mut out = [0; 24];
    for (pair, block) in MAGIC.chunks(2).zip(out.chunks_mut(8)) {
        let done = (0..64).fold([pair[0], pair[1]], |lr, _| state.bc_encrypt(lr));
        block[..4].copy_from_slice(&done[0].to_be_bytes());
        block[4..].copy_from_slice(&done[1].to_be_bytes());
    }
    out
}
