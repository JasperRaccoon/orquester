//! `node:crypto`. `createHash("sha256").update(a).digest("hex")` is `sha256().update(a).digest_hex()`.
//! Keys are `KeyObject`s: RSA, Ed25519 and EC (P-256, P-384, P-521).
use crate::{base64, buffer};
use rand::{Rng, RngCore};
use rsa::traits::{PrivateKeyParts, PublicKeyParts};
use rsa::{BigUint, Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use rt_core::{Error, Result};
use serde_json::{Map, Value};
use std::sync::Arc;

// ---------------------------------------------------------------- random

/// `randomUUID()`.
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b[6] = b[6] & 0x0F | 0x40;
    b[8] = b[8] & 0x3F | 0x80;
    let h = buffer::to_hex(&b);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}
/// `randomBytes(size)`.
pub fn random_bytes(size: usize) -> Vec<u8> {
    let mut b = vec![0; size];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}
/// `randomBytes(size).toString("hex")`.
pub fn random_hex(size: usize) -> String {
    buffer::to_hex(&random_bytes(size))
}
/// `randomInt(min, max)`: `min <= n < max`; `randomInt(max)` is `random_int(0, max)`. An empty range throws in JS and gives `min` here.
pub fn random_int(min: i64, max: i64) -> i64 {
    if max > min { rand::rngs::OsRng.gen_range(min..max) } else { min }
}
/// `timingSafeEqual(a, b)`; `RangeError` when the lengths differ.
pub fn timing_safe_equal(a: &[u8], b: &[u8]) -> Result<bool> {
    if a.len() != b.len() {
        return Err(Error::range_error("Input buffers must have the same byte length").with_code("ERR_CRYPTO_TIMING_SAFE_EQUAL_LENGTH"));
    }
    Ok(subtle::ConstantTimeEq::ct_eq(a, b).into())
}

// ---------------------------------------------------------------- hashes

/// A digest algorithm.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Algorithm {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}
impl Algorithm {
    /// By OpenSSL name, any case: `sha256`, `RSA-SHA256`, `sha-256`, …
    pub fn from_name(name: &str) -> Option<Algorithm> {
        let n = name.to_ascii_lowercase();
        let n = n.strip_prefix("rsa-").unwrap_or(&n);
        Some(match n {
            "md5" => Self::Md5,
            "sha1" | "sha-1" => Self::Sha1,
            "sha224" | "sha-224" | "sha2-224" => Self::Sha224,
            "sha256" | "sha-256" | "sha2-256" => Self::Sha256,
            "sha384" | "sha-384" | "sha2-384" => Self::Sha384,
            "sha512" | "sha-512" | "sha2-512" => Self::Sha512,
            _ => return None,
        })
    }
    /// The DER `DigestInfo` header PKCS#1 signatures put before the digest.
    fn der_prefix(self) -> Vec<u8> {
        let (oid, len): (&[u8], u8) = match self {
            Self::Md5 => (&[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x02, 0x05], 16),
            Self::Sha1 => (&[0x2B, 0x0E, 0x03, 0x02, 0x1A], 20),
            Self::Sha224 => (&[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x04], 28),
            Self::Sha256 => (&[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01], 32),
            Self::Sha384 => (&[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02], 48),
            Self::Sha512 => (&[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03], 64),
        };
        let o = oid.len() as u8;
        let mut out = vec![0x30, o + len + 8, 0x30, o + 4, 0x06, o];
        out.extend_from_slice(oid);
        out.extend_from_slice(&[0x05, 0x00, 0x04, len]);
        out
    }
}

macro_rules! digest_kinds {
    ($($v:ident $t:ty;)*) => {
        #[derive(Clone)]
        enum HashKind { $($v($t)),* }
        #[derive(Clone)]
        enum HmacKind { $($v(hmac::Hmac<$t>)),* }
        impl HashKind {
            fn new(a: Algorithm) -> Self { match a { $(Algorithm::$v => Self::$v(<$t as sha2::Digest>::new())),* } }
            fn push(&mut self, data: &[u8]) { match self { $(Self::$v(h) => sha2::Digest::update(h, data)),* } }
            fn digest(self) -> Vec<u8> { match self { $(Self::$v(h) => sha2::Digest::finalize(h).to_vec()),* } }
        }
        impl HmacKind {
            fn new(a: Algorithm, key: &[u8]) -> Self {
                // HMAC takes a key of any length: this constructor cannot fail.
                match a { $(Algorithm::$v => Self::$v(<hmac::Hmac<$t> as hmac::Mac>::new_from_slice(key).unwrap_or_else(|_| unreachable!()))),* }
            }
            fn push(&mut self, data: &[u8]) { match self { $(Self::$v(h) => hmac::Mac::update(h, data)),* } }
            fn digest(self) -> Vec<u8> { match self { $(Self::$v(h) => hmac::Mac::finalize(h).into_bytes().to_vec()),* } }
        }
    };
}
digest_kinds! { Md5 md5::Md5; Sha1 sha1::Sha1; Sha224 sha2::Sha224; Sha256 sha2::Sha256; Sha384 sha2::Sha384; Sha512 sha2::Sha512; }

