// ---------------------------------------------------------------------------
//  Thunder Blockchain — Size Limits
// ---------------------------------------------------------------------------
//  The sizes that decide whether an event or a block is valid. Every node must
//  apply the same ones, so they live here, in one place, and are derived from
//  each other where they depend on each other.
// ---------------------------------------------------------------------------

/// Largest data payload (contract bytecode or call data) of one transaction.
pub const MAX_TX_DATA_BYTES: usize = 256 * 1024;

/// Largest encoded transaction a node accepts: the data, plus the fixed
/// fields and the hybrid signature and key (about 5.5 KB).
pub const MAX_TX_BYTES: usize = MAX_TX_DATA_BYTES + 8 * 1024;

/// Total gas limit of the transactions in one block. Bounds how long any node
/// needs to execute a block.
pub const BLOCK_GAS_LIMIT: u64 = 100_000_000;

/// Total size of the transactions in one block. The whole committee may add
/// this much to one round of the graph, since a round's events end up in one
/// block.
pub const MAX_BLOCK_BYTES: usize = 8 * 1024 * 1024;

/// Most transactions one event may carry. A plain transfer takes about
/// 3.5 KB once its sender's key is recorded, so a block full of them stays
/// under this count: the byte budget, not the count, decides how much an
/// event holds. It also bounds an event header, and so a proof of a fork,
/// which must fit the smallest share of a round.
pub const MAX_EVENT_TXS: usize = 3_000;

/// Most equivocation proofs one event may carry.
pub const MAX_EVIDENCE_PER_EVENT: usize = 4;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{KeyPair, HYBRID_SIGNATURE_LEN};
    use crate::evidence::{EquivocationProof, EventHeader};
    use crate::transaction::Transaction;

    fn size(tx: &Transaction) -> usize {
        bincode::serialized_size(tx).unwrap() as usize
    }

    #[test]
    fn test_largest_transaction_fits_its_limit() {
        let kp = KeyPair::generate();
        let mut tx = Transaction::new_call(
            1,
            u64::MAX,
            kp.address(),
            [9; 32],
            u64::MAX,
            vec![0xff; MAX_TX_DATA_BYTES],
            u64::MAX,
            u64::MAX,
        );
        tx.sign(&kp);
        assert!(size(&tx) <= MAX_TX_BYTES, "{} bytes", size(&tx));
    }

    #[test]
    fn test_bytes_bind_before_the_transaction_count() {
        let kp = KeyPair::generate();
        let mut transfer = Transaction::new_transfer(1, 0, kp.address(), [9; 32], 1, 21_000, 1);
        transfer.sign(&kp);
        // The smallest signed transaction, its key left out: a full block of
        // them is still within the count limit.
        let smallest = transfer.without_public_key();
        assert!(MAX_EVENT_TXS * size(&smallest) > MAX_BLOCK_BYTES);
    }

    #[test]
    fn test_the_largest_proof_fits_the_smallest_share() {
        let header = |timestamp| EventHeader {
            creator: [1; 32],
            epoch: u64::MAX,
            self_parent: [2; 32],
            other_parent: [3; 32],
            timestamp,
            payload: vec![[4; 32]; MAX_EVENT_TXS],
            evidence: vec![[5; 32]; MAX_EVIDENCE_PER_EVENT],
            signature: vec![6; HYBRID_SIGNATURE_LEN],
        };
        let proof = EquivocationProof::new(header(1), header(2), &[0; 32]);
        let bytes = bincode::serialized_size(&vec![proof]).unwrap() as usize;
        // The smallest share of a round (consensus' MIN_MEMBER_BYTES).
        assert!(bytes <= MAX_TX_BYTES, "{bytes} bytes");
    }
}
