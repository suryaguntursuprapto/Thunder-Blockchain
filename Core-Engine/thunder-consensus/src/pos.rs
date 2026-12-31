// ---------------------------------------------------------------------------
//  Thunder Blockchain — Proof of Stake
// ---------------------------------------------------------------------------
//  Manages the validator set: registration, stake-weighted selection,
//  slashing, and reward distribution.
// ---------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use thunder_core::crypto::{self, Address, Hash, PublicKey};

use crate::types::Validator;

// ── Validator Set ──────────────────────────────────────────────────────────

/// Manages the active set of validators and the staking ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidatorSet {
    /// All registered validators, keyed by address.
    validators: BTreeMap<Address, Validator>,
    /// Minimum stake required to become a validator.
    pub min_stake: u64,
    /// Total staked coins across all validators.
    total_stake: u64,
}

impl ValidatorSet {
    /// Create a new, empty validator set with the given minimum stake.
    pub fn new(min_stake: u64) -> Self {
        Self {
            validators: BTreeMap::new(),
            min_stake,
            total_stake: 0,
        }
    }

    // ── Registration ───────────────────────────────────────────────────

    /// Register a new validator.  Fails if the stake is below the minimum.
    pub fn register(
        &mut self,
        address: Address,
        public_key: PublicKey,
        stake: u64,
        pool_duration: u32,
    ) -> Result<(), StakeError> {
        if stake < self.min_stake {
            return Err(StakeError::BelowMinimumStake {
                minimum: self.min_stake,
                provided: stake,
            });
        }
        if self.validators.contains_key(&address) {
            return Err(StakeError::AlreadyRegistered);
        }

        self.total_stake = self
            .total_stake
            .checked_add(stake)
            .ok_or(StakeError::StakeOverflow)?;
        self.validators.insert(
            address,
            Validator::new(address, public_key, stake, 5, pool_duration),
        );
        Ok(())
    }

    /// Increase the stake of an existing validator.
    pub fn add_stake(&mut self, address: &Address, amount: u64) -> Result<(), StakeError> {
        let v = self
            .validators
            .get_mut(address)
            .ok_or(StakeError::NotRegistered)?;
        let new_stake = v
            .stake
            .checked_add(amount)
            .ok_or(StakeError::StakeOverflow)?;
        let new_total = self
            .total_stake
            .checked_add(amount)
            .ok_or(StakeError::StakeOverflow)?;
        v.stake = new_stake;
        self.total_stake = new_total;
        Ok(())
    }

    /// Remove a validator from the active set and return their stake.
    /// Take `amount` off a validator's stake (delegated coins leaving). It
    /// stays registered, voting with what is left.
    pub fn remove_stake(&mut self, address: &Address, amount: u64) -> Result<(), StakeError> {
        let v = self
            .validators
            .get_mut(address)
            .ok_or(StakeError::NotRegistered)?;
        let taken = amount.min(v.stake);
        v.stake -= taken;
        self.total_stake = self.total_stake.saturating_sub(taken);
        Ok(())
    }

    pub fn unregister(&mut self, address: &Address) -> Result<u64, StakeError> {
        let v = self
            .validators
            .remove(address)
            .ok_or(StakeError::NotRegistered)?;
        self.total_stake = self.total_stake.saturating_sub(v.stake);
        Ok(v.stake)
    }

    // ── Selection ──────────────────────────────────────────────────────

    /// Select a block proposer using stake-weighted deterministic randomness.
    ///
    /// The `seed` should be derived from the previous block hash or a VRF
    /// output to ensure fairness.
    pub fn select_proposer(&self, seed: &Hash) -> Option<Address> {
        let active = self.active_validators();
        let total: u128 = active.iter().map(|v| v.stake as u128).sum();
        if total == 0 {
            return None;
        }
        // Plain arithmetic on a hash: library RNGs may change between versions,
        // and nodes that disagree on the proposer split the chain.
        let digest = crypto::hash_sha3_256(seed);
        let mut target = u128::from_le_bytes(digest[..16].try_into().unwrap()) % total;
        for v in &active {
            if target < v.stake as u128 {
                return Some(v.address);
            }
            target -= v.stake as u128;
        }
        None
    }

    /// The `max` largest active validators as a set of their own. This is the
    /// committee that runs consensus for one epoch.
    pub fn committee(&self, max: usize) -> ValidatorSet {
        let validators: BTreeMap<Address, Validator> = self
            .active_validators()
            .into_iter()
            .take(max)
            .map(|v| (v.address, v.clone()))
            .collect();
        ValidatorSet {
            total_stake: validators.values().map(|v| v.stake).sum(),
            validators,
            min_stake: self.min_stake,
        }
    }

    /// Get all active validators sorted by stake (descending), then address.
    pub fn active_validators(&self) -> Vec<&Validator> {
        let mut vs: Vec<&Validator> = self.validators.values().filter(|v| v.is_active).collect();
        vs.sort_by_key(|v| (std::cmp::Reverse(v.stake), v.address));
        vs
    }

    /// Total number of registered validators.
    pub fn count(&self) -> usize {
        self.validators.len()
    }

