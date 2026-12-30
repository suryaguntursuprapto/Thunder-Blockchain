// ---------------------------------------------------------------------------
//  Thunder Blockchain — Core Cryptographic Primitives (Hybrid Post-Quantum)
// ---------------------------------------------------------------------------
//  Provides SHA3-256 / SHA-512 / SHA-256 hashing, Hybrid Ed25519 + ML-DSA-65
//  (FIPS 204) key-pair generation, digital signatures, 256-bit addresses,
//  and 24-word (256-bit entropy) BIP-39 / HKDF-SHA512 key derivation.
// ---------------------------------------------------------------------------

use bip39::{Language, Mnemonic};
use ed25519_dalek::{Signer as EdSigner, SigningKey, VerifyingKey};
use fips204::ml_dsa_65;
use fips204::traits::{
    KeyGen as PqKeyGen, SerDes as PqSerDes, Signer as PqSigner, Verifier as PqVerifier,
};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use sha3::Sha3_256;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

// ── Constants ──────────────────────────────────────────────────────────────

pub const HASH_LEN: usize = 32;
pub const ADDRESS_LEN: usize = 32;

pub const ED25519_PUBLIC_KEY_LEN: usize = 32;
pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = ml_dsa_65::PK_LEN;
pub const HYBRID_PUBLIC_KEY_LEN: usize = ED25519_PUBLIC_KEY_LEN + ML_DSA_65_PUBLIC_KEY_LEN;

pub const ED25519_SIGNATURE_LEN: usize = 64;
pub const ML_DSA_65_SIGNATURE_LEN: usize = ml_dsa_65::SIG_LEN;
pub const HYBRID_SIGNATURE_LEN: usize = ED25519_SIGNATURE_LEN + ML_DSA_65_SIGNATURE_LEN;

// ── Types ──────────────────────────────────────────────────────────────────

/// A 32-byte (256-bit) cryptographic hash.
pub type Hash = [u8; HASH_LEN];

/// A 32-byte (256-bit) post-quantum address derived from a hybrid public key via SHA3-256.
pub type Address = [u8; ADDRESS_LEN];

/// A hybrid digital signature: Ed25519 (64 bytes) || ML-DSA-65 (3309 bytes).
pub type Signature = Vec<u8>;

/// A hybrid public key: Ed25519 (32 bytes) || ML-DSA-65 (1952 bytes).
pub type PublicKey = Vec<u8>;

// ── Hashing ────────────────────────────────────────────────────────────────

/// Compute the SHA3-256 hash of arbitrary data (primary post-quantum hash).
pub fn hash_sha3_256(data: &[u8]) -> Hash {
    let mut hasher = Sha3_256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&result);
    hash
}

/// Compute the SHA-256 hash of arbitrary data.
pub fn hash_sha256(data: &[u8]) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&result);
    hash
}

/// Compute the SHA-512 hash (512-bit digest for high Grover collision resistance).
pub fn hash_sha512(data: &[u8]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut hash = [0u8; 64];
    hash.copy_from_slice(&result);
    hash
}

/// Compute a double SHA3-256 hash (hash of hash).
pub fn double_hash(data: &[u8]) -> Hash {
    hash_sha3_256(&hash_sha3_256(data))
}

// ── Key Pair ───────────────────────────────────────────────────────────────

/// A hybrid post-quantum key pair combining Ed25519 and ML-DSA-65 (FIPS 204).
#[derive(Clone)]
pub struct KeyPair {
    master_seed: [u8; 32],
    ed_signing_key: SigningKey,
    pq_public_bytes: [u8; ML_DSA_65_PUBLIC_KEY_LEN],
    pq_signing_key: ml_dsa_65::PrivateKey,
}

