import { ed25519 } from '@noble/curves/ed25519';
import { ml_dsa65 } from '@noble/post-quantum/ml-dsa';
import { sha3_256 } from '@noble/hashes/sha3';
import { sha512 } from '@noble/hashes/sha2';
import { hkdf } from '@noble/hashes/hkdf';
import { randomBytes } from '@noble/hashes/utils';
import { Transaction } from './transaction';

export const ED25519_PUBLIC_KEY_LEN = 32;
export const ML_DSA_65_PUBLIC_KEY_LEN = 1952;
export const HYBRID_PUBLIC_KEY_LEN = ED25519_PUBLIC_KEY_LEN + ML_DSA_65_PUBLIC_KEY_LEN;

export const ED25519_SIGNATURE_LEN = 64;
export const ML_DSA_65_SIGNATURE_LEN = 3309;
export const HYBRID_SIGNATURE_LEN = ED25519_SIGNATURE_LEN + ML_DSA_65_SIGNATURE_LEN;

const HYBRID_SALT = new TextEncoder().encode('thunder-hybrid-v2');
const ED_INFO = new TextEncoder().encode('ed25519');
const PQ_INFO = new TextEncoder().encode('ml-dsa-65');

export class Wallet {
    public readonly publicKey: Uint8Array;
    public readonly secretKey: Uint8Array;
    public readonly address: Uint8Array;

    private readonly edSeed: Uint8Array;
    private readonly pqSecretKey: Uint8Array;

    /**
     * Initialize a hybrid post-quantum wallet (Ed25519 + ML-DSA-65) from a 32-byte master seed.
     * @param seed 32 bytes of raw master seed (generates random 256-bit seed if omitted)
     */
    constructor(seed?: Uint8Array) {
        if (seed) {
            if (seed.length !== 32) throw new Error('Seed must be exactly 32 bytes');
            this.secretKey = new Uint8Array(seed);
        } else {
            this.secretKey = randomBytes(32);
        }

        this.edSeed = hkdf(sha512, this.secretKey, HYBRID_SALT, ED_INFO, 32);
        const pqSeed = hkdf(sha512, this.secretKey, HYBRID_SALT, PQ_INFO, 32);

        const edPk = ed25519.getPublicKey(this.edSeed);
        const pqKeys = ml_dsa65.keygen(pqSeed);
        this.pqSecretKey = pqKeys.secretKey;

        this.publicKey = new Uint8Array(HYBRID_PUBLIC_KEY_LEN);
        this.publicKey.set(edPk, 0);
        this.publicKey.set(pqKeys.publicKey, ED25519_PUBLIC_KEY_LEN);

        // 32-byte (256-bit) address = SHA3-256(hybrid public key)
        this.address = sha3_256(this.publicKey);
    }

    /**
     * Hex string of the 32-byte address (useful for RPC)
     */
    getAddressHex(): string {
        return Array.from(this.address)
            .map(b => b.toString(16).padStart(2, '0'))
            .join('');
    }

    /**
     * Sign arbitrary bytes with both Ed25519 and ML-DSA-65 (3373-byte hybrid signature).
     */
    sign(message: Uint8Array): Uint8Array {
        const edSig = ed25519.sign(message, this.edSeed);
        const pqSig = ml_dsa65.sign(this.pqSecretKey, message);

        const hybridSig = new Uint8Array(HYBRID_SIGNATURE_LEN);
        hybridSig.set(edSig, 0);
        hybridSig.set(pqSig, ED25519_SIGNATURE_LEN);
        return hybridSig;
    }

    /**
     * Verify a hybrid signature (both Ed25519 and ML-DSA-65 must verify).
     */
    static verify(publicKey: Uint8Array, message: Uint8Array, signature: Uint8Array): boolean {
        if (publicKey.length !== HYBRID_PUBLIC_KEY_LEN || signature.length !== HYBRID_SIGNATURE_LEN) {
            return false;
        }
        const edPk = publicKey.subarray(0, ED25519_PUBLIC_KEY_LEN);
        const pqPk = publicKey.subarray(ED25519_PUBLIC_KEY_LEN);
        const edSig = signature.subarray(0, ED25519_SIGNATURE_LEN);
        const pqSig = signature.subarray(ED25519_SIGNATURE_LEN);

        return ed25519.verify(edSig, message, edPk) && ml_dsa65.verify(pqPk, message, pqSig);
    }

    /**
     * Sign a transaction object, populating its hybrid signature and public_key fields.
     */
    signTransaction(tx: Transaction): Transaction {
        // `from` is part of the signed bytes, so set it before hashing.
        tx.from = this.address;
        const serialized = tx.serializeForSignature();
        const txHash = sha3_256(serialized);

        tx.signature = this.sign(txHash);
        tx.public_key = this.publicKey;

        return tx;
    }
}