macro_rules! digest_api {
    ($name:ident, $kind:ident) => {
        impl $name {
            /// `.update(data)`, chainable. A `&str` is hashed as UTF-8.
            pub fn update(mut self, data: impl AsRef<[u8]>) -> Self {
                self.0.push(data.as_ref());
                self
            }
            /// `h.update(data)` in a loop.
            pub fn push(&mut self, data: impl AsRef<[u8]>) {
                self.0.push(data.as_ref());
            }
            /// `.digest()`.
            pub fn digest(self) -> Vec<u8> {
                self.0.digest()
            }
            /// `.digest("hex")`.
            pub fn digest_hex(self) -> String {
                buffer::to_hex(&self.digest())
            }
            /// `.digest("base64")`.
            pub fn digest_base64(self) -> String {
                base64::encode(self.digest())
            }
            /// `.digest("base64url")`.
            pub fn digest_base64url(self) -> String {
                base64::encode_url(self.digest())
            }
        }
    };
}
/// `createHash(..)`; `clone()` is `hash.copy()`.
#[derive(Clone)]
pub struct Hash(HashKind);
/// `createHmac(..)`.
#[derive(Clone)]
pub struct Hmac(HmacKind);
digest_api!(Hash, HashKind);
digest_api!(Hmac, HmacKind);

/// `createHash("sha256")`.
pub fn sha256() -> Hash {
    Hash(HashKind::new(Algorithm::Sha256))
}
/// `createHash("sha1")`.
pub fn sha1() -> Hash {
    Hash(HashKind::new(Algorithm::Sha1))
}
/// `createHash("sha512")`.
pub fn sha512() -> Hash {
    Hash(HashKind::new(Algorithm::Sha512))
}
/// `createHash("md5")`.
pub fn md5() -> Hash {
    Hash(HashKind::new(Algorithm::Md5))
}
/// `createHash("sha256").update(data).digest("hex")`.
pub fn sha256_hex(data: impl AsRef<[u8]>) -> String {
    sha256().update(data).digest_hex()
}
/// `createHash(name)` with a computed name; `Digest method not supported` for an unknown one.
pub fn create_hash(name: &str) -> Result<Hash> {
    Algorithm::from_name(name).map(|a| Hash(HashKind::new(a))).ok_or_else(|| Error::new("Digest method not supported"))
}
/// `createHmac("sha256", key)`.
pub fn hmac_sha256(key: impl AsRef<[u8]>) -> Hmac {
    Hmac(HmacKind::new(Algorithm::Sha256, key.as_ref()))
}
/// `createHmac("sha1", key)`.
pub fn hmac_sha1(key: impl AsRef<[u8]>) -> Hmac {
    Hmac(HmacKind::new(Algorithm::Sha1, key.as_ref()))
}
/// `createHmac(name, key)` with a computed name.
pub fn create_hmac(name: &str, key: impl AsRef<[u8]>) -> Result<Hmac> {
    digest_named(name).map(|a| Hmac(HmacKind::new(a, key.as_ref())))
}
fn digest_named(name: &str) -> Result<Algorithm> {
    Algorithm::from_name(name).ok_or_else(|| Error::type_error(format!("Invalid digest: {name}")).with_code("ERR_CRYPTO_INVALID_DIGEST"))
}

// ---------------------------------------------------------------- symmetric, key agreement

