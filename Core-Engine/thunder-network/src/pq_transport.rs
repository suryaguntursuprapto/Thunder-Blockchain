// ---------------------------------------------------------------------------
//  Thunder Blockchain — Hybrid Post-Quantum P2P Transport Security
// ---------------------------------------------------------------------------
//  Provides a quantum-resistant authenticated key exchange and encrypted
//  transport channel combining:
//    - X25519 (classical ECDH) + ML-KEM-768 (FIPS 203 post-quantum KEM)
//    - Hybrid Ed25519 + ML-DSA-65 (FIPS 204) peer identity authentication
//    - HKDF-SHA512 key schedule + ChaCha20-Poly1305 (256-bit AEAD)
// ---------------------------------------------------------------------------

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use fips203::ml_kem_768;
use fips203::traits::{Decaps, Encaps, KeyGen as KemKeyGen, SerDes as KemSerDes};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::Sha512;
use thiserror::Error;
use thunder_core::crypto::{self, Hash, KeyPair, PublicKey, Signature};
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};

use crate::protocol::NetworkMessage;

/// Errors raised by the Hybrid KEM transport layer.
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("key generation or encapsulation failed: {0}")]
    KemError(String),
    #[error("invalid peer signature during handshake")]
    InvalidHandshakeSignature,
    #[error("malformed handshake payload: {0}")]
    MalformedPayload(String),
    #[error("AEAD encryption failed")]
    EncryptionFailed,
    #[error("AEAD decryption failed (tampered, replayed or reordered frame)")]
    DecryptionFailed,
    #[error("serialization error: {0}")]
    Serialization(String),
}

/// Initial handshake message sent by the dialing peer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientHello {
    pub x25519_pk: [u8; 32],
    pub mlkem_ek: Vec<u8>,
    pub identity_pk: PublicKey,
    pub signature: Signature,
}

/// Response handshake message sent by the listening peer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerHello {
    pub x25519_pk: [u8; 32],
    pub mlkem_ct: Vec<u8>,
    pub identity_pk: PublicKey,
    pub signature: Signature,
}

/// Initiator state for a Hybrid X25519 + ML-KEM-768 handshake.
pub struct HandshakeInitiator {
    x25519_secret: EphemeralSecret,
    client_hello: ClientHello,
    network_id: Hash,
    mlkem_dk: ml_kem_768::DecapsKey,
}

impl HandshakeInitiator {
    /// Start a new authenticated hybrid PQ handshake using the local node's identity `KeyPair`.
    /// `network_id` is the genesis block hash; peers of other networks are refused.
    pub fn new(identity: &KeyPair, network_id: Hash) -> Result<Self, TransportError> {
        let x25519_secret = EphemeralSecret::random_from_rng(OsRng);
        let x25519_pk = X25519PublicKey::from(&x25519_secret).to_bytes();

        let (mlkem_ek, mlkem_dk) =
            ml_kem_768::KG::try_keygen().map_err(|e| TransportError::KemError(e.to_string()))?;
        let mlkem_ek_bytes = mlkem_ek.into_bytes().to_vec();

        let transcript = client_transcript(&network_id, &x25519_pk, &mlkem_ek_bytes);
        let signature = identity.sign(&transcript);

        let client_hello = ClientHello {
            x25519_pk,
            mlkem_ek: mlkem_ek_bytes,
            identity_pk: identity.public_key(),
            signature,
        };

        Ok(Self {
            x25519_secret,
            client_hello,
            network_id,
            mlkem_dk,
        })
    }

    /// Borrow the `ClientHello` message to send over the wire.
    pub fn client_hello(&self) -> &ClientHello {
        &self.client_hello
    }

    /// Complete the handshake upon receiving the peer's `ServerHello`.
    pub fn finish(self, server_hello: &ServerHello) -> Result<SecureSession, TransportError> {
        let server_transcript = server_transcript(
            &self.network_id,
            &self.client_hello,
            &server_hello.x25519_pk,
            &server_hello.mlkem_ct,
            &server_hello.identity_pk,
        );
        if !crypto::verify_signature(
            &server_hello.identity_pk,
            &server_transcript,
            &server_hello.signature,
        ) {
            return Err(TransportError::InvalidHandshakeSignature);
        }

        let peer_x25519 = X25519PublicKey::from(server_hello.x25519_pk);
        let x25519_ss = self.x25519_secret.diffie_hellman(&peer_x25519);

        let ct_arr: [u8; ml_kem_768::CT_LEN] =
            server_hello.mlkem_ct.as_slice().try_into().map_err(|_| {
                TransportError::MalformedPayload("invalid ML-KEM-768 ciphertext length".into())
            })?;
        let mlkem_ct = ml_kem_768::CipherText::try_from_bytes(ct_arr)
            .map_err(|e| TransportError::MalformedPayload(e.to_string()))?;
        let mlkem_ss = self
            .mlkem_dk
            .try_decaps(&mlkem_ct)
            .map_err(|e| TransportError::KemError(e.to_string()))?;

        let (c2s_key, s2c_key) = derive_session_keys(
            x25519_ss.as_bytes(),
            &mlkem_ss.into_bytes(),
            &server_transcript,
        );

        Ok(SecureSession::new(
            c2s_key,
            s2c_key,
            server_hello.identity_pk.clone(),
        ))
    }
}

