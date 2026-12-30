import { ThunderProvider, ViewCallResult } from './provider';
import { Wallet } from './wallet';
import { Transaction, TransactionKind } from './transaction';

/** Decode hex with an optional 0x prefix; anything else is an error. */
function hexToBytes(hex: string): Uint8Array {
    const clean = hex.replace(/^0x/i, '');
    if (clean.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(clean)) throw new Error("Invalid hex string");
    const bytes = new Uint8Array(clean.length / 2);
    for (let i = 0; i < clean.length; i += 2) {
        bytes[i / 2] = parseInt(clean.substring(i, i + 2), 16);
    }
    return bytes;
}

/** A contract argument: a whole number from 0 to 2^256 - 1. */
export type CallArg = bigint | number | string;

const MAX_WORD = (1n << 256n) - 1n;

function toWord(arg: CallArg): bigint {
    if (typeof arg === 'number' && !Number.isSafeInteger(arg)) throw new Error(`Argument ${arg} is not a safe whole number: pass a bigint`);
    const word = BigInt(arg);
    if (word < 0n || word > MAX_WORD) throw new Error(`Argument ${arg} does not fit in 256 bits`);
    return word;
}

/**
 * Call data for a contract function, as the node reads it: the function
 * name in UTF-8, then, if there are arguments, a 0 byte and each argument as
 * a 32-byte big-endian word, the first argument first. Returned as hex.
 */
export function encodeCall(functionName: string, args: CallArg[] = []): string {
    const name = new TextEncoder().encode(functionName);
    if (name.includes(0)) throw new Error("A function name cannot contain a 0 byte");
    let hex = Array.from(name, b => b.toString(16).padStart(2, '0')).join('');
    if (args.length > 0) {
        hex += '00' + args.map(arg => toWord(arg).toString(16).padStart(64, '0')).join('');
    }
    return '0x' + hex;
}

export class Contract {
    /**
     * @param addressHex The 32-byte address (in hex) of the deployed contract
     * @param provider The provider to use for network queries
     * @param wallet (Optional) The wallet to use for signing state-modifying calls
     */
    constructor(
        public readonly addressHex: string,
        public readonly provider: ThunderProvider,
        public readonly wallet?: Wallet
    ) {}

    /**
     * Deploy a new contract to the network.
     * @param compiledBytecodeHex The hex string returned by compileContract
     * @param gasLimit Maximum gas for deployment (default: intrinsic deploy gas
     *                 of 53,000 + 200 per bytecode byte, plus 2,000,000 for `init`)
     * @param gasPrice Gas price
     * @returns The transaction hash of the deployment
     */
    static async deploy(
        provider: ThunderProvider,
        wallet: Wallet,
        compiledBytecodeHex: string,
        gasLimit?: bigint,
        gasPrice: bigint = 10n
    ): Promise<string> {
        const chainId = BigInt(await provider.getChainId());
        const nonce = BigInt(await provider.getNonce(wallet.getAddressHex()));
        
        const dataBytes = hexToBytes(compiledBytecodeHex);

        // The node rejects deploys whose gas limit is below the intrinsic cost.
        const effectiveGasLimit = gasLimit ?? 53000n + 200n * BigInt(dataBytes.length) + 2000000n;

        const tx = new Transaction(
            chainId,
            nonce,
            wallet.address,
            new Uint8Array(32), // zero address for deployment
            0n, // value
            dataBytes,
            effectiveGasLimit,
            gasPrice,
            TransactionKind.ContractDeploy
        );

        wallet.signTransaction(tx);
        return await provider.sendTransaction(tx);
    }

    /**
     * Call a read-only method on the contract (no state changes).
     * @param functionName Name of the contract function to run
     * @param args Its arguments, as many as the function takes
     */
    async read(functionName: string, args: CallArg[] = []): Promise<ViewCallResult> {
        return await this.provider.call(this.addressHex, functionName, args.map(arg => toWord(arg).toString()));
    }

    /**
     * Send a state-modifying transaction to the contract.
     * @param dataHex The call data as hex: build it with encodeCall(name, args)
     * @param value Amount of coins to send with the call
     */
    async send(dataHex: string, value: bigint = 0n, gasLimit: bigint = 200000n, gasPrice: bigint = 10n): Promise<string> {
        if (!this.wallet) throw new Error("Wallet is required to send state-modifying transactions");

        const chainId = BigInt(await this.provider.getChainId());
        const nonce = BigInt(await this.provider.getNonce(this.wallet.getAddressHex()));
        const dataBytes = hexToBytes(dataHex);
        const toBytes = hexToBytes(this.addressHex);

        const tx = new Transaction(
            chainId,
            nonce,
            this.wallet.address,
            toBytes,
            value,
            dataBytes,
            gasLimit,
            gasPrice,
            TransactionKind.ContractCall
        );

        this.wallet.signTransaction(tx);
        return await this.provider.sendTransaction(tx);
    }
}