/// AES-GCM encryption (`createCipheriv("aes-128-gcm" | "aes-256-gcm", key, iv)` by key length): ciphertext, then `getAuthTag()`.
pub fn aes_gcm_encrypt(key: &[u8], iv: &[u8; 12], aad: &[u8], plain: &[u8]) -> Result<(Vec<u8>, [u8; 16])> {
    use aes_gcm::aead::{AeadInPlace, KeyInit};
    let mut data = plain.to_vec();
    let tag = match key.len() {
        16 => aes_gcm::Aes128Gcm::new(key.into()).encrypt_in_place_detached(iv.into(), aad, &mut data),
        32 => aes_gcm::Aes256Gcm::new(key.into()).encrypt_in_place_detached(iv.into(), aad, &mut data),
        _ => return Err(bad_key_length()),
    };
    let tag = tag.map_err(|_| Error::new("Unsupported state or unable to authenticate data"))?;
    Ok((data, tag.into()))
}
/// AES-GCM decryption with its tag; `Unsupported state or unable to authenticate data` when it does not verify.
pub fn aes_gcm_decrypt(key: &[u8], iv: &[u8; 12], aad: &[u8], cipher: &[u8], tag: &[u8; 16]) -> Result<Vec<u8>> {
    use aes_gcm::aead::{AeadInPlace, KeyInit};
    let mut data = cipher.to_vec();
    let done = match key.len() {
        16 => aes_gcm::Aes128Gcm::new(key.into()).decrypt_in_place_detached(iv.into(), aad, &mut data, tag.into()),
        32 => aes_gcm::Aes256Gcm::new(key.into()).decrypt_in_place_detached(iv.into(), aad, &mut data, tag.into()),
        _ => return Err(bad_key_length()),
    };
    done.map_err(|_| Error::new("Unsupported state or unable to authenticate data"))?;
    Ok(data)
}
fn bad_key_length() -> Error {
    Error::range_error("Invalid key length").with_code("ERR_CRYPTO_INVALID_KEYLEN")
}
/// `hkdfSync("sha256", ikm, salt, info, length)`; at most 8160 bytes.
pub fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8], length: usize) -> Result<Vec<u8>> {
    let mut out = vec![0; length];
    hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .map_err(|_| Error::range_error("Invalid key length").with_code("ERR_CRYPTO_INVALID_KEYLEN"))?;
    Ok(out)
}
/// `createECDH("prime256v1")` with its key pair set.
#[derive(Clone)]
pub struct EcdhP256(p256::SecretKey);
impl EcdhP256 {
    /// `ecdh.generateKeys()`.
    pub fn generate() -> Self {
        Self(p256::SecretKey::random(&mut rand::rngs::OsRng))
    }
    /// `ecdh.setPrivateKey(bytes)`.
    pub fn from_private_key(bytes: &[u8]) -> Result<Self> {
        let mut padded = [0u8; 32];
        let at = 32usize.checked_sub(bytes.len());
        at.and_then(|at| {
            padded[at..].copy_from_slice(bytes);
            p256::SecretKey::from_slice(&padded).ok()
        })
        .map(Self)
        .ok_or_else(|| Error::new("Private key is not valid for specified curve.").with_code("ERR_CRYPTO_INVALID_KEYPAIR"))
    }
    /// `ecdh.getPrivateKey()`, 32 bytes.
    pub fn private_key(&self) -> Vec<u8> {
        self.0.to_bytes().to_vec()
    }
    /// `ecdh.getPublicKey()`: the uncompressed point, 65 bytes.
    pub fn public_key(&self) -> Vec<u8> {
        self.0.public_key().to_sec1_bytes().to_vec()
    }
    /// `ecdh.computeSecret(peerPublicKey)`.
    pub fn compute_secret(&self, peer: &[u8]) -> Result<Vec<u8>> {
        let peer = p256::PublicKey::from_sec1_bytes(peer)
            .map_err(|_| Error::new("Public key is not valid for specified curve").with_code("ERR_CRYPTO_ECDH_INVALID_PUBLIC_KEY"))?;
        Ok(p256::ecdh::diffie_hellman(self.0.to_nonzero_scalar(), peer.as_affine()).raw_secret_bytes().to_vec())
    }
}

// ---------------------------------------------------------------- keys

