// ---------------------------------------------------------------------------
//  Thunder Blockchain — Network upgrades
// ---------------------------------------------------------------------------
//  A change to the rules every node must apply the same way (a hard fork) is
//  a `Feature`. It is switched on at a block height that the network agrees
//  on in advance: blocks below that height keep the old rules, blocks from it
//  on use the new ones, so all nodes switch together and the chain stays one.
//
//  The heights are listed in the `upgrades` section of the genesis file.
//  That section is not part of the network id, so an upgrade can be planned
//  for a running network: ship a binary that knows the feature, then give
//  every node the same height.
//
//  To add a feature:
//    1. Add a variant to `Feature`, at the end, with a name in `name`.
//    2. Check `ctx.features.contains(Feature::New)` wherever the rule
//       changes. Rules that decide whether a transaction is admitted to the
//       mempool must look at the next block: `features_at(height + 1)`.
//    3. Add it to `Feature::ALL`, so new networks start with it on.
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A rule change, switched on at the height its network schedules for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Feature {
    /// Changes nothing. Lets operators rehearse an upgrade on a testnet:
    /// scheduling, the rolling binary update, and the switch at the height.
    Noop,
    /// A stake below the minimum stays in the pool; a later stake that brings
    /// the total to the minimum registers the validator with the total.
    /// Before, only the last stake counted, so it never registered.
    StakeAddsUp,
    /// A hash of the validator set, the unbonding queue and the slashed
    /// validators is kept in the state, so the state root (and the block
    /// hash) covers them: a node that derived them differently is caught at
    /// the next block, and a state snapshot can be checked whole.
    ValidatorCommitment,
    /// Once there are enough validators, a delegation may not lift a
    /// validator above `MAX_VALIDATOR_SHARE_PERCENT` of all stake.
    ValidatorShareCap,
    /// An Unstake may name an amount (`Transaction::new_partial_unstake`):
    /// that much of the own stake or delegation unbonds, the rest stays.
    /// Before, every Unstake took everything.
    PartialUnstake,
    /// The share cap of `ValidatorShareCap` holds for a validator's own
    /// stake too: topping it up may not lift the validator above
    /// `MAX_VALIDATOR_SHARE_PERCENT` of all stake. Rewards still add up
    /// past it; the cap stops new coins, it takes none away.
    StakeShareCap,
}

impl Feature {
    /// Every feature this version knows. A new network starts with all of
    /// them on (`Schedule::all_from_genesis`).
    pub const ALL: [Feature; 6] = [
        Feature::Noop,
        Feature::StakeAddsUp,
        Feature::ValidatorCommitment,
        Feature::ValidatorShareCap,
        Feature::PartialUnstake,
        Feature::StakeShareCap,
    ];

    /// The feature's name in genesis files and in peer messages. Never
    /// change it: nodes compare schedules by name.
    pub fn name(self) -> &'static str {
        match self {
            Feature::Noop => "noop",
            Feature::StakeAddsUp => "stake-adds-up",
            Feature::ValidatorCommitment => "validator-commitment",
            Feature::ValidatorShareCap => "validator-share-cap",
            Feature::PartialUnstake => "partial-unstake",
            Feature::StakeShareCap => "stake-share-cap",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    fn bit(self) -> u64 {
        1 << (self as u32)
    }
}

/// The features on for one block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeatureSet(u64);

impl FeatureSet {
    /// No feature on: the rules of a network that never upgraded.
    pub const NONE: FeatureSet = FeatureSet(0);

    pub fn contains(self, feature: Feature) -> bool {
        self.0 & feature.bit() != 0
    }

    pub fn with(self, feature: Feature) -> Self {
        FeatureSet(self.0 | feature.bit())
    }
}

/// Activation heights by feature name. A schedule received from a peer may
/// name features this version does not know; one a node runs may not
/// (`check_known`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Schedule(BTreeMap<String, u64>);

impl Schedule {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every feature of this version on from block 0.
    pub fn all_from_genesis() -> Self {
        let mut schedule = Self::new();
        for feature in Feature::ALL {
            schedule.insert(feature, 0);
        }
        schedule
    }