/// Responder handler for a Hybrid X25519 + ML-KEM-768 handshake.
pub struct HandshakeResponder;

impl HandshakeResponder {
    /// Verify `ClientHello`, encapsulate a hybrid shared secret, and establish a `SecureSession`.
    pub fn accept(
        identity: &KeyPair,
        network_id: &Hash,
        client_hello: &ClientHello,
    ) -> Result<(ServerHello, SecureSession), TransportError> {
        let c_transcript =
            client_transcript(network_id, &client_hello.x25519_pk, &client_hello.mlkem_ek);
        if !crypto::verify_signature(
            &client_hello.identity_pk,
            &c_transcript,
            &client_hello.signature,
        ) {
            return Err(TransportError::InvalidHandshakeSignature);
        }

        let ek_arr: [u8; ml_kem_768::EK_LEN] =
            client_hello.mlkem_ek.as_slice().try_into().map_err(|_| {
                TransportError::MalformedPayload("invalid ML-KEM-768 encaps key length".into())
            })?;
        let ek = ml_kem_768::EncapsKey::try_from_bytes(ek_arr)
            .map_err(|e| TransportError::MalformedPayload(e.to_string()))?;

        let (mlkem_ss, mlkem_ct) = ek
            .try_encaps()
            .map_err(|e| TransportError::KemError(e.to_string()))?;
        let mlkem_ct_bytes = mlkem_ct.into_bytes().to_vec();

        let x25519_secret = EphemeralSecret::random_from_rng(OsRng);
        let server_x25519_pk = X25519PublicKey::from(&x25519_secret).to_bytes();
        let peer_x25519 = X25519PublicKey::from(client_hello.x25519_pk);
        let x25519_ss = x25519_secret.diffie_hellman(&peer_x25519);

        let s_transcript = server_transcript(
            network_id,
            client_hello,
            &server_x25519_pk,
            &mlkem_ct_bytes,
            &identity.public_key(),
        );
        let signature = identity.sign(&s_transcript);

        let server_hello = ServerHello {
            x25519_pk: server_x25519_pk,
            mlkem_ct: mlkem_ct_bytes,
            identity_pk: identity.public_key(),
            signature,
        };

        let (c2s_key, s2c_key) =
            derive_session_keys(x25519_ss.as_bytes(), &mlkem_ss.into_bytes(), &s_transcript);

        // Responder transmits on s2c and receives on c2s.
        let session = SecureSession::new(s2c_key, c2s_key, client_hello.identity_pk.clone());
        Ok((server_hello, session))
    }
}

/// An established encrypted P2P session backed by ChaCha20-Poly1305 (256-bit).
pub struct SecureSession {
    sealer: FrameSealer,
    opener: FrameOpener,
    pub peer_identity_pk: PublicKey,
}

/// Encrypting half of a session.
pub struct FrameSealer {
    cipher: ChaCha20Poly1305,
    seq: u64,
}

/// Decrypting half of a session.
pub struct FrameOpener {
    cipher: ChaCha20Poly1305,
    seq: u64,
}

impl SecureSession {
    fn new(tx_key: [u8; 32], rx_key: [u8; 32], peer_identity_pk: PublicKey) -> Self {
        Self {
            sealer: FrameSealer {
                cipher: ChaCha20Poly1305::new(Key::from_slice(&tx_key)),
                seq: 0,
            },
            opener: FrameOpener {
                cipher: ChaCha20Poly1305::new(Key::from_slice(&rx_key)),
                seq: 0,
            },
            peer_identity_pk,
        }
    }

    /// Separate the directions, so both can be used at the same time.
    pub fn split(self) -> (FrameSealer, FrameOpener) {
        (self.sealer, self.opener)
    }
}

impl FrameSealer {
    /// Encrypt and authenticate a message.
    pub fn seal(&mut self, msg: &NetworkMessage) -> Result<Vec<u8>, TransportError> {
        let nonce = seq_to_nonce(self.seq);
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or(TransportError::EncryptionFailed)?;
        self.cipher
            .encrypt(&nonce, msg.to_bytes().as_ref())
            .map_err(|_| TransportError::EncryptionFailed)
    }
}

impl FrameOpener {
    /// Decrypt the next message. Frames are numbered implicitly, so replayed,
    /// dropped or reordered frames fail to decrypt.
    pub fn open(&mut self, frame: &[u8]) -> Result<NetworkMessage, TransportError> {
        let plaintext = self
            .cipher
            .decrypt(&seq_to_nonce(self.seq), frame)
            .map_err(|_| TransportError::DecryptionFailed)?;
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or(TransportError::DecryptionFailed)?;
        NetworkMessage::from_bytes(&plaintext)
            .map_err(|e| TransportError::Serialization(e.to_string()))
    }
}

fn seq_to_nonce(seq: u64) -> Nonce {
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[4..12].copy_from_slice(&seq.to_le_bytes());
    *Nonce::from_slice(&nonce_bytes)
}