impl KeyPair {
    /// Generate a new random hybrid key pair from 256-bit OS entropy.
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self::from_secret_bytes(&seed)
    }

    /// Deterministically derive a hybrid (Ed25519 + ML-DSA-65) key pair from a 32-byte master seed.
    pub fn from_secret_bytes(bytes: &[u8; 32]) -> Self {
        let hk = Hkdf::<Sha512>::new(Some(b"thunder-hybrid-v2"), bytes);

        let mut ed_seed = [0u8; 32];
        hk.expand(b"ed25519", &mut ed_seed)
            .expect("32-byte HKDF expansion cannot fail");

        let mut pq_seed = [0u8; 32];
        hk.expand(b"ml-dsa-65", &mut pq_seed)
            .expect("32-byte HKDF expansion cannot fail");

        let ed_signing_key = SigningKey::from_bytes(&ed_seed);
        let (pq_public_key, pq_signing_key) = ml_dsa_65::KG::keygen_from_seed(&pq_seed);
        let pq_public_bytes = pq_public_key.into_bytes();

        Self {
            master_seed: *bytes,
            ed_signing_key,
            pq_public_bytes,
            pq_signing_key,
        }
    }

    /// Return the 32-byte master secret seed.
    pub fn secret_bytes(&self) -> &[u8; 32] {
        &self.master_seed
    }

    /// Return the 1984-byte hybrid public key (`Ed25519 || ML-DSA-65`).
    pub fn public_key(&self) -> PublicKey {
        let mut pk = Vec::with_capacity(HYBRID_PUBLIC_KEY_LEN);
        pk.extend_from_slice(&self.ed_signing_key.verifying_key().to_bytes());
        pk.extend_from_slice(&self.pq_public_bytes);
        pk
    }

    /// Return the 32-byte Ed25519 public key component.
    pub fn ed25519_public_key(&self) -> [u8; ED25519_PUBLIC_KEY_LEN] {
        self.ed_signing_key.verifying_key().to_bytes()
    }

    /// Return the 1952-byte ML-DSA-65 public key component.
    pub fn mldsa_public_key(&self) -> &[u8; ML_DSA_65_PUBLIC_KEY_LEN] {
        &self.pq_public_bytes
    }

    /// Derive a 32-byte (256-bit) address from the hybrid public key.
    pub fn address(&self) -> Address {
        address_from_public_key(&self.public_key())
    }

    /// Sign arbitrary data using both Ed25519 and ML-DSA-65, returning a 3373-byte hybrid signature.
    pub fn sign(&self, data: &[u8]) -> Signature {
        let ed_sig = self.ed_signing_key.sign(data);
        let pq_sig = self
            .pq_signing_key
            .try_sign(data, b"")
            .expect("ML-DSA-65 signing with empty context cannot fail");

        let mut sig = Vec::with_capacity(HYBRID_SIGNATURE_LEN);
        sig.extend_from_slice(&ed_sig.to_bytes());
        sig.extend_from_slice(&pq_sig);
        sig
    }
}

// ── Standalone helpers ─────────────────────────────────────────────────────

/// Derive a 32-byte (256-bit) address from a hybrid public key via SHA3-256.
pub fn address_from_public_key(public_key: &PublicKey) -> Address {
    hash_sha3_256(public_key)
}

/// A hybrid public key, parsed: the Ed25519 point decompressed, and the
/// ML-DSA-65 key hashed and transformed (NTT) for verification.
struct ParsedKey {
    ed: VerifyingKey,
    pq: ml_dsa_65::PublicKey,
}

/// Parse a hybrid public key; `None` if either part is not a valid key.
fn parse_key(public_key: &[u8]) -> Option<ParsedKey> {
    if public_key.len() != HYBRID_PUBLIC_KEY_LEN {
        return None;
    }
    let (ed_pk_bytes, pq_pk_slice) = public_key.split_at(ED25519_PUBLIC_KEY_LEN);
    let ed_pk_arr: [u8; ED25519_PUBLIC_KEY_LEN] = ed_pk_bytes.try_into().ok()?;
    let pq_pk_arr: [u8; ML_DSA_65_PUBLIC_KEY_LEN] = pq_pk_slice.try_into().ok()?;
    Some(ParsedKey {
        ed: VerifyingKey::from_bytes(&ed_pk_arr).ok()?,
        pq: ml_dsa_65::PublicKey::try_from_bytes(pq_pk_arr).ok()?,
    })
}

/// Parsed keys by their full bytes.
type KeyShard = RwLock<HashMap<Box<[u8]>, Arc<ParsedKey>>>;