    /// Total number of active validators.
    pub fn active_count(&self) -> usize {
        self.validators.values().filter(|v| v.is_active).count()
    }

    /// Get a validator by address.
    pub fn get(&self, address: &Address) -> Option<&Validator> {
        self.validators.get(address)
    }

    /// Total amount of coins staked.
    pub fn total_stake(&self) -> u64 {
        self.total_stake
    }

    /// The smallest stake that is strictly more than ⅔ of the total.
    pub fn supermajority(&self) -> u64 {
        (self.total_stake as u128 * 2 / 3 + 1) as u64
    }

    /// Whether `stake` is strictly more than ⅔ of the total. Always false for
    /// an empty set: nobody can approve anything.
    pub fn is_supermajority(&self, stake: u64) -> bool {
        self.total_stake > 0 && stake >= self.supermajority()
    }

    // ── Slashing ───────────────────────────────────────────────────────

    /// Slash a validator's stake by `amount` (e.g. for double-signing).
    pub fn slash(&mut self, address: &Address, amount: u64) -> Result<u64, StakeError> {
        let v = self
            .validators
            .get_mut(address)
            .ok_or(StakeError::NotRegistered)?;
        let slash_amount = amount.min(v.stake);
        v.stake -= slash_amount;
        self.total_stake -= slash_amount;

        // Deactivate if stake falls below minimum.
        if v.stake < self.min_stake {
            v.is_active = false;
        }

        Ok(slash_amount)
    }
}

// ── Errors ─────────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum StakeError {
    #[error("stake {provided} is below minimum {minimum}")]
    BelowMinimumStake { minimum: u64, provided: u64 },

    #[error("validator already registered")]
    AlreadyRegistered,

    #[error("validator not registered")]
    NotRegistered,

    #[error("stake total would overflow")]
    StakeOverflow,
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use thunder_core::crypto::KeyPair;

    fn make_validator_set() -> (ValidatorSet, Vec<KeyPair>) {
        let mut vs = ValidatorSet::new(100);
        let mut kps = Vec::new();

        for stake in [1000u64, 2000, 3000] {
            let kp = KeyPair::generate();
            vs.register(kp.address(), kp.public_key(), stake, 0)
                .unwrap();
            kps.push(kp);
        }

        (vs, kps)
    }

    #[test]
    fn test_register_and_count() {
        let (vs, _) = make_validator_set();
        assert_eq!(vs.count(), 3);
        assert_eq!(vs.active_count(), 3);
        assert_eq!(vs.total_stake(), 6000);
    }

    #[test]
    fn test_below_minimum_stake() {
        let mut vs = ValidatorSet::new(100);
        let kp = KeyPair::generate();
        let result = vs.register(kp.address(), kp.public_key(), 50, 0);
        assert!(matches!(result, Err(StakeError::BelowMinimumStake { .. })));
    }

    #[test]
    fn test_select_proposer_deterministic() {
        let (vs, _) = make_validator_set();
        let seed = [42u8; 32];
        let p1 = vs.select_proposer(&seed);
        let p2 = vs.select_proposer(&seed);
        assert_eq!(p1, p2); // Same seed → same proposer.
    }

    #[test]
    fn test_slashing() {
        let (mut vs, kps) = make_validator_set();
        let target = kps[0].address();
        let original_stake = vs.get(&target).unwrap().stake;
        let slashed = vs.slash(&target, 500).unwrap();
        assert_eq!(slashed, 500);
        assert_eq!(vs.get(&target).unwrap().stake, original_stake - 500);
    }

    #[test]
    fn test_slash_deactivates_below_minimum() {
        let (mut vs, kps) = make_validator_set();
        let target = kps[0].address();
        vs.slash(&target, 950).unwrap(); // 1000 - 950 = 50 < min_stake(100)
        assert!(!vs.get(&target).unwrap().is_active);
    }

    #[test]
    fn test_unregister() {
        let (mut vs, kps) = make_validator_set();
        let returned = vs.unregister(&kps[1].address()).unwrap();
        assert_eq!(returned, 2000);
        assert_eq!(vs.count(), 2);
    }

    #[test]
    fn test_supermajority() {
        let (vs, _) = make_validator_set();
        assert_eq!(vs.supermajority(), 4001); // (6000 * 2 / 3) + 1
    }

    #[test]
    fn test_empty_set_has_no_supermajority() {
        let vs = ValidatorSet::new(100);
        assert!(!vs.is_supermajority(0));
        assert!(!vs.is_supermajority(u64::MAX));
    }

    #[test]
    fn test_supermajority_is_strictly_more_than_two_thirds() {
        let (vs, _) = make_validator_set();
        assert!(!vs.is_supermajority(4000)); // exactly ⅔ of 6000
        assert!(vs.is_supermajority(4001));
    }

    #[test]
    fn test_committee_keeps_the_largest_stakes() {
        let (vs, kps) = make_validator_set();
        let committee = vs.committee(2);
        assert_eq!(committee.count(), 2);
        assert_eq!(committee.total_stake(), 5000);
        assert!(committee.get(&kps[0].address()).is_none());
    }
}