/// `KeyObject`: a public or private key. Cheap to clone.
#[derive(Clone)]
pub struct KeyObject(Arc<Key>);
enum Key {
    RsaPrivate(Box<RsaPrivateKey>),
    /// The parts, and the key when they are usable: Node loads any numbers and lets `verify` say no.
    RsaPublic(BigUint, BigUint, Option<RsaPublicKey>),
    EdPrivate(ed25519_dalek::SigningKey),
    EdPublic(ed25519_dalek::VerifyingKey),
    P256(Option<p256::SecretKey>, p256::PublicKey),
    P384(Option<p384::SecretKey>, p384::PublicKey),
    P521(Option<p521::SecretKey>, p521::PublicKey),
}
/// Dispatches on the curve, binding its crate as `$c`.
macro_rules! on_curve {
    ($key:expr, $private:ident, $public:ident, $c:ident => $body:expr, $other:pat => $rest:expr) => {
        match $key {
            Key::P256($private, $public) => { use p256 as $c; $body }
            Key::P384($private, $public) => { use p384 as $c; $body }
            Key::P521($private, $public) => { use p521 as $c; $body }
            $other => $rest,
        }
    };
}
/// The PEM or DER container `export_pem` and `export_der` write.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyFormat {
    /// `type: "pkcs8"`, private keys.
    Pkcs8,
    /// `type: "spki"`, public keys.
    Spki,
    /// `type: "pkcs1"`, RSA.
    Pkcs1,
    /// `type: "sec1"`, EC private keys.
    Sec1,
}
fn rsa_public(n: BigUint, e: BigUint) -> Key {
    let usable = RsaPublicKey::new_with_max_size(n.clone(), e.clone(), 16384).ok();
    Key::RsaPublic(n, e, usable)
}
/// `ECPrivateKey` as OpenSSL writes it, curve named (RustCrypto leaves the name out).
fn sec1_der(secret: &[u8], point: &[u8]) -> Vec<u8> {
    let item = |tag: u8, body: &[u8]| {
        let mut out = vec![tag];
        match body.len() {
            n @ 0..0x80 => out.push(n as u8),
            n @ 0x80..0x100 => out.extend([0x81, n as u8]),
            n => out.extend([0x82, (n >> 8) as u8, n as u8]),
        }
        out.extend(body);
        out
    };
    let curve: &[u8] = match secret.len() {
        32 => &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 3, 1, 7],
        48 => &[0x2B, 0x81, 4, 0, 0x22],
        _ => &[0x2B, 0x81, 4, 0, 0x23],
    };
    let bits = [&[0], point].concat();
    item(0x30, &[item(2, &[1]), item(4, secret), item(0xA0, &item(6, curve)), item(0xA1, &item(3, &bits))].concat())
}
fn unsupported() -> Error {
    Error::new("error:1E08010C:DECODER routines::unsupported").with_code("ERR_OSSL_UNSUPPORTED")
}
fn jwk_error(message: impl Into<String>) -> Error {
    Error::type_error(message).with_code("ERR_CRYPTO_INVALID_JWK")
}

