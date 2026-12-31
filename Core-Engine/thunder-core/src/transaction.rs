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
    /// Sender's hybrid public key, or empty once the chain knows it: the
    /// first executed transaction of an account records its key, so later
    /// ones may leave out these 1,952 bytes. Wallets include it while the
    /// account's nonce on chain is 0.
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

    /// Create a new **unsigned** delegation: `amount` staked through
    /// StakingPool (`pool`) on behalf of `validator`, which votes with it and
    /// shares its rewards. Unstake ends it.
    #[allow(clippy::too_many_arguments)]
    pub fn new_delegate(
        chain_id: u64,
        nonce: u64,
        from: Address,
        pool: Address,
        validator: Address,
        amount: u64,
        gas_limit: u64,
        gas_price: u64,
    ) -> Self {
        Self {
            data: validator.to_vec(),
            ..Self::new_stake(chain_id, nonce, from, pool, amount, 0, gas_limit, gas_price)
        }
    }

    /// Whether this is a delegation (a Stake naming a validator), and to whom.
    pub fn delegates_to(&self) -> Option<Address> {
        (self.kind == TransactionKind::Stake)
            .then(|| self.data.as_slice().try_into().ok())
            .flatten()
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

    /// Create a new **unsigned** partial unstake: `amount` of the sender's
    /// own stake, or of its delegation, starts unbonding and the rest stays
    /// staked. Needs `Feature::PartialUnstake`; before it, any Unstake takes
    /// everything.
    pub fn new_partial_unstake(
        chain_id: u64,
        nonce: u64,
        from: Address,
        to: Address,
        amount: u64,
        gas_limit: u64,
        gas_price: u64,
    ) -> Self {
        Self {
            data: [PARTIAL_UNSTAKE_TAG.as_slice(), &amount.to_le_bytes()].concat(),
            ..Self::new_unstake(chain_id, nonce, from, to, gas_limit, gas_price)
        }
    }

    /// How much a partial unstake takes; None for an Unstake that takes all,
    /// and for every other kind.
    pub fn unstake_amount(&self) -> Option<u64> {
        if self.kind != TransactionKind::Unstake {
            return None;
        }
        let amount = self.data.strip_prefix(PARTIAL_UNSTAKE_TAG.as_slice())?;
        Some(u64::from_le_bytes(amount.try_into().ok()?))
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

    /// SHA3-256 of the whole encoding, signature and key included: unlike
    /// `hash()`, two different bodies never share it. Events commit to
    /// their transactions with it, and nodes store transactions under it.
    pub fn encoding_hash(&self) -> Hash {
        crypto::hash_sha3_256(&bincode::serialize(self).expect("serialize tx"))
    }

    /// Leave the public key out, for a sender whose key the chain records
    /// already. The hash and signature stay the same.
    pub fn without_public_key(mut self) -> Self {
        self.public_key = Vec::new();
        self
    }

    /// Whether the transaction carries its sender's public key.
    pub fn carries_public_key(&self) -> bool {
        !self.public_key.is_empty()
    }

    /// Verify the signature with the attached public key only.
    pub fn verify_signature(&self) -> bool {
        self.verify_signature_with(None)
    }

    /// Verify the signature with the attached public key or, if it carries
    /// none, with `stored`: the key the chain recorded for the sender.
    pub fn verify_signature_with(&self, stored: Option<&PublicKey>) -> bool {
        // System transactions are unsigned.
        if self.kind.is_system() {
            return self.from == [0u8; 32] && self.signature.is_empty();
        }
        let key = if self.carries_public_key() {
            &self.public_key
        } else {
            match stored {
                Some(key) => key,
                None => return false,
            }
        };
        // Check that the from-address matches the public key.
        if self.from != crypto::address_from_public_key(key) {
            return false;
        }
        let hash = self.hash();
        crypto::verify_signature(key, &hash, &self.signature)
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
        let data = self.data.len() as u64;
        match self.kind {
            TransactionKind::Transfer | TransactionKind::Stake | TransactionKind::Unstake => 21_000,
            // Call data travels in every copy of the chain.
            TransactionKind::ContractCall => {
                21_000u64.saturating_add(data.saturating_mul(CALL_DATA_GAS_PER_BYTE))
            }
            // Code is kept in the state as well.
            TransactionKind::ContractDeploy => {
                53_000u64.saturating_add(data.saturating_mul(CODE_GAS_PER_BYTE))
            }
            TransactionKind::SystemReward | TransactionKind::StakeRelease => 0,
        }
    }

    /// Calls and deploys pay for their data by the byte. Other kinds carry
    /// none, beyond the few bytes a stake or unstake has always had (a lock
    /// duration, a function name): more would be stored for free.
    pub fn check_data(&self) -> Result<(), String> {
        let most = match self.kind {
            TransactionKind::ContractCall | TransactionKind::ContractDeploy => return Ok(()),
            TransactionKind::Stake | TransactionKind::Unstake => MAX_STAKE_DATA_BYTES,
            _ => 0,
        };
        if self.data.len() > most {
            return Err(format!(
                "a {:?} transaction carries at most {most} bytes of data",
                self.kind
            ));
        }
        Ok(())
    }

    /// Total fee the sender is willing to pay = gas_limit × gas_price.
    pub fn max_fee(&self) -> u64 {
        self.gas_limit.saturating_mul(self.gas_price)
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

/// Intrinsic gas per byte of call data, and per byte of deployed code.
pub const CALL_DATA_GAS_PER_BYTE: u64 = 16;
pub const CODE_GAS_PER_BYTE: u64 = 200;
/// Most data a stake or unstake may carry.
pub const MAX_STAKE_DATA_BYTES: usize = 32;
/// A partial unstake's data: this, then the amount as a u64, little-endian.
pub const PARTIAL_UNSTAKE_TAG: &[u8; 8] = b"withdraw";

/// A transaction whose signature has been checked. Only `check` makes one,
/// so code holding it can skip the check (and do it before taking a lock).
#[derive(Debug, Clone)]
pub struct VerifiedTransaction(Transaction);

impl VerifiedTransaction {
    /// Check the signature, with the sender's recorded key `stored` if the
    /// transaction carries none: `None` if it is not valid.
    pub fn check(tx: Transaction, stored: Option<&PublicKey>) -> Option<Self> {
        tx.verify_signature_with(stored).then_some(Self(tx))
    }

    /// `check` for many at once, on all cores.
    pub fn check_all(txs: Vec<Transaction>, stored: &[Option<PublicKey>]) -> Vec<Option<Self>> {
        let valid = verify_signatures(&txs, &vec![false; txs.len()], stored);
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
/// `known_valid[i]` marks ones already checked, which are not checked again;
/// `stored[i]` is the recorded key of the sender, for one that carries none.
/// The answer depends only on these, never on how the work was split.
pub fn verify_signatures(
    txs: &[Transaction],
    known_valid: &[bool],
    stored: &[Option<PublicKey>],
) -> Vec<bool> {
    assert_eq!(txs.len(), known_valid.len());
    assert_eq!(txs.len(), stored.len());
    let check = |((tx, known), stored): ((&Transaction, &bool), &Option<PublicKey>)| {
        *known || tx.verify_signature_with(stored.as_ref())
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let pending = known_valid.iter().filter(|known| !**known).count();
    if pending < PARALLEL_FROM || threads == 1 {
        return txs.iter().zip(known_valid).zip(stored).map(check).collect();
    }
    let chunk = txs.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let workers: Vec<_> = txs
            .chunks(chunk)
            .zip(known_valid.chunks(chunk))
            .zip(stored.chunks(chunk))
            .map(|((part, known), stored)| {
                scope.spawn(move || {
                    part.iter()
                        .zip(known)
                        .zip(stored)
                        .map(check)
                        .collect::<Vec<bool>>()
                })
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
    fn test_forged_copies_share_the_hash_but_fail_the_check() {
        let kp = KeyPair::generate();
        let tx = signed(&kp, 0);
        let mut forged = tx.clone();
        let last = forged.signature.len() - 1;
        forged.signature[last] ^= 1;
        // Same transaction hash: whoever trusts a checked one must compare
        // the signature bytes too.
        assert_eq!(forged.hash(), tx.hash());
        assert_ne!(forged, tx);
        assert!(VerifiedTransaction::check(forged, None).is_none());
        assert!(VerifiedTransaction::check(tx, None).is_some());
    }

    #[test]
    fn test_a_transaction_without_its_key_needs_the_recorded_one() {
        let kp = KeyPair::generate();
        let tx = signed(&kp, 1);
        let short = tx.clone().without_public_key();
        assert_eq!(short.hash(), tx.hash());
        assert!(!short.carries_public_key());
        let saved =
            bincode::serialized_size(&tx).unwrap() - bincode::serialized_size(&short).unwrap();
        assert_eq!(saved as usize, crypto::HYBRID_PUBLIC_KEY_LEN);

        // Nothing to check it with: invalid.
        assert!(!short.verify_signature());
        assert!(!short.verify_signature_with(None));
        assert!(short.verify_signature_with(Some(&kp.public_key())));
        // Someone else's key fails, even with a valid signature by them.
        let other = KeyPair::generate();
        let mut theirs = tx.clone().without_public_key();
        theirs.signature = other.sign(&theirs.hash());
        assert!(!theirs.verify_signature_with(Some(&other.public_key())));
        // A carried key is always the one used.
        let mut wrong = tx.clone();
        wrong.public_key = other.public_key();
        assert!(!wrong.verify_signature_with(Some(&kp.public_key())));
    }

    #[test]
    fn test_parallel_signature_checks_match_one_by_one() {
        let kp = KeyPair::generate();
        let mut txs: Vec<Transaction> = (0..40).map(|n| signed(&kp, n)).collect();
        for i in [2, 16, 38] {
            txs[i].signature[0] ^= 1;
        }
        // Every other one leaves its key out; only some of those have a
        // recorded key to be checked with.
        let mut stored = vec![None; txs.len()];
        for i in (1..txs.len()).step_by(2) {
            txs[i] = txs[i].clone().without_public_key();
            if i % 4 == 1 {
                stored[i] = Some(kp.public_key());
            }
        }
        let none = vec![false; txs.len()];
        let one_by_one: Vec<bool> = txs
            .iter()
            .zip(&stored)
            .map(|(tx, key)| tx.verify_signature_with(key.as_ref()))
            .collect();
        assert_eq!(verify_signatures(&txs, &none, &stored), one_by_one);
        // 3 forged, 10 without any key to check them with.
        assert_eq!(one_by_one.iter().filter(|ok| !**ok).count(), 13);
        // Ones marked as known are trusted, even a forged one.
        let mut known = none;
        known[16] = true;
        assert!(verify_signatures(&txs, &known, &stored)[16]);
        assert!(
            !verify_signatures(&txs[..5], &[false; 5], &stored[..5])[2],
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
