//! Encryption-at-rest for profiles, subscriptions and the separate mesh trust vault.
//!
//! A random 32-byte key is generated on first launch and stored next to the
//! config with 0600 permissions (or via `XROSE_SECRET_KEY` for headless use).
//! This is not a substitute for an OS keychain, but it keeps tokens and node
//! passwords out of plaintext database files and backups.

use std::fs;
use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, Generate, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result, io_context};

const PREFIX: &str = "enc:v1:";
const NONCE_LEN: usize = 12;
pub(super) const AUTH_OVERHEAD: usize = NONCE_LEN + 16; // nonce and Poly1305 tag

#[derive(Clone)]
pub struct SecretBox {
    cipher: ChaCha20Poly1305,
    hash_key: [u8; 32],
}

impl SecretBox {
    pub fn load_or_create(key_path: &Path) -> Result<Self> {
        if let Some(key) = read_key(key_path)? {
            return Ok(Self::from_key(&key));
        }
        // Two first launches must see one complete key, never a partial write
        // or a replacement key that strands a freshly initialized trust vault.
        let key = Key::try_generate().map_err(|_| Error::other("无法生成本机密钥，请稍后重试"))?;
        let dir = key_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(dir).map_err(|e| io_context(dir, e))?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| io_context(dir, e))?;
        file.write_all(hex::encode(key).as_bytes())
            .and_then(|_| file.as_file().sync_all())
            .map_err(|e| io_context(key_path, e))?;
        match file.persist_noclobber(key_path) {
            Ok(_) => Ok(Self::from_key(&key)),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = read_key(key_path)?
                    .ok_or_else(|| Error::other("无法读取本机密钥，请稍后重试"))?;
                Ok(Self::from_key(&existing))
            }
            Err(e) => Err(io_context(key_path, e.error)),
        }
    }

    fn from_key(key: &Key) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"xrose-keyed-hash-v1:");
        hasher.update(key.as_slice());
        let hash_key: [u8; 32] = hasher.finalize().into();
        let cipher = ChaCha20Poly1305::new(key);
        Self { cipher, hash_key }
    }

    /// Never recreate a missing key or write with a stale in-memory key.
    pub(super) fn has_current_key(&self, key_path: &Path) -> bool {
        matches!(read_key(key_path), Ok(Some(key)) if Self::from_key(&key).hash_key == self.hash_key)
    }

    /// Binary nonce || ciphertext || tag. The caller supplies the local format
    /// and context as AAD. Unlike the legacy profile codec, never pass through plaintext.
    pub(super) fn encrypt_authenticated(&self, aad: &[u8], bytes: &[u8]) -> Result<Vec<u8>> {
        if aad.is_empty() {
            return Err(Error::other("缺少加密上下文"));
        }
        let nonce =
            Nonce::try_generate().map_err(|_| Error::other("无法生成安全随机数，请稍后重试"))?;
        let ciphertext = self
            .cipher
            .encrypt(&nonce, Payload { msg: bytes, aad })
            .map_err(|_| Error::other("信任库加密失败，未保存更改"))?;
        Ok([nonce.as_slice(), &ciphertext].concat())
    }

    pub(super) fn decrypt_authenticated(&self, aad: &[u8], bytes: &[u8]) -> Result<Vec<u8>> {
        if aad.is_empty() || bytes.len() < AUTH_OVERHEAD {
            return Err(Error::other("加密数据格式无效"));
        }
        let (nonce, msg) = bytes.split_at(NONCE_LEN);
        let nonce = Nonce::try_from(nonce).map_err(|_| Error::other("加密数据格式无效"))?;
        self.cipher
            .decrypt(&nonce, Payload { msg, aad })
            .map_err(|_| Error::other("密钥不匹配或加密数据损坏"))
    }

    /// Computes a domain-separated, deterministic keyed hash without leaking `value`.
    pub fn keyed_hash(&self, namespace: &str, value: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.hash_key);
        hasher.update(namespace.as_bytes());
        hasher.update(b":");
        hasher.update(value.as_bytes());
        hex::encode(hasher.finalize())
    }

    pub fn encrypt(&self, plaintext: &str) -> String {
        let nonce = Nonce::generate();
        match self.cipher.encrypt(&nonce, plaintext.as_bytes()) {
            Ok(ciphertext) => {
                let mut payload = nonce.to_vec();
                payload.extend_from_slice(&ciphertext);
                format!(
                    "{PREFIX}{}",
                    base64::engine::general_purpose::STANDARD.encode(payload)
                )
            }
            Err(_) => plaintext.to_string(),
        }
    }

    pub fn decrypt(&self, value: &str) -> Result<String> {
        let Some(encoded) = value.strip_prefix(PREFIX) else {
            return Ok(value.to_string());
        };
        let payload = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| Error::other(format!("解密失败：{e}")))?;
        if payload.len() < 12 {
            return Err(Error::other("加密数据长度无效"));
        }
        let (nonce, ciphertext) = payload.split_at(12);
        let nonce = Nonce::try_from(nonce).map_err(|_| Error::other("加密数据长度无效"))?;
        let plaintext = self
            .cipher
            .decrypt(&nonce, ciphertext)
            .map_err(|_| Error::other("解密失败：密钥不匹配或数据损坏"))?;
        String::from_utf8(plaintext).map_err(|e| Error::other(format!("解密后不是 UTF-8：{e}")))
    }

    pub fn is_encrypted(value: &str) -> bool {
        value.starts_with(PREFIX)
    }
}

