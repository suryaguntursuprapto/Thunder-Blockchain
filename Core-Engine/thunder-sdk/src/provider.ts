import { Transaction } from './transaction';
import { parseJsonExact } from './json';

export interface ViewCallResult {
    /** The 256-bit result in decimal; use `BigInt(return_value)` to compute with it. */
    return_value: string | null;
    /** The same word as 32 bytes of hex: for hashes and addresses. */
    return_hex: string | null;
    reverted: boolean;
    revert_reason: string | null;
}

export class ThunderProvider {
    constructor(public readonly rpcUrl: string) {}

    private async rpcCall<T>(method: string, params: any = {}): Promise<T> {
        const response = await fetch(this.rpcUrl, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ jsonrpc: "2.0", method, params, id: Date.now() }),
        });
        if (!response.ok) throw new Error(`RPC HTTP error ${response.status}`);

        const body = parseJsonExact(await response.text());
        if (body.error) {
            throw new Error(`RPC Error: ${body.error.message}`);
        }
        return body.result;
    }

    async getChainId(): Promise<number> {
        const res = await this.rpcCall<any>('thunder_chainId');
        return res.chain_id ? Number(res.chain_id) : Number(res);
    }

    /** Balance in nano-THDR. A bigint, because u64 balances exceed what a JS number can hold. */
    async getBalance(addressHex: string): Promise<bigint> {
        const res = await this.rpcCall<any>('thunder_getBalance', { address: addressHex });
        return BigInt(res.balance ?? 0);
    }

    async getNonce(addressHex: string): Promise<number> {
        const res = await this.rpcCall<any>('thunder_getNonce', { address: addressHex });
        return res.nonce ? Number(res.nonce) : 0;
    }

    async sendTransaction(tx: Transaction): Promise<string> {
        const serialized = tx.serialize();
        const hex = Array.from(serialized)
            .map(b => b.toString(16).padStart(2, '0'))
            .join('');
        
        // server.rs expects 'data' not 'tx'
        const res = await this.rpcCall<{ tx_hash: string }>('thunder_sendTransaction', { data: hex });
        return res.tx_hash;
    }

    /** Run a contract function read-only (no state change, no signature). */
    async call(addressHex: string, functionName: string): Promise<ViewCallResult> {
        return await this.rpcCall<ViewCallResult>('thunder_call', {
            to: addressHex,
            function: functionName
        });
    }

    async compileContract(source: string): Promise<string> {
        const res = await this.rpcCall<any>('thunder_compileContract', { source });
        return res.bytecode ? res.bytecode : res;
    }
}