fn client_transcript(network_id: &Hash, x25519_pk: &[u8; 32], mlkem_ek: &[u8]) -> Vec<u8> {
    [
        b"thunder-pq-kem-v2-client".as_slice(),
        network_id,
        x25519_pk,
        mlkem_ek,
    ]
    .concat()
}

/// Covers both identities. Otherwise an attacker could put its own identity on
/// someone else's hello, and the two ends would disagree on who is talking.
fn server_transcript(
    network_id: &Hash,
    client_hello: &ClientHello,
    server_x25519_pk: &[u8; 32],
    server_mlkem_ct: &[u8],
    server_identity: &PublicKey,
) -> Vec<u8> {
    [
        b"thunder-pq-kem-v2-server".as_slice(),
        network_id,
        &client_hello.x25519_pk,
        &client_hello.mlkem_ek,
        &client_hello.identity_pk,
        server_x25519_pk,
        server_mlkem_ct,
        server_identity,
    ]
    .concat()
}

fn derive_session_keys(
    x25519_ss: &[u8],
    mlkem_ss: &[u8],
    transcript: &[u8],
) -> ([u8; 32], [u8; 32]) {
    let mut ikm = Vec::with_capacity(x25519_ss.len() + mlkem_ss.len());
    ikm.extend_from_slice(x25519_ss);
    ikm.extend_from_slice(mlkem_ss);

    let salt = crypto::hash_sha3_256(transcript);
    let hk = Hkdf::<Sha512>::new(Some(&salt), &ikm);

    let mut c2s = [0u8; 32];
    let mut s2c = [0u8; 32];
    hk.expand(b"thunder-pq-c2s-chacha20poly1305", &mut c2s)
        .expect("32-byte HKDF expansion cannot fail");
    hk.expand(b"thunder-pq-s2c-chacha20poly1305", &mut s2c)
        .expect("32-byte HKDF expansion cannot fail");
    (c2s, s2c)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET: Hash = [1; 32];

    #[test]
    fn test_hybrid_kem_handshake_and_encrypted_exchange() {
        let client_id = KeyPair::generate();
        let server_id = KeyPair::generate();

        let initiator = HandshakeInitiator::new(&client_id, NET).unwrap();
        let (server_hello, mut server_session) =
            HandshakeResponder::accept(&server_id, &NET, initiator.client_hello()).unwrap();
        let mut client_session = initiator.finish(&server_hello).unwrap();

        assert_eq!(client_session.peer_identity_pk, server_id.public_key());
        assert_eq!(server_session.peer_identity_pk, client_id.public_key());

        let msg = NetworkMessage::GetBlock { height: 42 };
        let frame = client_session.sealer.seal(&msg).unwrap();
        let decrypted = server_session.opener.open(&frame).unwrap();
        assert!(matches!(decrypted, NetworkMessage::GetBlock { height: 42 }));

        // Replay of the same frame must fail
        assert!(matches!(
            server_session.opener.open(&frame),
            Err(TransportError::DecryptionFailed)
        ));

        // Bidirectional check (server -> client)
        let pong = NetworkMessage::Block(None);
        let reply_frame = server_session.sealer.seal(&pong).unwrap();
        let opened = client_session.opener.open(&reply_frame).unwrap();
        assert!(matches!(opened, NetworkMessage::Block(None)));
    }

    #[test]
    fn test_tampered_ciphertext_rejected() {
        let client_id = KeyPair::generate();
        let server_id = KeyPair::generate();

        let initiator = HandshakeInitiator::new(&client_id, NET).unwrap();
        let (server_hello, mut server_session) =
            HandshakeResponder::accept(&server_id, &NET, initiator.client_hello()).unwrap();
        let mut client_session = initiator.finish(&server_hello).unwrap();

        let mut frame = client_session
            .sealer
            .seal(&NetworkMessage::Block(None))
            .unwrap();
        frame[0] ^= 0xff;
        assert!(matches!(
            server_session.opener.open(&frame),
            Err(TransportError::DecryptionFailed)
        ));
    }

    #[test]
    fn test_other_networks_and_swapped_identities_are_refused() {
        let (client, server, attacker) = (
            KeyPair::generate(),
            KeyPair::generate(),
            KeyPair::generate(),
        );
        let initiator = HandshakeInitiator::new(&client, NET).unwrap();
        assert!(matches!(
            HandshakeResponder::accept(&server, &[2; 32], initiator.client_hello()),
            Err(TransportError::InvalidHandshakeSignature)
        ));

        // The attacker presents the client's keys under its own identity.
        let mut hello = initiator.client_hello().clone();
        hello.identity_pk = attacker.public_key();
        hello.signature =
            attacker.sign(&client_transcript(&NET, &hello.x25519_pk, &hello.mlkem_ek));
        let (reply, _) = HandshakeResponder::accept(&server, &NET, &hello).unwrap();
        assert!(matches!(
            initiator.finish(&reply),
            Err(TransportError::InvalidHandshakeSignature)
        ));
    }
}
