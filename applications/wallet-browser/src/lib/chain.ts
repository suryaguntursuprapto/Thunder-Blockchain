import { hexToBytes, bytesToHex } from '@noble/hashes/utils'
import { Transaction, TransactionKind } from '@thunder-sdk/transaction'
import { Wallet } from '@thunder-sdk/wallet'
import { parseJsonExact } from '@thunder-sdk/json'
import type { Account } from './keys'

export interface Network {
  id: string
  name: string
  rpcUrl: string
  symbol: string
  /** Pinned here rather than asked of the node, so a hostile node cannot
   *  obtain a signature that is valid on another chain. null = not live yet. */
  chainId: bigint | null
}

export const NETWORKS: Network[] = [
  { id: 'mainnet', name: 'Thunder Mainnet', rpcUrl: 'https://rpc.thunder-network.com', symbol: 'THDR', chainId: null },
  { id: 'testnet', name: 'Thunder Testnet', rpcUrl: 'http://127.0.0.1:8080', symbol: 'THDR', chainId: 100n },
]
export const TESTNET = NETWORKS[1]

export const TRANSFER_GAS = 21_000n
export const CALL_GAS = 200_000n
export const GAS_PRICE = 1n

export async function rpc<T>(network: Network, method: string, params: unknown = {}): Promise<T> {
  const res = await fetch(network.rpcUrl, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', method, params, id: 1 }),
  })
  const body = parseJsonExact(await res.text())
  if (body.error) throw new Error(body.error.message ?? 'The node rejected the request')
  return body.result as T
}

/** Parse a full 32-byte address; short or malformed input is an error. */
export function parseAddress(text: string): Uint8Array {
  const hex = text.trim().replace(/^0x/i, '')
  if (!/^[0-9a-fA-F]{64}$/.test(hex)) throw new Error('Enter a valid address (0x followed by 64 hex characters)')
  const bytes = hexToBytes(hex)
  if (bytes.every(b => b === 0)) throw new Error('The zero address cannot receive funds')
  return bytes
}

export interface TxRequest {
  kind: 'transfer' | 'call' | 'stake'
  to: string
  value: bigint
  /** Contract function to run, for kind 'call'. */
  functionName?: string
}

export const gasLimitFor = (kind: TxRequest['kind']) => (kind === 'transfer' ? TRANSFER_GAS : CALL_GAS)
export const maxFee = (kind: TxRequest['kind']) => gasLimitFor(kind) * GAS_PRICE

const KINDS = {
  transfer: TransactionKind.Transfer,
  call: TransactionKind.ContractCall,
  stake: TransactionKind.Stake,
}

/** Build and sign on this device. The private key never leaves the wallet. */
export function signTx(account: Account, chainId: bigint, nonce: bigint, req: TxRequest): Transaction {
  const signer = new Wallet(hexToBytes(account.privateKey))
  let data = new Uint8Array(0)
  if (req.kind === 'call') data = new TextEncoder().encode(req.functionName ?? '')
  if (req.kind === 'stake') data = new Uint8Array(4) // lock duration in days, u32 LE: none
  const tx = new Transaction(
    chainId, nonce, signer.address, parseAddress(req.to), req.value, data,
    gasLimitFor(req.kind), GAS_PRICE, KINDS[req.kind],
  )
  return signer.signTransaction(tx)
}

/** Sign locally, submit the signed bytes to the node, return the tx hash. */
export async function sendTx(network: Network, account: Account, req: TxRequest): Promise<string> {
  if (network.chainId === null) throw new Error(`${network.name} is not live yet`)
  const { nonce } = await rpc<{ nonce: number | string }>(network, 'thunder_getNonce', { address: account.address })
  const tx = signTx(account, network.chainId, BigInt(nonce), req)
  const res = await rpc<{ tx_hash: string }>(network, 'thunder_sendTransaction', { data: bytesToHex(tx.serialize()) })
  return res.tx_hash
}

export interface HistoryEntry {
  hash: string
  from: string
  to: string
  /** nano-THDR */
  value: bigint
  kind: string
  block_height: number
  timestamp: number
}

/** Recent transactions of `address`, newest first, as recorded by the node. */
export async function fetchHistory(network: Network, address: string, limit = 50): Promise<HistoryEntry[]> {
  type Raw = Record<keyof HistoryEntry, string | number | null | undefined>
  const result = await rpc<{ transactions?: Raw[] }>(network, 'thunder_getTransactionsByAddress', { address, limit })
  return (result.transactions ?? []).map(tx => ({
    hash: String(tx.hash),
    from: String(tx.from),
    to: String(tx.to ?? ''),
    value: BigInt(tx.value ?? 0),
    kind: String(tx.kind),
    block_height: Number(tx.block_height),
    timestamp: Number(tx.timestamp),
  }))
}