impl KeyObject {
    fn new(key: Key) -> Self {
        Self(Arc::new(key))
    }
    /// `key.type`: `"private"` or `"public"`.
    pub fn key_type(&self) -> &'static str {
        if self.is_private() { "private" } else { "public" }
    }
    fn is_private(&self) -> bool {
        match &*self.0 {
            Key::RsaPrivate(_) | Key::EdPrivate(_) => true,
            Key::RsaPublic(..) | Key::EdPublic(_) => false,
            Key::P256(k, _) => k.is_some(),
            Key::P384(k, _) => k.is_some(),
            Key::P521(k, _) => k.is_some(),
        }
    }
    /// `key.asymmetricKeyType`: `"rsa"`, `"ed25519"` or `"ec"`.
    pub fn asymmetric_key_type(&self) -> &'static str {
        match &*self.0 {
            Key::RsaPrivate(_) | Key::RsaPublic(..) => "rsa",
            Key::EdPrivate(_) | Key::EdPublic(_) => "ed25519",
            _ => "ec",
        }
    }
    /// `key.equals(other)`.
    pub fn equals(&self, other: &KeyObject) -> bool {
        self.key_type() == other.key_type() && self.export_jwk() == other.export_jwk()
    }
    /// `key.export({ format: "jwk" })`, Node's key order.
    pub fn export_jwk(&self) -> Value {
        let mut out = Map::new();
        let mut put = |k: &str, v: String| {
            out.insert(k.into(), Value::String(v));
        };
        let big = |n: &BigUint| base64::encode_url(n.to_bytes_be());
        match &*self.0 {
            Key::RsaPrivate(k) => {
                put("kty", "RSA".into());
                put("n", big(k.n()));
                put("e", big(k.e()));
                put("d", big(k.d()));
                if let [p, q, ..] = k.primes() {
                    let one = BigUint::from(1u8);
                    put("p", big(p));
                    put("q", big(q));
                    put("dp", big(&(k.d() % (p - &one))));
                    put("dq", big(&(k.d() % (q - &one))));
                    // The inverse of q modulo the prime p, by Fermat.
                    put("qi", big(&q.modpow(&(p - BigUint::from(2u8)), p)));
                }
            }
            Key::RsaPublic(n, e, _) => {
                put("kty", "RSA".into());
                put("n", big(n));
                put("e", big(e));
            }
            Key::EdPrivate(k) => {
                put("kty", "OKP".into());
                put("crv", "Ed25519".into());
                put("x", base64::encode_url(k.verifying_key().as_bytes()));
                put("d", base64::encode_url(k.to_bytes()));
            }
            Key::EdPublic(k) => {
                put("kty", "OKP".into());
                put("crv", "Ed25519".into());
                put("x", base64::encode_url(k.as_bytes()));
            }
            key => on_curve!(key, private, public, c => {
                let point = public.to_sec1_bytes();
                let size = (point.len() - 1) / 2;
                put("kty", "EC".into());
                put("x", base64::encode_url(&point[1..=size]));
                put("y", base64::encode_url(&point[size + 1..]));
                put("crv", match size { 32 => "P-256", 48 => "P-384", _ => "P-521" }.into());
                if let Some(k) = private {
                    put("d", base64::encode_url(k.to_bytes()));
                }
            }, _ => {}),
        }
        Value::Object(out)
    }
    /// `key.export({ type, format: "der" })`; a `type` the key does not have is an error.
    pub fn export_der(&self, format: KeyFormat) -> Result<Vec<u8>> {
        use rsa::pkcs1::{EncodeRsaPrivateKey, EncodeRsaPublicKey};
        use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};
        let wrong = || Error::type_error("The key does not have that export type").with_code("ERR_CRYPTO_INCOMPATIBLE_KEY_OPTIONS");
        let failed = |e: String| Error::new(e);
        Ok(match (&*self.0, format) {
            (Key::RsaPrivate(k), KeyFormat::Pkcs8) => k.to_pkcs8_der().map_err(|e| failed(e.to_string()))?.as_bytes().to_vec(),
            (Key::RsaPrivate(k), KeyFormat::Pkcs1) => k.to_pkcs1_der().map_err(|e| failed(e.to_string()))?.as_bytes().to_vec(),
            (Key::RsaPublic(_, _, Some(k)), KeyFormat::Spki) => k.to_public_key_der().map_err(|e| failed(e.to_string()))?.into_vec(),
            (Key::RsaPublic(_, _, Some(k)), KeyFormat::Pkcs1) => k.to_pkcs1_der().map_err(|e| failed(e.to_string()))?.into_vec(),
            (Key::EdPrivate(k), KeyFormat::Pkcs8) => {
                // As OpenSSL writes it: version 1, without the public key.
                let mut out = vec![0x30, 0x2E, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
                out.extend_from_slice(&k.to_bytes());
                out
            }
            (Key::EdPublic(k), KeyFormat::Spki) => k.to_public_key_der().map_err(|e| failed(e.to_string()))?.into_vec(),
            (key, KeyFormat::Pkcs8) => on_curve!(key, private, _p, c => private.as_ref().ok_or_else(wrong)?.to_pkcs8_der().map_err(|e| failed(e.to_string()))?.as_bytes().to_vec(), _ => return Err(wrong())),
            (key, KeyFormat::Sec1) => on_curve!(key, private, public, _c => sec1_der(&private.as_ref().ok_or_else(wrong)?.to_bytes(), &public.to_sec1_bytes()), _ => return Err(wrong())),
            (key, KeyFormat::Spki) if !self.is_private() => on_curve!(key, _p, public, c => public.to_public_key_der().map_err(|e| failed(e.to_string()))?.into_vec(), _ => return Err(wrong())),
            _ => return Err(wrong()),
        })
    }
    /// `key.export({ type, format: "pem" })`.
    pub fn export_pem(&self, format: KeyFormat) -> Result<String> {
        let label = match (format, self.is_private()) {
            (KeyFormat::Pkcs8, _) => "PRIVATE KEY",
            (KeyFormat::Spki, _) => "PUBLIC KEY",
            (KeyFormat::Pkcs1, true) => "RSA PRIVATE KEY",
            (KeyFormat::Pkcs1, false) => "RSA PUBLIC KEY",
            (KeyFormat::Sec1, _) => "EC PRIVATE KEY",
        };
        let text = base64::encode(self.export_der(format)?);
        let mut out = format!("-----BEGIN {label}-----\n");
        for line in text.as_bytes().chunks(64) {
            out.extend(line.iter().map(|b| *b as char));
            out.push('\n');
        }
        Ok(out + "-----END " + label + "-----\n")
    }
}
impl std::fmt::Debug for KeyObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyObject({} {})", self.key_type(), self.asymmetric_key_type())
    }
}