/// Recently used public keys, parsed, by their full bytes. Parsing an
/// ML-DSA-65 key costs about a sixth of a verification, and the same senders
/// and validators sign again and again. Lookups compare every byte of the
/// key, so a cached key is only ever used for exactly that key; an attacker
/// with many keys only pushes others out, back to parsing each time. At most
/// `shards * per_shard` keys (about 8 KB each) are kept.
struct KeyCache {
    shards: Vec<KeyShard>,
    per_shard: usize,
}

impl KeyCache {
    fn new(shards: usize, per_shard: usize) -> Self {
        Self {
            shards: (0..shards).map(|_| Default::default()).collect(),
            per_shard,
        }
    }

    /// The parsed `public_key`, from the cache or parsed now (and kept, if
    /// valid).
    fn get(&self, public_key: &[u8]) -> Option<Arc<ParsedKey>> {
        let shard = &self.shards[usize::from(*public_key.first()?) % self.shards.len()];
        let cached = shard
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(public_key)
            .cloned();
        if cached.is_some() {
            return cached;
        }
        let parsed = Arc::new(parse_key(public_key)?);
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        if map.len() >= self.per_shard {
            // Any one: keys are hashed with a random seed, so an attacker
            // cannot pick which.
            if let Some(old) = map.keys().next().cloned() {
                map.remove(&old);
            }
        }
        map.insert(public_key.into(), parsed.clone());
        Some(parsed)
    }
}

/// 16 shards of 512: up to 8192 keys, about 64 MB.
static KEY_CACHE: LazyLock<KeyCache> = LazyLock::new(|| KeyCache::new(16, 512));

/// Verify a hybrid signature (`Ed25519 || ML-DSA-65`): BOTH signatures must be valid.
pub fn verify_signature(public_key: &PublicKey, message: &[u8], signature: &Signature) -> bool {
    verify_with(&KEY_CACHE, public_key, message, signature)
}

fn verify_with(cache: &KeyCache, public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    if public_key.len() != HYBRID_PUBLIC_KEY_LEN || signature.len() != HYBRID_SIGNATURE_LEN {
        return false;
    }
    let Some(key) = cache.get(public_key) else {
        return false;
    };
    let (ed_sig_bytes, pq_sig_slice) = signature.split_at(ED25519_SIGNATURE_LEN);
    let Ok(ed_sig) = ed25519_dalek::Signature::from_slice(ed_sig_bytes) else {
        return false;
    };
    // Strict: also refuses small-order keys and R values, so a signature
    // cannot be valid for more than one message under a weak key.
    if key.ed.verify_strict(message, &ed_sig).is_err() {
        return false;
    }
    let Ok(pq_sig_arr): Result<[u8; ML_DSA_65_SIGNATURE_LEN], _> = pq_sig_slice.try_into() else {
        return false;
    };
    key.pq.verify(message, &pq_sig_arr, b"")
}

// ── Mnemonic & Display helpers ─────────────────────────────────────────────

/// Generate a new 24-word Thunder seed phrase with 256-bit entropy (post-quantum Grover resistant).
pub fn generate_mnemonic() -> String {
    let mut rng = OsRng;
    let mut entropy = [0u8; 32];
    rng.fill_bytes(&mut entropy);
    let mnemonic = Mnemonic::from_entropy_in(Language::English, &entropy).unwrap();
    mnemonic.to_string()
}

/// Derive a Hybrid KeyPair from a seed phrase (12 or 24 words) and account index using HKDF-SHA512.
pub fn derive_keypair_from_seed(
    mnemonic_phrase: &str,
    account_index: u32,
) -> Result<KeyPair, &'static str> {
    let mnemonic = Mnemonic::parse_in(Language::English, mnemonic_phrase)
        .map_err(|_| "Invalid seed phrase")?;

    let seed = mnemonic.to_seed("");
    let hk = Hkdf::<Sha512>::new(None, &seed);
    let mut okm = [0u8; 32];
    let info = format!("thunder-pq-account-{}", account_index);
    hk.expand(info.as_bytes(), &mut okm)
        .map_err(|_| "HKDF expansion failed")?;

    Ok(KeyPair::from_secret_bytes(&okm))
}

/// Pretty-print a hash as a hex string.
pub fn hash_to_hex(hash: &Hash) -> String {
    hex::encode(hash)
}

