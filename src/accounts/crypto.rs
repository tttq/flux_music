//! AES-256-GCM encryption for stored cookies.

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};

#[derive(Clone)]
pub struct Encryptor {
    key: [u8; 32],
}

impl std::fmt::Debug for Encryptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encryptor").finish()
    }
}

impl Encryptor {
    pub fn new(passphrase: &str) -> Result<Self> {
        if passphrase.trim().is_empty() {
            return Err(AppError::config("加密密钥不能为空"));
        }
        let digest = Sha256::digest(passphrase.as_bytes());
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        Ok(Self { key })
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        let cipher = Aes256Gcm::new_from_slice(&self.key)
            .map_err(|error| AppError::config(format!("初始化加密器失败：{error}")))?;
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext.as_bytes())
            .map_err(|error| AppError::config(format!("加密 Cookie 失败：{error}")))?;
        let mut output = nonce_bytes.to_vec();
        output.extend(ciphertext);
        Ok(STANDARD.encode(output))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        let raw = STANDARD
            .decode(encoded.trim())
            .map_err(|error| AppError::config(format!("Cookie 密文不是合法 base64：{error}")))?;
        if raw.len() <= 12 {
            return Err(AppError::config("Cookie 密文长度异常"));
        }
        let (nonce_bytes, ciphertext) = raw.split_at(12);
        let cipher = Aes256Gcm::new_from_slice(&self.key)
            .map_err(|error| AppError::config(format!("初始化加密器失败：{error}")))?;
        let plaintext = cipher
            .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
            .map_err(|_| AppError::config("Cookie 解密失败，请检查加密密钥是否变更"))?;
        String::from_utf8(plaintext)
            .map_err(|error| AppError::config(format!("Cookie 不是合法 UTF-8：{error}")))
    }
}

/// Builds a safe hint such as `MUSIC_U=abcd…; __csrf=efgh…`.
pub fn cookie_hint(cookie: &str) -> String {
    let mut parts = Vec::new();
    for pair in cookie.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = value.trim();
        let preview: String = value.chars().take(4).collect();
        if value.is_empty() {
            parts.push(name.to_string());
        } else {
            parts.push(format!("{name}={preview}…"));
        }
        if parts.len() >= 4 {
            break;
        }
    }
    if parts.is_empty() {
        "空 Cookie".to_string()
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_cookie() {
        let encryptor = Encryptor::new("test-secret").unwrap();
        let encrypted = encryptor.encrypt("MUSIC_U=abc; __csrf=def").unwrap();
        assert_ne!(encrypted, "MUSIC_U=abc; __csrf=def");
        assert_eq!(
            encryptor.decrypt(&encrypted).unwrap(),
            "MUSIC_U=abc; __csrf=def"
        );
    }

    #[test]
    fn wrong_key_fails() {
        let first = Encryptor::new("a").unwrap();
        let second = Encryptor::new("b").unwrap();
        let encrypted = first.encrypt("secret").unwrap();
        assert!(second.decrypt(&encrypted).is_err());
    }

    #[test]
    fn hints_hide_values() {
        assert_eq!(
            cookie_hint("MUSIC_U=1234567890; __csrf=abcdef"),
            "MUSIC_U=1234…; __csrf=abcd…"
        );
        assert_eq!(cookie_hint(""), "空 Cookie");
    }
}
