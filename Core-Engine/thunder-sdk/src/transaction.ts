import { BincodeSerializer } from './bincode';

/**
 * Kind ids used in the *signed* bytes (Rust `Transaction::kind_id`).
 * The bincode wire format uses the Rust enum's declaration order instead,
 * which differs for deploy/call: see BINCODE_KIND_INDEX.
 */
export enum TransactionKind {
    Transfer = 0,
    ContractDeploy = 1,
    ContractCall = 2,
    Stake = 3,
    Unstake = 4,
}

const BINCODE_KIND_INDEX: Record<TransactionKind, number> = {
    [TransactionKind.Transfer]: 0,
    [TransactionKind.ContractCall]: 1,
    [TransactionKind.ContractDeploy]: 2,
    [TransactionKind.Stake]: 3,
    [TransactionKind.Unstake]: 4,
};

export class Transaction {
    constructor(
        public chain_id: bigint,
        public nonce: bigint,
        public from: Uint8Array,
        public to: Uint8Array,
        public value: bigint,
        public data: Uint8Array,
        public gas_limit: bigint,
        public gas_price: bigint,
        public kind: TransactionKind,
        public signature: Uint8Array = new Uint8Array(0),
        public public_key: Uint8Array = new Uint8Array(0)
    ) {
        if (from.length !== 32) throw new Error("From address must be 32 bytes");
        if (to.length !== 32) throw new Error("To address must be 32 bytes");
    }

    /**
     * Serialize the transaction to Bincode format (matching Rust)
     * Excludes signature and public_key for signing (hash generation)
     */
    serializeForSignature(): Uint8Array {
        const buf: number[] = [];
        const pushU64 = (val: bigint) => {
            for (let i = 0n; i < 8n; i++) buf.push(Number((val >> (i * 8n)) & 0xffn));
        };
        pushU64(this.chain_id);
        pushU64(this.nonce);
        buf.push(...Array.from(this.from));
        buf.push(...Array.from(this.to));
        pushU64(this.value);
        for (const byte of this.data) buf.push(byte); // no spread: large bytecode
        pushU64(this.gas_limit);
        pushU64(this.gas_price);
        buf.push(this.kind); // u8
        return new Uint8Array(buf);
    }

    /**
     * Fully serialize the transaction including signature and public key
     */
    serialize(): Uint8Array {
        const ser = new BincodeSerializer();
        ser.writeU64(this.chain_id);
        ser.writeU64(this.nonce);
        ser.writeBytes(this.from);
        ser.writeBytes(this.to);
        ser.writeU64(this.value);
        ser.writeVec(this.data);
        ser.writeU64(this.gas_limit);
        ser.writeU64(this.gas_price);
        ser.writeU32(BINCODE_KIND_INDEX[this.kind]);
        
        // Vec<u8> signature & public_key (bincode u64 length prefix + bytes)
        ser.writeVec(this.signature);
        ser.writeVec(this.public_key);
        
        return ser.getBytes();
    }
}
