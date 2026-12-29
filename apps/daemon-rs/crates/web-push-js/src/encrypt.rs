//! Message encryption: RFC 8291 over RFC 8188 (`aes128gcm`).
use rt::crypto::{self, EcdhP256};
use rt::{Error, Result, base64};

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

/// `encrypt(userPublicKey, userAuth, payload, "aes128gcm")`: the keys as the browser gives them, in base64url.
pub fn encrypt(user_public_key: &str, user_auth: &str, payload: impl AsRef<[u8]>) -> Result<EncryptionResult> {
    #[cfg(test)]
    let (salt, local) = crate::tests::fixed();
    #[cfg(not(test))]
    let (salt, local) = (crypto::random_bytes(16), EcdhP256::generate());
    seal(user_public_key, user_auth, payload.as_ref(), &salt, &local)
}

fn seal(user_public_key: &str, user_auth: &str, payload: &[u8], salt: &[u8], local: &EcdhP256) -> Result<EncryptionResult> {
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
    Ok(EncryptionResult { local_public_key: sender, salt: base64::encode_url(salt), cipher_text: out })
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
