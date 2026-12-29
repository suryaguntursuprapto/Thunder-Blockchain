// ---------------------------------------------------------------------------
//  Thunder Blockchain — Transaction
// ---------------------------------------------------------------------------
//  Defines the `Transaction` type and its variants (Transfer, ContractDeploy,
//  ContractCall).  Every transaction is signed by the sender and carries
//  a nonce to prevent replay attacks.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use crate::crypto::{self, Address, Hash, PublicKey, Signature};

// ── Transaction Kind ───────────────────────────────────────────────────────

/// The purpose of a transaction.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TransactionKind {
    /// Plain coin transfer.
    Transfer,
    /// Call an existing smart contract function.
    ContractCall,
    /// Deploy a new smart contract (data = bytecode).
    ContractDeploy,
    /// Stake coins to become a validator.
    Stake,
    /// Unstake coins (withdraw from validator set).
    Unstake,
    /// System-generated block reward transaction.
    SystemReward,
    /// Unbonded stake paid back to its owner by the chain.
    StakeRelease,
}

impl TransactionKind {
    /// Made by the chain itself: unsigned, never submitted or executed.
    pub fn is_system(self) -> bool {
        matches!(self, Self::SystemReward | Self::StakeRelease)
    }
}

// ── Transaction ────────────────────────────────────────────────────────────

/// A single transaction on the Thunder Blockchain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transaction {
    /// Chain ID for replay protection (e.g., 1 = Mainnet, 2 = Testnet)
    pub chain_id: u64,
    /// Sender nonce (monotonically increasing per account).
    pub nonce: u64,
    /// Sender address.
    pub from: Address,
    /// Recipient address (zero-address for contract deployment).
    pub to: Address,
    /// Amount of coins to transfer.
    pub value: u64,
    /// Arbitrary payload (bytecode for deploys, call-data for calls).
    pub data: Vec<u8>,
    /// Maximum gas units the sender is willing to pay.
    pub gas_limit: u64,
    /// Price per gas unit (in smallest coin denomination).
    pub gas_price: u64,
    /// Transaction variant.
    pub kind: TransactionKind,
    /// Hybrid Ed25519 + ML-DSA-65 signature over the transaction hash.
    pub signature: Signature,
    /// Sender's hybrid public key (needed for signature verification).
    pub public_key: PublicKey,
}

impl Transaction {
    // ── Construction helpers ────────────────────────────────────────────

    /// Create a new **unsigned** transfer transaction.
    pub fn new_transfer(
        chain_id: u64,
        nonce: u64,
        from: Address,
        to: Address,
        value: u64,
        gas_limit: u64,
        gas_price: u64,
    ) -> Self {
        Self {
            chain_id,
            nonce,
            from,
            to,
            value,
            data: Vec::new(),
            gas_limit,
            gas_price,
            kind: TransactionKind::Transfer,
            signature: Vec::new(),
            public_key: Vec::new(),
        }
    }

    /// Create a new **unsigned** contract-deploy transaction.
    pub fn new_deploy(
        chain_id: u64,
        nonce: u64,
        from: Address,
        bytecode: Vec<u8>,
        gas_limit: u64,
        gas_price: u64,
    ) -> Self {
        Self {
            chain_id,
            nonce,
            from,
            to: [0u8; 32], // zero-address → deploy
            value: 0,
            data: bytecode,
            gas_limit,
            gas_price,
            kind: TransactionKind::ContractDeploy,
            signature: Vec::new(),
            public_key: Vec::new(),
        }
    }