fn read_key(key_path: &Path) -> Result<Option<Key>> {
    if let Ok(encoded) = std::env::var("XROSE_SECRET_KEY") {
        return decode_key(&encoded).map(Some);
    }
    match fs::read_to_string(key_path) {
        Ok(text) => decode_key(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_context(key_path, e)),
    }
}

fn decode_key(encoded: &str) -> Result<Key> {
    let bytes = hex::decode(encoded.trim())
        .map_err(|_| Error::other("密钥格式错误（需要 64 位十六进制）"))?;
    Key::try_from(bytes.as_slice()).map_err(|_| Error::other("密钥长度错误（需要 32 字节）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_binary_codec_binds_context_and_never_falls_back() {
        let secret = SecretBox::from_key(&Key::generate());
        let other = SecretBox::from_key(&Key::generate());
        let aad = b"fixture-context";
        let data = b"\x00\xffbinary";
        let mut sealed = secret.encrypt_authenticated(aad, data).unwrap();
        let second = secret.encrypt_authenticated(aad, data).unwrap();
        assert_ne!(&sealed[..NONCE_LEN], &second[..NONCE_LEN]);
        assert_eq!(sealed.len(), data.len() + AUTH_OVERHEAD);
        assert_eq!(
            secret.decrypt_authenticated(aad, &sealed).unwrap(),
            data.as_slice()
        );
        assert!(secret.encrypt_authenticated(&[], data).is_err());
        assert!(secret.decrypt_authenticated(b"other", &sealed).is_err());
        assert!(other.decrypt_authenticated(aad, &sealed).is_err());
        assert!(secret.decrypt_authenticated(aad, data).is_err());
        assert!(
            secret
                .decrypt_authenticated(aad, &sealed[..AUTH_OVERHEAD - 1])
                .is_err()
        );
        *sealed.last_mut().unwrap() ^= 1;
        assert!(secret.decrypt_authenticated(aad, &sealed).is_err());
    }

    #[test]
    fn encrypt_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let secret = SecretBox::load_or_create(&dir.path().join("key")).unwrap();
        let encrypted = secret.encrypt("top secret");
        assert!(SecretBox::is_encrypted(&encrypted));
        assert!(!encrypted.contains("top secret"));
        assert_eq!(secret.decrypt(&encrypted).unwrap(), "top secret");
        assert_eq!(secret.decrypt("plain").unwrap(), "plain");
    }

    #[test]
    fn concurrent_first_launch_uses_a_single_complete_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let start = std::sync::Barrier::new(2);
        let open = || {
            start.wait();
            SecretBox::load_or_create(&path).unwrap()
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(open);
            let first = open();
            let second = other.join().unwrap();
            assert!(first.has_current_key(&path) && second.has_current_key(&path));
        });
    }

    #[test]
    fn key_is_reused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let first = SecretBox::load_or_create(&path).unwrap();
        let second = SecretBox::load_or_create(&path).unwrap();
        let value = first.encrypt("x");
        assert_eq!(second.decrypt(&value).unwrap(), "x");
        let h1 = first.keyed_hash("egress-v1", "198.51.100.24");
        let h2 = second.keyed_hash("egress-v1", "198.51.100.24");
        let h_other_ns = second.keyed_hash("other-ns", "198.51.100.24");
        assert_eq!(h1, h2);
        assert_ne!(h1, h_other_ns);
        assert!(!h1.contains("198.51.100.24"));
    }
}