/// The first PEM block whose label is wanted: its label and bytes.
fn pem_block<'a>(text: &'a str, wanted: &[&str]) -> Result<(&'a str, Vec<u8>)> {
    let mut rest = text;
    while let Some(at) = rest.find("-----BEGIN ") {
        rest = &rest[at + 11..];
        let Some((label, body)) = rest.split_once("-----") else { break };
        let Some((body, _)) = body.split_once(&format!("-----END {label}-----")) else { continue };
        if label == "ENCRYPTED PRIVATE KEY" || body.contains("Proc-Type:") {
            let m = "error:07880109:common libcrypto routines::interrupted or cancelled";
            return Err(Error::new(m).with_code("ERR_OSSL_CRYPTO_INTERRUPTED_OR_CANCELLED"));
        }
        if wanted.contains(&label) {
            return Ok((label, base64::decode(body)));
        }
    }
    Err(unsupported())
}
fn private_der(label: &str, der: &[u8]) -> Option<Key> {
    use rsa::pkcs1::DecodeRsaPrivateKey;
    use rsa::pkcs8::DecodePrivateKey;
    if label != "EC PRIVATE KEY" {
        if let Ok(k) = RsaPrivateKey::from_pkcs8_der(der).map_err(drop).or_else(|_| RsaPrivateKey::from_pkcs1_der(der).map_err(drop)) {
            return Some(Key::RsaPrivate(Box::new(k)));
        }
        if let Ok(k) = ed25519_dalek::SigningKey::from_pkcs8_der(der) {
            return Some(Key::EdPrivate(k));
        }
    }
    macro_rules! curve {
        ($c:ident, $v:ident) => {
            if let Ok(k) = $c::SecretKey::from_pkcs8_der(der).map_err(drop).or_else(|_| $c::SecretKey::from_sec1_der(der).map_err(drop)) {
                let public = k.public_key();
                return Some(Key::$v(Some(k), public));
            }
        };
    }
    curve!(p256, P256);
    curve!(p384, P384);
    curve!(p521, P521);
    None
}
/// `createPrivateKey(pem)`: PKCS#8, PKCS#1 and SEC1, not encrypted.
pub fn create_private_key(pem: &str) -> Result<KeyObject> {
    let (label, der) = pem_block(pem, &["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"])?;
    private_der(label, &der).map(KeyObject::new).ok_or_else(unsupported)
}
/// `createPublicKey(pem)`: SPKI or PKCS#1; a private key's PEM gives its public half.
pub fn create_public_key(pem: &str) -> Result<KeyObject> {
    use rsa::pkcs1::DecodeRsaPublicKey;
    use rsa::pkcs8::DecodePublicKey;
    let (label, der) = pem_block(pem, &["PUBLIC KEY", "RSA PUBLIC KEY", "PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"])?;
    if label.ends_with("PRIVATE KEY") {
        return private_der(label, &der).map(|k| public_key_of(&KeyObject::new(k))).ok_or_else(unsupported);
    }
    let rsa = if label == "PUBLIC KEY" { RsaPublicKey::from_public_key_der(&der).ok() } else { RsaPublicKey::from_pkcs1_der(&der).ok() };
    let key = rsa
        .map(|k| Key::RsaPublic(k.n().clone(), k.e().clone(), Some(k)))
        .or_else(|| ed25519_dalek::VerifyingKey::from_public_key_der(&der).ok().map(Key::EdPublic))
        .or_else(|| p256::PublicKey::from_public_key_der(&der).ok().map(|k| Key::P256(None, k)))
        .or_else(|| p384::PublicKey::from_public_key_der(&der).ok().map(|k| Key::P384(None, k)))
        .or_else(|| p521::PublicKey::from_public_key_der(&der).ok().map(|k| Key::P521(None, k)));
    key.map(KeyObject::new).ok_or_else(unsupported)
}
/// `createPublicKey(privateKeyObject)`.
pub fn public_key_of(key: &KeyObject) -> KeyObject {
    KeyObject::new(match &*key.0 {
        Key::RsaPrivate(k) => Key::RsaPublic(k.n().clone(), k.e().clone(), Some(k.to_public_key())),
        Key::EdPrivate(k) => Key::EdPublic(k.verifying_key()),
        Key::P256(_, p) => Key::P256(None, *p),
        Key::P384(_, p) => Key::P384(None, *p),
        Key::P521(_, p) => Key::P521(None, *p),
        Key::RsaPublic(..) | Key::EdPublic(_) => return key.clone(),
    })
}
/// `createPublicKey({ key: jwk, format: "jwk" })`.
pub fn create_public_key_jwk(jwk: &Value) -> Result<KeyObject> {
    from_jwk(jwk, false)
}
/// `createPrivateKey({ key: jwk, format: "jwk" })`.
pub fn create_private_key_jwk(jwk: &Value) -> Result<KeyObject> {
    from_jwk(jwk, true)
}
fn from_jwk(jwk: &Value, private: bool) -> Result<KeyObject> {
    let text = |k: &str| jwk.get(k).and_then(Value::as_str);
    let field = |k: &str| text(k).map(base64::decode);
    let kty = text("kty").ok_or_else(|| jwk_error("Invalid JWK format"))?;
    let bad = || jwk_error(format!("Invalid JWK {kty} key"));
    let no_private = || jwk_error("JWK does not contain private key material");
    let key = match kty {
        "RSA" => {
            let n = BigUint::from_bytes_be(&field("n").ok_or_else(bad)?);
            let e = BigUint::from_bytes_be(&field("e").ok_or_else(bad)?);
            if !private {
                rsa_public(n, e)
            } else {
                let d = BigUint::from_bytes_be(&field("d").ok_or_else(no_private)?);
                let primes = ["p", "q"].iter().map(|k| field(k).map(|b| BigUint::from_bytes_be(&b)).ok_or_else(bad)).collect::<Result<Vec<_>>>()?;
                Key::RsaPrivate(Box::new(RsaPrivateKey::from_components(n, e, d, primes).map_err(|_| bad())?))
            }
        }
        "OKP" => {
            if text("crv") != Some("Ed25519") {
                return Err(bad());
            }
            if private {
                let d: [u8; 32] = field("d").ok_or_else(bad)?.try_into().map_err(|_| bad())?;
                Key::EdPrivate(ed25519_dalek::SigningKey::from_bytes(&d))
            } else {
                let x: [u8; 32] = field("x").ok_or_else(bad)?.try_into().map_err(|_| bad())?;
                Key::EdPublic(ed25519_dalek::VerifyingKey::from_bytes(&x).map_err(|_| bad())?)
            }
        }
        "EC" => {
            let (Some(crv), Some(x), Some(y)) = (text("crv"), field("x"), field("y")) else { return Err(bad()) };
            macro_rules! curve {
                ($c:ident, $v:ident, $size:literal) => {{
                    let pad = |b: Vec<u8>| $size.checked_sub(b.len()).map(|n: usize| [vec![0; n], b].concat()).ok_or_else(bad);
                    let point = [vec![4], pad(x)?, pad(y)?].concat();
                    let public = $c::PublicKey::from_sec1_bytes(&point).map_err(|_| bad())?;
                    let secret = match (private, field("d")) {
                        (false, _) => None,
                        (true, None) => return Err(no_private()),
                        (true, Some(d)) => Some($c::SecretKey::from_slice(&pad(d)?).map_err(|_| bad())?),
                    };
                    Key::$v(secret, public)
                }};
            }
            match crv {
                "P-256" => curve!(p256, P256, 32usize),
                "P-384" => curve!(p384, P384, 48usize),
                "P-521" => curve!(p521, P521, 66usize),
                _ => return Err(Error::type_error("Invalid EC curve name").with_code("ERR_CRYPTO_INVALID_CURVE")),
            }
        }
        _ => return Err(jwk_error(format!("{kty} is not a supported JWK key type"))),
    };
    Ok(KeyObject::new(key))
}