    pub fn insert(&mut self, feature: Feature, height: u64) {
        self.0.insert(feature.name().to_string(), height);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// (name, activation height), by name.
    pub fn entries(&self) -> impl Iterator<Item = (&str, u64)> {
        self.0.iter().map(|(name, height)| (name.as_str(), *height))
    }

    /// The schedule names only features this version implements. A node
    /// must not run a schedule it cannot follow.
    pub fn check_known(&self) -> Result<(), String> {
        match self
            .0
            .keys()
            .find(|name| Feature::from_name(name).is_none())
        {
            Some(name) => Err(format!(
                "upgrade \"{name}\" is not known to this version; install the release \
                 that implements it"
            )),
            None => Ok(()),
        }
    }

    /// The features on for the block at `height`.
    pub fn features_at(&self, height: u64) -> FeatureSet {
        self.0
            .iter()
            .filter(|(_, &from)| from <= height)
            .filter_map(|(name, _)| Feature::from_name(name))
            .fold(FeatureSet::NONE, FeatureSet::with)
    }

    /// The first upgrade that switches on after `height`, if any.
    pub fn next_after(&self, height: u64) -> Option<(&str, u64)> {
        self.entries()
            .filter(|&(_, from)| from > height)
            .min_by_key(|&(name, from)| (from, name))
    }

    /// The lowest height from which the two schedules give different rules,
    /// with the upgrade they disagree on. `None` if they always agree.
    pub fn first_difference(&self, other: &Schedule) -> Option<(String, u64)> {
        self.0
            .keys()
            .chain(other.0.keys())
            .filter_map(|name| {
                let (ours, theirs) = (self.0.get(name), other.0.get(name));
                if ours == theirs {
                    return None;
                }
                let from = match (ours, theirs) {
                    (Some(a), Some(b)) => *a.min(b),
                    (Some(h), None) | (None, Some(h)) => *h,
                    (None, None) => unreachable!("the name comes from one of them"),
                };
                Some((name.clone(), from))
            })
            .min_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(entries: &[(&str, u64)]) -> Schedule {
        Schedule(entries.iter().map(|(n, h)| (n.to_string(), *h)).collect())
    }

    #[test]
    fn test_a_feature_is_on_from_its_height() {
        let s = schedule(&[("noop", 100)]);
        assert!(!s.features_at(0).contains(Feature::Noop));
        assert!(!s.features_at(99).contains(Feature::Noop));
        assert!(s.features_at(100).contains(Feature::Noop));
        assert!(s.features_at(u64::MAX).contains(Feature::Noop));
        assert_eq!(Schedule::new().features_at(u64::MAX), FeatureSet::NONE);
        assert!(Schedule::all_from_genesis()
            .features_at(0)
            .contains(Feature::Noop));
    }

    #[test]
    fn test_names_are_stable() {
        for feature in Feature::ALL {
            assert_eq!(Feature::from_name(feature.name()), Some(feature));
        }
        assert_eq!(Feature::Noop.name(), "noop");
        assert_eq!(Feature::from_name("Noop"), None);
    }

    #[test]
    fn test_unknown_upgrades_are_refused_and_never_switched_on() {
        let s = schedule(&[("noop", 5), ("from-the-future", 1)]);
        assert!(s.check_known().unwrap_err().contains("from-the-future"));
        assert!(schedule(&[("noop", 5)]).check_known().is_ok());
        assert_eq!(s.features_at(4), FeatureSet::NONE);
    }

    #[test]
    fn test_first_difference() {
        let a = schedule(&[("noop", 100)]);
        assert_eq!(a.first_difference(&a.clone()), None);
        // Different heights: the rules differ from the lower one.
        let b = schedule(&[("noop", 300)]);
        assert_eq!(a.first_difference(&b), Some(("noop".into(), 100)));
        assert_eq!(b.first_difference(&a), Some(("noop".into(), 100)));
        // Only one side schedules it.
        assert_eq!(
            Schedule::new().first_difference(&b),
            Some(("noop".into(), 300))
        );
        // A name this version does not know still counts.
        let c = schedule(&[("noop", 100), ("later", 50)]);
        assert_eq!(a.first_difference(&c), Some(("later".into(), 50)));
    }

    #[test]
    fn test_next_after() {
        let s = schedule(&[("noop", 100), ("later", 200)]);
        assert_eq!(s.next_after(0), Some(("noop", 100)));
        assert_eq!(s.next_after(100), Some(("later", 200)));
        assert_eq!(s.next_after(200), None);
    }

    #[test]
    fn test_json_is_a_map_of_heights() {
        let s = schedule(&[("noop", 7)]);
        assert_eq!(serde_json::to_string(&s).unwrap(), r#"{"noop":7}"#);
        let read: Schedule = serde_json::from_str(r#"{"noop":7}"#).unwrap();
        assert_eq!(read, s);
    }
}
