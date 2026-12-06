//! At-rest encryption for chats.
//!
//! Writing needs only the public key, so the app can save chats without a password.
//! Reading needs the private key, which is stored encrypted with a key derived from the
//! user's password (scrypt). `lama_decrypt.py` (kept outside this repo) implements the same format.
//!
//! keys.json : {"v":1,"pub","salt","n_log","r","p","nonce","enc_priv"} (base64 fields)
//! chat file : b"LAMA1" | ephemeral X25519 public key (32) | ChaCha20-Poly1305 ciphertext
//!             key = HKDF-SHA256(ikm = ECDH, salt = eph_pub || recipient_pub, info = INFO), nonce = 0

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey, StaticSecret};

const MAGIC: &[u8] = b"LAMA1";
const INFO: &[u8] = b"lama-code chat v1";

#[derive(Serialize, Deserialize, Clone)]
pub struct KeyFile {
    pub v: u32,
    pub r#pub: String,
    pub salt: String,
    pub n_log: u8,
    pub r: u32,
    pub p: u32,
    pub nonce: String,
    pub enc_priv: String,
}

fn password_key(pw: &str, salt: &[u8], n_log: u8, r: u32, p: u32) -> Result<[u8; 32], String> {
    let params = scrypt::Params::new(n_log, r, p, 32).map_err(|e| e.to_string())?;
    let mut out = [0u8; 32];
    scrypt::scrypt(pw.as_bytes(), salt, &params, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Create a new key pair protected by `pw`.
pub fn create_keys(pw: &str) -> Result<KeyFile, String> {
    let secret = StaticSecret::random_from_rng(OsRng);
    let public = PublicKey::from(&secret);
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    let (n_log, r, p) = (15, 8, 1);
    let k = password_key(pw, &salt, n_log, r, p)?;
    let enc = ChaCha20Poly1305::new(Key::from_slice(&k)).encrypt(Nonce::from_slice(&nonce), secret.to_bytes().as_slice()).map_err(|_| "encrypt failed")?;
    Ok(KeyFile {
        v: 1,
        r#pub: B64.encode(public.as_bytes()),
        salt: B64.encode(salt),
        n_log,
        r,
        p,
        nonce: B64.encode(nonce),
        enc_priv: B64.encode(enc),
    })
}

fn b32(s: &str) -> Result<[u8; 32], String> {
    B64.decode(s).map_err(|e| e.to_string())?.try_into().map_err(|_| "bad key length".to_string())
}

/// Unlock the private key with the password. Wrong password -> Err.
pub fn unlock(kf: &KeyFile, pw: &str) -> Result<StaticSecret, String> {
    let salt = B64.decode(&kf.salt).map_err(|e| e.to_string())?;
    let nonce = B64.decode(&kf.nonce).map_err(|e| e.to_string())?;
    let k = password_key(pw, &salt, kf.n_log, kf.r, kf.p)?;
    let enc = B64.decode(&kf.enc_priv).map_err(|e| e.to_string())?;
    let raw = ChaCha20Poly1305::new(Key::from_slice(&k))
        .decrypt(Nonce::from_slice(&nonce), enc.as_slice())
        .map_err(|_| "Falsches Passwort".to_string())?;
    let raw: [u8; 32] = raw.try_into().map_err(|_| "bad key")?;
    Ok(StaticSecret::from(raw))
}

fn derive(shared: &[u8], eph: &[u8], recip: &[u8]) -> [u8; 32] {
    let mut salt = eph.to_vec();
    salt.extend_from_slice(recip);
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(&salt), shared);
    let mut k = [0u8; 32];
    hk.expand(INFO, &mut k).expect("hkdf length");
    k
}

pub fn seal(kf: &KeyFile, plain: &[u8]) -> Result<Vec<u8>, String> {
    let recip = PublicKey::from(b32(&kf.r#pub)?);
    let eph = StaticSecret::random_from_rng(OsRng);
    let eph_pub = PublicKey::from(&eph);
    let k = derive(eph.diffie_hellman(&recip).as_bytes(), eph_pub.as_bytes(), recip.as_bytes());
    // Nonce 0 is safe: every file uses a fresh ephemeral key, so every key is used once.
    let ct = ChaCha20Poly1305::new(Key::from_slice(&k)).encrypt(Nonce::from_slice(&[0u8; 12]), plain).map_err(|_| "encrypt failed")?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(eph_pub.as_bytes());
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn open(secret: &StaticSecret, data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < MAGIC.len() + 32 + 16 || !data.starts_with(MAGIC) {
        return Err("not a Lama Code chat file".into());
    }
    let eph: [u8; 32] = data[MAGIC.len()..MAGIC.len() + 32].try_into().unwrap();
    let recip = PublicKey::from(secret);
    let k = derive(secret.diffie_hellman(&PublicKey::from(eph)).as_bytes(), &eph, recip.as_bytes());
    ChaCha20Poly1305::new(Key::from_slice(&k))
        .decrypt(Nonce::from_slice(&[0u8; 12]), &data[MAGIC.len() + 32..])
        .map_err(|_| "Datei beschädigt oder falscher Schlüssel".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_wrong_password() {
        let kf = create_keys("geheim").unwrap();
        let sealed = seal(&kf, b"hallo lama").unwrap();
        let sk = unlock(&kf, "geheim").unwrap();
        assert_eq!(open(&sk, &sealed).unwrap(), b"hallo lama");
        assert!(unlock(&kf, "falsch").is_err());
        let mut broken = sealed.clone();
        *broken.last_mut().unwrap() ^= 1;
        assert!(open(&sk, &broken).is_err());
    }
}
