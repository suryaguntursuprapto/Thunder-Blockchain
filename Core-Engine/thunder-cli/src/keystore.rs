// ---------------------------------------------------------------------------
//  Thunder Blockchain — Keystore
// ---------------------------------------------------------------------------
//  A node or wallet key encrypted with a password, so the file alone does
//  not give away the key: scrypt turns the password into a key, and
//  XChaCha20-Poly1305 encrypts the secret. The header is authenticated too,
//  so changing the address or the scrypt settings makes decryption fail.
// ---------------------------------------------------------------------------

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};

/// scrypt cost for new keystores: 2^17 × 8 × 128 bytes = 128 MiB, about a
/// second per guess.
pub const LOG_N: u8 = 17;
/// Shortest password a new keystore accepts.
pub const MIN_PASSWORD_LEN: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keystore {
    pub version: u32,
    /// Address of the key, so the file says whose it is without the password.
    pub address: String,
    pub kdf: Kdf,
    /// 24-byte XChaCha20-Poly1305 nonce, hex.
    pub nonce: String,
    /// The encrypted secret (hex key or seed phrase), hex.
    pub ciphertext: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kdf {
    pub name: String,
    pub log_n: u8,
    pub r: u32,
    pub p: u32,
    pub salt: String,
}

impl Keystore {
    /// Encrypt `secret` (a hex key or seed phrase) that belongs to `address`.
    pub fn encrypt(secret: &str, address: &str, password: &str, log_n: u8) -> Result<Self, String> {
        let salt: [u8; 32] = rand::random();
        let nonce: [u8; 24] = rand::random();
        let kdf = Kdf {
            name: "scrypt".into(),
            log_n,
            r: 8,
            p: 1,
            salt: hex::encode(salt),
        };
        let mut keystore = Self {
            version: 1,
            address: address.to_string(),
            kdf,
            nonce: hex::encode(nonce),
            ciphertext: String::new(),
        };
        let cipher = XChaCha20Poly1305::new(&keystore.derive_key(password)?.into());
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: secret.as_bytes(),
                    aad: &keystore.header(),
                },
            )
            .map_err(|_| "encryption failed".to_string())?;
        keystore.ciphertext = hex::encode(ciphertext);
        Ok(keystore)
    }

    /// The secret, if `password` is right and the file is unchanged.
    pub fn decrypt(&self, password: &str) -> Result<String, String> {
        if self.version != 1 || self.kdf.name != "scrypt" {
            return Err("unsupported keystore version".into());
        }
        let nonce = hex::decode(&self.nonce)
            .ok()
            .filter(|n| n.len() == 24)
            .ok_or("keystore nonce is invalid")?;
        let ciphertext =
            hex::decode(&self.ciphertext).map_err(|_| "keystore ciphertext is invalid")?;
        let cipher = XChaCha20Poly1305::new(&self.derive_key(password)?.into());
        let secret = cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &self.header(),
                },
            )
            .map_err(|_| "wrong password, or the keystore was changed".to_string())?;
        String::from_utf8(secret).map_err(|_| "keystore holds no valid secret".to_string())
    }

    fn derive_key(&self, password: &str) -> Result<[u8; 32], String> {
        // Bounded so a crafted file cannot make the node use gigabytes.
        if !(10..=20).contains(&self.kdf.log_n) || self.kdf.r != 8 || self.kdf.p != 1 {
            return Err("unsupported scrypt settings in the keystore".into());
        }
        let salt = hex::decode(&self.kdf.salt).map_err(|_| "keystore salt is invalid")?;
        let params = scrypt::Params::new(self.kdf.log_n, self.kdf.r, self.kdf.p, 32)
            .map_err(|e| e.to_string())?;
        let mut key = [0u8; 32];
        scrypt::scrypt(password.as_bytes(), &salt, &params, &mut key).map_err(|e| e.to_string())?;
        Ok(key)
    }

    /// Everything but the ciphertext, bound to it as associated data.
    fn header(&self) -> Vec<u8> {
        format!(
            "thunder-keystore|{}|{}|{}|{}|{}|{}|{}",
            self.version,
            self.address,
            self.kdf.name,
            self.kdf.log_n,
            self.kdf.r,
            self.kdf.p,
            self.kdf.salt
        )
        .into_bytes()
    }
}

/// The keystore password: from `--password-file`, the
/// THUNDER_KEYSTORE_PASSWORD environment variable, or typed at the terminal.
pub fn read_password(password_file: Option<&str>, prompt: &str) -> Result<String, String> {
    if let Some(path) = password_file {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("Cannot read password file {}: {}", path, e))?;
        return Ok(text.trim_end_matches(['\r', '\n']).to_string());
    }
    if let Ok(password) = std::env::var("THUNDER_KEYSTORE_PASSWORD") {
        return Ok(password);
    }
    rpassword::prompt_password(prompt).map_err(|e| format!("Cannot read the password: {}", e))
}

/// Read and decrypt the keystore at `path`; returns the secret.
pub fn open(path: &str, password_file: Option<&str>) -> Result<String, String> {
    let json = std::fs::read_to_string(path)
        .map_err(|e| format!("Cannot read keystore {}: {}", path, e))?;
    let keystore: Keystore = serde_json::from_str(&json)
        .map_err(|e| format!("{} is not a Thunder keystore: {}", path, e))?;
    let password = read_password(
        password_file,
        &format!("  [🔑] Password for {}: ", keystore.address),
    )?;
    keystore.decrypt(&password)
}

/// Write `keystore` to a new file only its owner can read.
pub fn write_new(path: &str, keystore: &Keystore) -> Result<(), String> {
    let json = serde_json::to_string_pretty(keystore).expect("serialize keystore");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, json.as_bytes()))
        .map_err(|e| format!("Cannot write {}: {}", path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Cheap settings: the format is what is tested, not the cost.
    const TEST_LOG_N: u8 = 10;

    #[test]
    fn test_the_right_password_opens_it() {
        let ks = Keystore::encrypt(
            "ab".repeat(32).as_str(),
            "0x01",
            "correct horse",
            TEST_LOG_N,
        )
        .unwrap();
        assert_eq!(ks.decrypt("correct horse").unwrap(), "ab".repeat(32));
        assert!(
            !ks.ciphertext.contains(&"ab".repeat(32)),
            "the secret is not stored in the clear"
        );
        assert!(ks.decrypt("wrong horse").is_err());
    }

    #[test]
    fn test_a_changed_file_does_not_open() {
        let ks = Keystore::encrypt("secret words", "0x01", "correct horse", TEST_LOG_N).unwrap();
        let mut other = ks.clone();
        other.address = "0x02".into();
        assert!(
            other.decrypt("correct horse").is_err(),
            "address is authenticated"
        );
        let mut other = ks.clone();
        other.kdf.log_n = 30;
        assert!(other
            .decrypt("correct horse")
            .unwrap_err()
            .contains("unsupported"));
        let mut other = ks.clone();
        other.ciphertext.replace_range(
            0..2,
            if &ks.ciphertext[0..2] == "00" {
                "01"
            } else {
                "00"
            },
        );
        assert!(other.decrypt("correct horse").is_err());
    }

    #[test]
    fn test_two_keystores_of_one_secret_differ() {
        let a = Keystore::encrypt("s", "0x01", "pw-pw-pw-pw", TEST_LOG_N).unwrap();
        let b = Keystore::encrypt("s", "0x01", "pw-pw-pw-pw", TEST_LOG_N).unwrap();
        assert_ne!((a.kdf.salt, a.nonce), (b.kdf.salt, b.nonce));
    }
}