/// What `generateKeyPairSync` returns.
#[derive(Clone, Debug)]
pub struct KeyPair {
    pub public_key: KeyObject,
    pub private_key: KeyObject,
}
fn pair(private: Key) -> KeyPair {
    let private_key = KeyObject::new(private);
    KeyPair { public_key: public_key_of(&private_key), private_key }
}
/// `generateKeyPairSync("rsa", { modulusLength })`. Slow (seconds for 4096 bits in a debug build).
pub fn generate_key_pair_rsa(modulus_length: usize) -> Result<KeyPair> {
    let k = RsaPrivateKey::new(&mut rand::rngs::OsRng, modulus_length).map_err(|e| Error::new(e.to_string()))?;
    Ok(pair(Key::RsaPrivate(Box::new(k))))
}
/// `generateKeyPairSync("ed25519")`.
pub fn generate_key_pair_ed25519() -> KeyPair {
    pair(Key::EdPrivate(ed25519_dalek::SigningKey::generate(&mut rand::rngs::OsRng)))
}
/// `generateKeyPairSync("ec", { namedCurve })`: `prime256v1`/`P-256`, `secp384r1`/`P-384`, `secp521r1`/`P-521`.
pub fn generate_key_pair_ec(named_curve: &str) -> Result<KeyPair> {
    macro_rules! curve {
        ($c:ident, $v:ident) => {{
            let k = $c::SecretKey::random(&mut rand::rngs::OsRng);
            let public = k.public_key();
            Ok(pair(Key::$v(Some(k), public)))
        }};
    }
    match named_curve {
        "prime256v1" | "P-256" => curve!(p256, P256),
        "secp384r1" | "P-384" => curve!(p384, P384),
        "secp521r1" | "P-521" => curve!(p521, P521),
        _ => Err(Error::type_error("Invalid EC curve name").with_code("ERR_CRYPTO_INVALID_CURVE")),
    }
}

