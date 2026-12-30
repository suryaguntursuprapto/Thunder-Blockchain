// ---------------------------------------------------------------------------
//  Thunder Blockchain — Base fee
// ---------------------------------------------------------------------------
//  Every block has a base fee per unit of gas (EIP-1559). A transaction must
//  offer at least that price to go into the block; the base fee part of what
//  it pays is burned, and only what it offers above it is a tip.
//
//  The base fee follows demand: it rises when the previous block was more
//  than half full and falls when it was less, by at most 1/8 a block. A block
//  is as full as the fuller of its two budgets, gas and bytes: a block of
//  plain transfers runs out of bytes long before it runs out of gas.
// ---------------------------------------------------------------------------

use crate::block::BlockHeader;
use crate::limits::{BLOCK_GAS_LIMIT, MAX_BLOCK_BYTES};

/// Lowest base fee, in nano-THDR per gas.
pub const MIN_BASE_FEE: u64 = 1;
/// The base fee changes by at most 1/`MAX_CHANGE_DENOMINATOR` per block.
pub const MAX_CHANGE_DENOMINATOR: u64 = 8;

/// Fullness, in parts per million, that keeps the base fee where it is.
const TARGET_PPM: u64 = 500_000;

/// How full a block was, in parts per million of the fuller budget.
pub fn fullness_ppm(gas_used: u64, tx_bytes: u64) -> u64 {
    let ppm = |used: u64, limit: u64| (used as u128 * 1_000_000 / limit as u128) as u64;
    ppm(gas_used, BLOCK_GAS_LIMIT)
        .max(ppm(tx_bytes, MAX_BLOCK_BYTES as u64))
        .min(1_000_000)
}

/// The base fee of the block after `parent`.
pub fn next_base_fee(parent: &BlockHeader) -> u64 {
    let base = parent.base_fee.max(MIN_BASE_FEE);
    let full = fullness_ppm(parent.gas_used, parent.tx_bytes);
    let delta = |distance: u64| {
        (base as u128 * distance as u128 / TARGET_PPM as u128 / MAX_CHANGE_DENOMINATOR as u128)
            as u64
    };
    if full > TARGET_PPM {
        // Always up by at least 1, or a base fee of 7 could never rise.
        base.saturating_add(delta(full - TARGET_PPM).max(1))
    } else {
        base.saturating_sub(delta(TARGET_PPM - full))
            .max(MIN_BASE_FEE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parent(base_fee: u64, gas_used: u64, tx_bytes: u64) -> BlockHeader {
        let mut header = crate::block::Block::genesis([0; 32], 0, [0; 32], vec![]).header;
        header.base_fee = base_fee;
        header.gas_used = gas_used;
        header.tx_bytes = tx_bytes;
        header
    }

    #[test]
    fn test_base_fee_follows_the_fuller_budget() {
        let half_gas = BLOCK_GAS_LIMIT / 2;
        let half_bytes = MAX_BLOCK_BYTES as u64 / 2;
        // At the target it stays; full, it rises by 1/8; empty, falls by 1/8.
        assert_eq!(next_base_fee(&parent(800, half_gas, 0)), 800);
        assert_eq!(next_base_fee(&parent(800, BLOCK_GAS_LIMIT, 0)), 900);
        assert_eq!(next_base_fee(&parent(800, 0, 0)), 700);
        // Full of bytes while light on gas: still full.
        assert_eq!(next_base_fee(&parent(800, 1, MAX_BLOCK_BYTES as u64)), 900);
        assert_eq!(next_base_fee(&parent(800, 0, half_bytes)), 800);
    }

    #[test]
    fn test_base_fee_stays_in_range() {
        assert_eq!(next_base_fee(&parent(1, 0, 0)), MIN_BASE_FEE);
        assert_eq!(next_base_fee(&parent(0, 0, 0)), MIN_BASE_FEE);
        // A small base fee can still rise.
        assert_eq!(next_base_fee(&parent(1, BLOCK_GAS_LIMIT, 0)), 2);
        assert_eq!(
            next_base_fee(&parent(u64::MAX, BLOCK_GAS_LIMIT, 0)),
            u64::MAX
        );
        // Twenty full blocks multiply it by about (9/8)^20 = 10.5.
        let mut header = parent(1_000, BLOCK_GAS_LIMIT, 0);
        for _ in 0..20 {
            header.base_fee = next_base_fee(&header);
        }
        assert!(
            (10_000..=10_600).contains(&header.base_fee),
            "{}",
            header.base_fee
        );
    }
}