/// Pretty-print a 32-byte address as a hex string prefixed with `0x`.
pub fn address_to_hex(addr: &Address) -> String {
    format!("0x{}", hex::encode(addr))
}

/// Parse a 32-byte hex string (with optional `0x` prefix) into an `Address`.
pub fn address_from_hex(s: &str) -> Result<Address, hex::FromHexError> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    let bytes = hex::decode(s)?;
    if bytes.len() != ADDRESS_LEN {
        return Err(hex::FromHexError::InvalidStringLength);
    }
    let mut addr = [0u8; ADDRESS_LEN];
    addr.copy_from_slice(&bytes);
    Ok(addr)
}

// ── SerializableKeyPair (for JSON export) ──────────────────────────────────

/// A serialisable representation of a hybrid key pair (for wallet export / import).
#[derive(Serialize, Deserialize)]
pub struct SerializableKeyPair {
    pub secret_key: String,
    pub public_key: String,
    pub address: String,
    pub scheme: String,
}

impl From<&KeyPair> for SerializableKeyPair {
    fn from(kp: &KeyPair) -> Self {
        Self {
            secret_key: hex::encode(kp.secret_bytes()),
            public_key: hex::encode(kp.public_key()),
            address: address_to_hex(&kp.address()),
            scheme: "hybrid-ed25519-mldsa65".to_string(),
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_deterministic() {
        let a = hash_sha3_256(b"thunder");
        let b = hash_sha3_256(b"thunder");
        assert_eq!(a, b);
    }

    #[test]
    fn test_hash_different_inputs() {
        let a = hash_sha3_256(b"hello");
        let b = hash_sha3_256(b"world");
        assert_ne!(a, b);
    }

    #[test]
    fn test_hybrid_keypair_sign_verify() {
        let kp = KeyPair::generate();
        assert_eq!(kp.public_key().len(), HYBRID_PUBLIC_KEY_LEN);
        let msg = b"Thunder Blockchain post-quantum transaction";
        let sig = kp.sign(msg);
        assert_eq!(sig.len(), HYBRID_SIGNATURE_LEN);
        assert!(verify_signature(&kp.public_key(), msg, &sig));
    }

    #[test]
    fn test_hybrid_rejects_tampered_ed25519_or_mldsa_component() {
        let kp = KeyPair::generate();
        let msg = b"Thunder Blockchain post-quantum transaction";
        let sig = kp.sign(msg);

        // Corrupt Ed25519 part -> must fail even though ML-DSA-65 is valid
        let mut sig_bad_ed = sig.clone();
        sig_bad_ed[0] ^= 0xff;
        assert!(!verify_signature(&kp.public_key(), msg, &sig_bad_ed));

        // Corrupt ML-DSA-65 part -> must fail even though Ed25519 is valid
        let mut sig_bad_pq = sig.clone();
        sig_bad_pq[ED25519_SIGNATURE_LEN + 10] ^= 0xff;
        assert!(!verify_signature(&kp.public_key(), msg, &sig_bad_pq));
    }

    #[test]
    fn test_rejects_small_order_ed25519_key() {
        // The identity point as public key with R = identity and s = 0 is a
        // "signature" for every message under non-strict Ed25519 rules.
        let kp = KeyPair::generate();
        let msg = b"any message at all";
        let mut identity = [0u8; 32];
        identity[0] = 1;
        let mut weak_sig = [0u8; 64];
        weak_sig[0] = 1;

        let weak_vk = VerifyingKey::from_bytes(&identity).unwrap();
        let weak = ed25519_dalek::Signature::from_bytes(&weak_sig);
        use ed25519_dalek::Verifier;
        assert!(weak_vk.verify(msg, &weak).is_ok(), "precondition");

        let mut pk = kp.public_key();
        pk[..32].copy_from_slice(&identity);
        let mut sig = kp.sign(msg);
        sig[..64].copy_from_slice(&weak_sig);
        assert!(!verify_signature(&pk, msg, &sig));
    }

    /// Keys that share a shard, cached and pushed out again and again: each
    /// signature still verifies only under its own key.
    #[test]
    fn test_key_cache_never_mixes_keys() {
        let cache = KeyCache::new(1, 2);
        let kps: Vec<KeyPair> = (0..4).map(|_| KeyPair::generate()).collect();
        let msg = b"cached keys";
        let sigs: Vec<Signature> = kps.iter().map(|kp| kp.sign(msg)).collect();
        for _ in 0..3 {
            for (i, kp) in kps.iter().enumerate() {
                for (j, sig) in sigs.iter().enumerate() {
                    assert_eq!(verify_with(&cache, &kp.public_key(), msg, sig), i == j);
                }
                assert!(!verify_with(&cache, &kp.public_key(), b"other", &sigs[i]));
            }
            assert!(cache.shards[0].read().unwrap().len() <= 2);
        }
    }

    #[test]
    fn test_key_cache_keeps_at_most_its_capacity() {
        let cache = KeyCache::new(2, 3);
        for _ in 0..12 {
            assert!(cache.get(&KeyPair::generate().public_key()).is_some());
        }
        let kept: usize = cache.shards.iter().map(|s| s.read().unwrap().len()).sum();
        assert!((1..=6).contains(&kept), "kept {kept}");
    }

    /// A key that does not parse is refused, and not kept.
    #[test]
    fn test_key_cache_does_not_keep_invalid_keys() {
        let cache = KeyCache::new(1, 4);
        let kp = KeyPair::generate();
        let sig = kp.sign(b"m");
        // An Ed25519 encoding that is not a point on the curve.
        let not_a_point = (2u8..)
            .map(|b| {
                let mut ed = [0u8; 32];
                ed[0] = b;
                ed
            })
            .find(|ed| VerifyingKey::from_bytes(ed).is_err())
            .unwrap();
        let mut pk = kp.public_key();
        pk[..32].copy_from_slice(&not_a_point);
        assert!(!verify_with(&cache, &pk, b"m", &sig));
        assert!(cache.shards[0].read().unwrap().is_empty());
        assert!(verify_with(&cache, &kp.public_key(), b"m", &sig));
    }

    #[test]
    fn test_invalid_signature_wrong_key() {
        let kp1 = KeyPair::generate();
        let kp2 = KeyPair::generate();
        let msg = b"Thunder Blockchain transaction";
        let sig = kp1.sign(msg);
        assert!(!verify_signature(&kp2.public_key(), msg, &sig));
    }

    #[test]
    fn test_address_derivation_256bit() {
        let kp = KeyPair::generate();
        let addr = kp.address();
        assert_eq!(addr.len(), 32);
        assert_eq!(addr, address_from_public_key(&kp.public_key()));
    }

    #[test]
    fn test_keypair_restore_from_secret() {
        let kp = KeyPair::generate();
        let restored = KeyPair::from_secret_bytes(kp.secret_bytes());
        assert_eq!(kp.public_key(), restored.public_key());
        assert_eq!(kp.address(), restored.address());
    }

    #[test]
    fn test_mnemonic_24_words_and_derive() {
        let phrase = generate_mnemonic();
        assert_eq!(phrase.split_whitespace().count(), 24);
        let kp1 = derive_keypair_from_seed(&phrase, 0).unwrap();
        let kp2 = derive_keypair_from_seed(&phrase, 0).unwrap();
        let kp_other = derive_keypair_from_seed(&phrase, 1).unwrap();
        assert_eq!(kp1.address(), kp2.address());
        assert_ne!(kp1.address(), kp_other.address());
    }

    #[test]
    fn test_address_hex_roundtrip() {
        let kp = KeyPair::generate();
        let hex_str = address_to_hex(&kp.address());
        assert_eq!(hex_str.len(), 66); // 0x + 64 hex chars
        let parsed = address_from_hex(&hex_str).unwrap();
        assert_eq!(kp.address(), parsed);
        assert!(address_from_hex("0x1234").is_err());
    }

    #[test]
    fn test_cross_language_genesis_seed_parity() {
        let mut seed = [0u8; 32];
        seed[31] = 1;
        let kp = KeyPair::from_secret_bytes(&seed);
        assert_eq!(
            hex::encode(kp.address()),
            "cf673f228e1ac5de621cc3b869d10ce3b0594950f6ea2bd8c85090df9100daf2"
        );
    }
}