    /// Create a new **unsigned** contract-call transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn new_call(
        chain_id: u64,
        nonce: u64,
        from: Address,
        to: Address,
        value: u64,
        call_data: Vec<u8>,
        gas_limit: u64,
        gas_price: u64,
    ) -> Self {
        Self {
            chain_id,
            nonce,
            from,
            to,
            value,
            data: call_data,
            gas_limit,
            gas_price,
            kind: TransactionKind::ContractCall,
            signature: Vec::new(),
            public_key: Vec::new(),
        }
    }

    /// Create a new **unsigned** stake transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn new_stake(
        chain_id: u64,
        nonce: u64,
        from: Address,
        to: Address,
        amount: u64,
        duration_days: u32,
        gas_limit: u64,
        gas_price: u64,
    ) -> Self {
        Self {
            chain_id,
            nonce,
            from,
            to,
            value: amount,
            data: duration_days.to_le_bytes().to_vec(),
            gas_limit,
            gas_price,
            kind: TransactionKind::Stake,
            signature: Vec::new(),
            public_key: Vec::new(),
        }
    }

    /// Create a new **unsigned** unstake transaction.
    pub fn new_unstake(
        chain_id: u64,
        nonce: u64,
        from: Address,
        to: Address,
        gas_limit: u64,
        gas_price: u64,
    ) -> Self {
        Self {
            chain_id,
            nonce,
            from,
            to,
            value: 0,
            data: b"withdraw_all".to_vec(),
            gas_limit,
            gas_price,
            kind: TransactionKind::Unstake,
            signature: Vec::new(),
            public_key: Vec::new(),
        }
    }

    /// Record of unbonded stake the chain pays back to `to`. `nonce` is the
    /// block height, so every release has its own hash.
    pub fn new_stake_release(chain_id: u64, nonce: u64, to: Address, amount: u64) -> Self {
        Self {
            kind: TransactionKind::StakeRelease,
            ..Self::new_system_reward(chain_id, nonce, to, amount)
        }
    }

    /// Create a new **unsigned** system reward transaction.
    pub fn new_system_reward(chain_id: u64, nonce: u64, to: Address, amount: u64) -> Self {
        Self {
            chain_id,
            nonce,
            from: [0u8; 32], // System address
            to,
            value: amount,
            data: Vec::new(),
            gas_limit: 0,
            gas_price: 0,
            kind: TransactionKind::SystemReward,
            signature: Vec::new(),
            public_key: Vec::new(),
        }
    }

    // ── Hashing & Signing ──────────────────────────────────────────────

    /// Compute the bytes that are signed (everything except signature).
    pub fn signable_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&self.chain_id.to_le_bytes());
        buf.extend_from_slice(&self.nonce.to_le_bytes());
        buf.extend_from_slice(&self.from);
        buf.extend_from_slice(&self.to);
        buf.extend_from_slice(&self.value.to_le_bytes());
        buf.extend_from_slice(&self.data);
        buf.extend_from_slice(&self.gas_limit.to_le_bytes());
        buf.extend_from_slice(&self.gas_price.to_le_bytes());
        buf.extend_from_slice(&self.kind_id().to_le_bytes());
        buf
    }

    /// Compute the transaction hash (SHA3-256 of the signable bytes).
    pub fn hash(&self) -> Hash {
        crypto::hash_sha3_256(&self.signable_bytes())
    }

    /// Sign the transaction in-place with the given key pair.
    pub fn sign(&mut self, key_pair: &crypto::KeyPair) {
        self.public_key = key_pair.public_key();
        self.from = key_pair.address();
        let hash = self.hash();
        self.signature = key_pair.sign(&hash);
    }

    /// Verify the attached signature.
    pub fn verify_signature(&self) -> bool {
        // System transactions are unsigned.
        if self.kind.is_system() {
            return self.from == [0u8; 32] && self.signature.is_empty();
        }

        // Check that the from-address matches the public key.
        if self.from != crypto::address_from_public_key(&self.public_key) {
            return false;
        }
        let hash = self.hash();
        crypto::verify_signature(&self.public_key, &hash, &self.signature)
    }

    /// Names this exact signed transaction. Unlike `hash`, it covers the
    /// public key and the signature, so a copy with a forged signature has
    /// another digest: what a cache of checked signatures must be keyed by.
    pub fn signed_digest(&self) -> Hash {
        let mut bytes = self.hash().to_vec();
        bytes.extend_from_slice(&(self.public_key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&self.public_key);
        bytes.extend_from_slice(&self.signature);
        crypto::hash_sha3_256(&bytes)
    }

    // ── Helpers ────────────────────────────────────────────────────────

    /// Numeric id for the transaction kind (used in serialisation).
    fn kind_id(&self) -> u8 {
        match self.kind {
            TransactionKind::Transfer => 0,
            TransactionKind::ContractDeploy => 1,
            TransactionKind::ContractCall => 2,
            TransactionKind::Stake => 3,
            TransactionKind::Unstake => 4,
            TransactionKind::SystemReward => 5,
            TransactionKind::StakeRelease => 6,
        }
    }

    /// Gas charged before any execution (signature checks, storage of the
    /// payload). A transaction whose gas_limit is below this is invalid.
    pub fn intrinsic_gas(&self) -> u64 {
        match self.kind {
            TransactionKind::Transfer
            | TransactionKind::ContractCall
            | TransactionKind::Stake
            | TransactionKind::Unstake => 21_000,
            TransactionKind::ContractDeploy => {
                53_000u64.saturating_add((self.data.len() as u64).saturating_mul(200))
            }
            TransactionKind::SystemReward | TransactionKind::StakeRelease => 0,
        }
    }

    /// Total fee the sender is willing to pay = gas_limit × gas_price.
    pub fn max_fee(&self) -> u64 {
        self.gas_limit.saturating_mul(self.gas_price)
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

/// A transaction whose signature has been checked. Only `check` makes one,
/// so code holding it can skip the check (and do it before taking a lock).
#[derive(Debug, Clone)]
pub struct VerifiedTransaction(Transaction);

impl VerifiedTransaction {
    /// Check the signature: `None` if it is not valid.
    pub fn check(tx: Transaction) -> Option<Self> {
        tx.verify_signature().then_some(Self(tx))
    }

    /// `check` for many at once, on all cores.
    pub fn check_all(txs: Vec<Transaction>) -> Vec<Option<Self>> {
        let valid = verify_signatures(&txs, &vec![false; txs.len()]);
        txs.into_iter()
            .zip(valid)
            .map(|(tx, ok)| ok.then_some(Self(tx)))
            .collect()
    }

    pub fn transaction(&self) -> &Transaction {
        &self.0
    }

    pub fn into_inner(self) -> Transaction {
        self.0
    }
}

/// Below this many signatures, checking them on one thread is faster than
/// starting others.
const PARALLEL_FROM: usize = 16;

/// Whether each of `txs` has a valid signature, checked on all cores.
/// `known_valid[i]` marks ones already checked, which are not checked again.
/// The answer depends only on the transactions, never on how the work was
/// split.
pub fn verify_signatures(txs: &[Transaction], known_valid: &[bool]) -> Vec<bool> {
    assert_eq!(txs.len(), known_valid.len());
    let check = |(tx, known): (&Transaction, &bool)| *known || tx.verify_signature();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let pending = known_valid.iter().filter(|known| !**known).count();
    if pending < PARALLEL_FROM || threads == 1 {
        return txs.iter().zip(known_valid).map(check).collect();
    }
    let chunk = txs.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let workers: Vec<_> = txs
            .chunks(chunk)
            .zip(known_valid.chunks(chunk))
            .map(|(part, known)| {
                scope.spawn(move || part.iter().zip(known).map(check).collect::<Vec<bool>>())
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("signature check panicked"))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::KeyPair;

    fn signed(kp: &KeyPair, nonce: u64) -> Transaction {
        let mut tx = Transaction::new_transfer(1, nonce, kp.address(), [9; 32], 1, 21_000, 1);
        tx.sign(kp);
        tx
    }

    #[test]
    fn test_signed_digest_tells_forged_copies_apart() {
        let kp = KeyPair::generate();
        let tx = signed(&kp, 0);
        let mut forged = tx.clone();
        let last = forged.signature.len() - 1;
        forged.signature[last] ^= 1;
        // Same transaction hash, so a cache keyed by it would be fooled.
        assert_eq!(forged.hash(), tx.hash());
        assert_ne!(forged.signed_digest(), tx.signed_digest());
        assert!(VerifiedTransaction::check(forged).is_none());
        assert!(VerifiedTransaction::check(tx).is_some());
    }

    #[test]
    fn test_parallel_signature_checks_match_one_by_one() {
        let kp = KeyPair::generate();
        let mut txs: Vec<Transaction> = (0..40).map(|n| signed(&kp, n)).collect();
        for i in [3, 17, 39] {
            txs[i].signature[0] ^= 1;
        }
        let none = vec![false; txs.len()];
        let one_by_one: Vec<bool> = txs.iter().map(Transaction::verify_signature).collect();
        assert_eq!(verify_signatures(&txs, &none), one_by_one);
        assert_eq!(one_by_one.iter().filter(|ok| !**ok).count(), 3);
        // Ones marked as known are trusted, even a forged one.
        let mut known = none;
        known[17] = true;
        assert!(verify_signatures(&txs, &known)[17]);
        assert!(
            !verify_signatures(&txs[..5], &[false; 5])[3],
            "small batches too"
        );
    }

    /// The SDK hard-codes both numberings; changing either breaks clients.
    #[test]
    fn test_kind_encodings_are_stable() {
        let dummy = Transaction::new_transfer(1, 0, [0; 32], [0; 32], 0, 0, 0);
        for (kind, bincode_index, signing_id) in [
            (TransactionKind::Transfer, 0u32, 0u8),
            (TransactionKind::ContractCall, 1, 2),
            (TransactionKind::ContractDeploy, 2, 1),
            (TransactionKind::Stake, 3, 3),
            (TransactionKind::Unstake, 4, 4),
        ] {
            assert_eq!(
                bincode::serialize(&kind).unwrap(),
                bincode_index.to_le_bytes()
            );
            let tx = Transaction {
                kind,
                ..dummy.clone()
            };
            assert_eq!(tx.kind_id(), signing_id);
        }
    }

    #[test]
    fn test_transfer_sign_verify() {
        let sender = KeyPair::generate();
        let recipient = KeyPair::generate();
        let mut tx =
            Transaction::new_transfer(1, 0, sender.address(), recipient.address(), 1000, 21000, 1);
        tx.sign(&sender);
        assert!(tx.verify_signature());
    }

    #[test]
    fn test_tampered_tx_fails_verification() {
        let sender = KeyPair::generate();
        let recipient = KeyPair::generate();
        let mut tx =
            Transaction::new_transfer(1, 0, sender.address(), recipient.address(), 1000, 21000, 1);
        tx.sign(&sender);

        // Tamper with the value after signing
        tx.value = 9999;
        assert!(!tx.verify_signature());
    }

    #[test]
    fn test_deploy_tx() {
        let sender = KeyPair::generate();
        let bytecode = vec![0x01, 0x02, 0x03, 0x04];
        let mut tx = Transaction::new_deploy(1, 0, sender.address(), bytecode.clone(), 100_000, 1);
        tx.sign(&sender);
        assert!(tx.verify_signature());
        assert_eq!(tx.kind, TransactionKind::ContractDeploy);
        assert_eq!(tx.data, bytecode);
    }

    #[test]
    fn test_hash_deterministic() {
        let sender = KeyPair::generate();
        let recipient = KeyPair::generate();
        let tx =
            Transaction::new_transfer(1, 0, sender.address(), recipient.address(), 100, 21000, 1);
        assert_eq!(tx.hash(), tx.hash());
    }
}
