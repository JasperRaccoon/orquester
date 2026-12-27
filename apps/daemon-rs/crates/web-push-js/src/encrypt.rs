//! Message encryption: RFC 8291 over RFC 8188 (`aes128gcm`), and the draft before them (`aesgcm`).
use rt::crypto::{self, EcdhP256};
use rt::{Error, Result, base64};
use std::fmt;

/// `contentEncoding`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContentEncoding {
    /// `"aesgcm"`.
    AesGcm,
    /// `"aes128gcm"`; the default.
    #[default]
    Aes128Gcm,
}
impl ContentEncoding {
    /// Its value in `Content-Encoding`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AesGcm => "aesgcm",
            Self::Aes128Gcm => "aes128gcm",
        }
    }
}
impl fmt::Display for ContentEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl std::str::FromStr for ContentEncoding {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        [Self::AesGcm, Self::Aes128Gcm].into_iter().find(|e| e.as_str() == s).ok_or_else(|| Error::new("Unsupported content encoding specified."))
    }
}

/// What [`encrypt`] gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptionResult {
    /// The public half of the key pair made for this message: 65 bytes.
    pub local_public_key: Vec<u8>,
    /// Base64url.
    pub salt: String,
    pub cipher_text: Vec<u8>,
}

const RECORD_SIZE: usize = 4096;
const TAG: usize = 16;
/// The zero padding length `aesgcm` opens each record with.
const PAD: usize = 2;

/// `encrypt(userPublicKey, userAuth, payload, contentEncoding)`: the keys as the browser gives them, in base64url.
pub fn encrypt(user_public_key: &str, user_auth: &str, payload: impl AsRef<[u8]>, encoding: ContentEncoding) -> Result<EncryptionResult> {
    #[cfg(test)]
    let (salt, local) = crate::tests::fixed();
    #[cfg(not(test))]
    let (salt, local) = (crypto::random_bytes(16), EcdhP256::generate());
    seal(user_public_key, user_auth, payload.as_ref(), encoding, &salt, &local)
}

fn seal(user_public_key: &str, user_auth: &str, payload: &[u8], encoding: ContentEncoding, salt: &[u8], local: &EcdhP256) -> Result<EncryptionResult> {
    if user_public_key.is_empty() {
        return Err(Error::new("No user public key provided for encryption."));
    }
    let receiver = base64::decode(user_public_key);
    if receiver.len() != 65 {
        return Err(Error::new("The subscription p256dh value should be 65 bytes long."));
    }
    if user_auth.is_empty() {
        return Err(Error::new("No user auth provided for encryption."));
    }
    let auth = base64::decode(user_auth);
    if auth.len() < 16 {
        return Err(Error::new("The subscription auth key should be at least 16 bytes long"));
    }
    let sender = local.public_key();
    let shared = local.compute_secret(&receiver)?;
    let cipher_text = match encoding {
        ContentEncoding::Aes128Gcm => {
            let ikm = crypto::hkdf_sha256(&shared, &auth, &[b"WebPush: info\0", &receiver[..], &sender].concat(), 32)?;
            let key = crypto::hkdf_sha256(&ikm, salt, b"Content-Encoding: aes128gcm\0", 16)?;
            let nonce = crypto::hkdf_sha256(&ikm, salt, b"Content-Encoding: nonce\0", 12)?;
            // RFC 8188, section 2.1: salt, record size, and the sender's key as the key id.
            let mut out = [salt, &(RECORD_SIZE as u32).to_be_bytes(), &[sender.len() as u8], &sender].concat();
            let pieces = pieces(payload, RECORD_SIZE - TAG - 1);
            for (i, piece) in pieces.iter().enumerate() {
                let delimiter = if i + 1 == pieces.len() { 2 } else { 1 };
                record(&mut out, &key, &nonce, i, &[*piece, &[delimiter]].concat())?;
            }
            out
        }
        ContentEncoding::AesGcm => {
            let ikm = crypto::hkdf_sha256(&shared, &auth, b"Content-Encoding: auth\0", 32)?;
            let of = |k: &[u8]| [&(k.len() as u16).to_be_bytes(), k].concat();
            let info = |what: &str| [what.as_bytes(), b"\0P-256\0", &of(&receiver), &of(&sender)].concat();
            let key = crypto::hkdf_sha256(&ikm, salt, &info("Content-Encoding: aesgcm"), 16)?;
            let nonce = crypto::hkdf_sha256(&ikm, salt, &info("Content-Encoding: nonce"), 12)?;
            let size = RECORD_SIZE - PAD;
            let mut pieces = pieces(payload, size);
            // Only a record that is not full says it is the last.
            if pieces.last().is_some_and(|p| p.len() == size) {
                pieces.push(&[]);
            }
            let mut out = Vec::new();
            for (i, piece) in pieces.iter().enumerate() {
                record(&mut out, &key, &nonce, i, &[&[0; PAD], *piece].concat())?;
            }
            out
        }
    };
    Ok(EncryptionResult { local_public_key: sender, salt: base64::encode_url(salt), cipher_text })
}

/// The payload in records of `size`: one, empty, for none.
fn pieces(payload: &[u8], size: usize) -> Vec<&[u8]> {
    if payload.is_empty() { vec![payload] } else { payload.chunks(size).collect() }
}
/// Adds one record: its nonce is the base one with the record's number over its end.
fn record(out: &mut Vec<u8>, key: &[u8], nonce: &[u8], index: usize, plain: &[u8]) -> Result<()> {
    let mut iv = [0; 12];
    iv.copy_from_slice(nonce);
    for (b, n) in iv[4..].iter_mut().zip((index as u64).to_be_bytes()) {
        *b ^= n;
    }
    let (text, tag) = crypto::aes_gcm_encrypt(key, &iv, &[], plain)?;
    out.extend(text);
    out.extend(tag);
    Ok(())
}