/// How an ECDSA signature is written: `dsaEncoding`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DsaEncoding {
    #[default]
    Der,
    /// `r` and `s` side by side, each as long as the curve's field.
    IeeeP1363,
}
fn hash_for(algorithm: Option<&str>, data: &[u8], key: &KeyObject) -> Result<(Algorithm, Vec<u8>)> {
    let a = match (algorithm, key.asymmetric_key_type()) {
        (Some(name), _) => digest_named(name)?,
        (None, _) => Algorithm::Sha256,
    };
    if algorithm.is_some() && key.asymmetric_key_type() == "ed25519" {
        return Err(Error::new("error:1C80007A:Provider routines::invalid digest").with_code("ERR_OSSL_INVALID_DIGEST"));
    }
    let mut h = HashKind::new(a);
    h.push(data);
    Ok((a, h.digest()))
}
/// A digest shorter than the curve's field is the same number with zeros in front; the curves refuse a much shorter one.
fn field_wide(digest: Vec<u8>, size: usize) -> Vec<u8> {
    [vec![0; size.saturating_sub(digest.len())], digest].concat()
}
fn pkcs1(a: Algorithm, digest: &[u8]) -> Pkcs1v15Sign {
    Pkcs1v15Sign { hash_len: Some(digest.len()), prefix: a.der_prefix().into() }
}
/// `sign(algorithm, data, privateKey)`: `None` for Ed25519; RSA is PKCS#1 v1.5, ECDSA is DER.
pub fn sign(algorithm: Option<&str>, data: &[u8], key: &KeyObject) -> Result<Vec<u8>> {
    sign_with(algorithm, data, key, DsaEncoding::Der)
}
/// `sign(algorithm, data, { key, dsaEncoding })`.
pub fn sign_with(algorithm: Option<&str>, data: &[u8], key: &KeyObject, encoding: DsaEncoding) -> Result<Vec<u8>> {
    if !key.is_private() {
        return Err(Error::type_error("Invalid key object type public, expected private.").with_code("ERR_CRYPTO_INVALID_KEY_OBJECT_TYPE"));
    }
    let (a, digest) = hash_for(algorithm, data, key)?;
    let failed = |e: String| Error::new(e);
    match &*key.0 {
        Key::RsaPrivate(k) => k.sign_with_rng(&mut rand::rngs::OsRng, pkcs1(a, &digest), &digest).map_err(|e| failed(e.to_string())),
        Key::EdPrivate(k) => Ok(ed25519_dalek::Signer::sign(k, data).to_bytes().to_vec()),
        key => on_curve!(key, private, _p, c => {
            use c::ecdsa::signature::hazmat::PrehashSigner;
            let Some(k) = private else { return Err(failed("no private key".into())) };
            let signer = c::ecdsa::SigningKey::from_slice(&k.to_bytes()).map_err(|e| failed(e.to_string()))?;
            let s: c::ecdsa::Signature = signer.sign_prehash(&field_wide(digest, k.to_bytes().len())).map_err(|e| failed(e.to_string()))?;
            Ok(if encoding == DsaEncoding::Der { s.to_der().as_bytes().to_vec() } else { s.to_bytes().to_vec() })
        }, _ => Err(failed("no private key".into()))),
    }
}
/// `verify(algorithm, data, key, signature)`: a malformed signature is `false`.
pub fn verify(algorithm: Option<&str>, data: &[u8], key: &KeyObject, signature: &[u8]) -> Result<bool> {
    verify_with(algorithm, data, key, signature, DsaEncoding::Der)
}
/// `verify(algorithm, data, { key, dsaEncoding }, signature)`.
pub fn verify_with(algorithm: Option<&str>, data: &[u8], key: &KeyObject, signature: &[u8], encoding: DsaEncoding) -> Result<bool> {
    let (a, digest) = hash_for(algorithm, data, key)?;
    let public = public_key_of(key);
    Ok(match &*public.0 {
        Key::RsaPublic(_, _, Some(k)) => k.verify(pkcs1(a, &digest), &digest, signature).is_ok(),
        Key::EdPublic(k) => ed25519_dalek::Signature::from_slice(signature).is_ok_and(|s| k.verify_strict(data, &s).is_ok()),
        key => on_curve!(key, _k, public, c => {
            use c::ecdsa::signature::hazmat::PrehashVerifier;
            let parsed = if encoding == DsaEncoding::Der { c::ecdsa::Signature::from_der(signature) } else { c::ecdsa::Signature::from_slice(signature) };
            match (parsed, c::ecdsa::VerifyingKey::from_sec1_bytes(&public.to_sec1_bytes())) {
                (Ok(s), Ok(k)) => k.verify_prehash(&field_wide(digest, s.to_bytes().len() / 2), &s).is_ok(),
                _ => false,
            }
        }, _ => false),
    })
}
