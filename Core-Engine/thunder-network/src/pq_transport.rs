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
use thunder_core::crypto::{self, KeyPair, PublicKey, Signature};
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
    #[error("AEAD decryption failed (tampered frame or wrong key)")]
    DecryptionFailed,
    #[error("nonce replay or out-of-order frame detected")]
    ReplayDetected,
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

/// Authenticated, encrypted P2P network frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedFrame {
    pub seq: u64,
    pub ciphertext: Vec<u8>,
}

/// Initiator state for a Hybrid X25519 + ML-KEM-768 handshake.
pub struct HandshakeInitiator {
    x25519_secret: EphemeralSecret,
    client_hello: ClientHello,
    mlkem_dk: ml_kem_768::DecapsKey,
}

impl HandshakeInitiator {
    /// Start a new authenticated hybrid PQ handshake using the local node's identity `KeyPair`.
    pub fn new(identity: &KeyPair) -> Result<Self, TransportError> {
        let x25519_secret = EphemeralSecret::random_from_rng(OsRng);
        let x25519_pk = X25519PublicKey::from(&x25519_secret).to_bytes();

        let (mlkem_ek, mlkem_dk) =
            ml_kem_768::KG::try_keygen().map_err(|e| TransportError::KemError(e.to_string()))?;
        let mlkem_ek_bytes = mlkem_ek.into_bytes().to_vec();

        let transcript = client_transcript(&x25519_pk, &mlkem_ek_bytes);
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
            &self.client_hello.x25519_pk,
            &self.client_hello.mlkem_ek,
            &server_hello.x25519_pk,
            &server_hello.mlkem_ct,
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
        client_hello: &ClientHello,
    ) -> Result<(ServerHello, SecureSession), TransportError> {
        let c_transcript = client_transcript(&client_hello.x25519_pk, &client_hello.mlkem_ek);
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
            &client_hello.x25519_pk,
            &client_hello.mlkem_ek,
            &server_x25519_pk,
            &mlkem_ct_bytes,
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
    tx_cipher: ChaCha20Poly1305,
    rx_cipher: ChaCha20Poly1305,
    tx_seq: u64,
    rx_seq_expected: u64,
    pub peer_identity_pk: PublicKey,
}

impl SecureSession {
    fn new(tx_key: [u8; 32], rx_key: [u8; 32], peer_identity_pk: PublicKey) -> Self {
        Self {
            tx_cipher: ChaCha20Poly1305::new(Key::from_slice(&tx_key)),
            rx_cipher: ChaCha20Poly1305::new(Key::from_slice(&rx_key)),
            tx_seq: 0,
            rx_seq_expected: 0,
            peer_identity_pk,
        }
    }

    /// Encrypt and authenticate a `NetworkMessage` into an `EncryptedFrame`.
    pub fn seal_message(&mut self, msg: &NetworkMessage) -> Result<EncryptedFrame, TransportError> {
        let plaintext = msg.to_bytes();
        let seq = self.tx_seq;
        self.tx_seq = self
            .tx_seq
            .checked_add(1)
            .ok_or(TransportError::EncryptionFailed)?;
        let nonce = seq_to_nonce(seq);
        let ciphertext = self
            .tx_cipher
            .encrypt(&nonce, plaintext.as_ref())
            .map_err(|_| TransportError::EncryptionFailed)?;
        Ok(EncryptedFrame { seq, ciphertext })
    }

    /// Decrypt and authenticate an `EncryptedFrame` back into a `NetworkMessage`.
    pub fn open_message(
        &mut self,
        frame: &EncryptedFrame,
    ) -> Result<NetworkMessage, TransportError> {
        if frame.seq != self.rx_seq_expected {
            return Err(TransportError::ReplayDetected);
        }
        let nonce = seq_to_nonce(frame.seq);
        let plaintext = self
            .rx_cipher
            .decrypt(&nonce, frame.ciphertext.as_ref())
            .map_err(|_| TransportError::DecryptionFailed)?;
        self.rx_seq_expected = self
            .rx_seq_expected
            .checked_add(1)
            .ok_or(TransportError::ReplayDetected)?;
        NetworkMessage::from_bytes(&plaintext)
            .map_err(|e| TransportError::Serialization(e.to_string()))
    }
}

fn seq_to_nonce(seq: u64) -> Nonce {
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[4..12].copy_from_slice(&seq.to_le_bytes());
    *Nonce::from_slice(&nonce_bytes)
}

fn client_transcript(x25519_pk: &[u8; 32], mlkem_ek: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64 + mlkem_ek.len());
    buf.extend_from_slice(b"thunder-pq-kem-v1-client");
    buf.extend_from_slice(x25519_pk);
    buf.extend_from_slice(mlkem_ek);
    buf
}

fn server_transcript(
    client_x25519_pk: &[u8; 32],
    client_mlkem_ek: &[u8],
    server_x25519_pk: &[u8; 32],
    server_mlkem_ct: &[u8],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(96 + client_mlkem_ek.len() + server_mlkem_ct.len());
    buf.extend_from_slice(b"thunder-pq-kem-v1-server");
    buf.extend_from_slice(client_x25519_pk);
    buf.extend_from_slice(client_mlkem_ek);
    buf.extend_from_slice(server_x25519_pk);
    buf.extend_from_slice(server_mlkem_ct);
    buf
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

    #[test]
    fn test_hybrid_kem_handshake_and_encrypted_exchange() {
        let client_id = KeyPair::generate();
        let server_id = KeyPair::generate();

        let initiator = HandshakeInitiator::new(&client_id).unwrap();
        let (server_hello, mut server_session) =
            HandshakeResponder::accept(&server_id, initiator.client_hello()).unwrap();
        let mut client_session = initiator.finish(&server_hello).unwrap();

        assert_eq!(client_session.peer_identity_pk, server_id.public_key());
        assert_eq!(server_session.peer_identity_pk, client_id.public_key());

        let msg = NetworkMessage::RequestBlock { height: 42 };
        let frame = client_session.seal_message(&msg).unwrap();
        let decrypted = server_session.open_message(&frame).unwrap();
        assert!(matches!(
            decrypted,
            NetworkMessage::RequestBlock { height: 42 }
        ));

        // Replay of the same frame must fail
        assert!(matches!(
            server_session.open_message(&frame),
            Err(TransportError::ReplayDetected)
        ));

        // Bidirectional check (server -> client)
        let pong = NetworkMessage::Pong;
        let reply_frame = server_session.seal_message(&pong).unwrap();
        let opened = client_session.open_message(&reply_frame).unwrap();
        assert!(matches!(opened, NetworkMessage::Pong));
    }

    #[test]
    fn test_tampered_ciphertext_rejected() {
        let client_id = KeyPair::generate();
        let server_id = KeyPair::generate();

        let initiator = HandshakeInitiator::new(&client_id).unwrap();
        let (server_hello, mut server_session) =
            HandshakeResponder::accept(&server_id, initiator.client_hello()).unwrap();
        let mut client_session = initiator.finish(&server_hello).unwrap();

        let mut frame = client_session.seal_message(&NetworkMessage::Ping).unwrap();
        frame.ciphertext[0] ^= 0xff;
        assert!(matches!(
            server_session.open_message(&frame),
            Err(TransportError::DecryptionFailed)
        ));
    }
}
