import { hexToBytes, bytesToHex } from '@noble/hashes/utils'
import { Transaction, TransactionKind } from '@thunder-sdk/transaction'
import { Wallet } from '@thunder-sdk/wallet'
import { parseJsonExact } from '@thunder-sdk/json'
import type { Account } from './keys'
import { localKv } from './kv'

export interface Network {
  id: string
  name: string
  rpcUrl: string
  symbol: string
  /** Pinned here rather than asked of the node, so a hostile node cannot
   *  obtain a signature that is valid on another chain. null = not live yet. */
  chainId: bigint | null
  /** ThunderScan for this network, e.g. http://localhost:5173. */
  explorerUrl: string
}

export const MAINNET: Network = {
  id: 'mainnet', name: 'Thunder Mainnet', rpcUrl: 'https://rpc.thunder-network.com', symbol: 'THDR', chainId: null, explorerUrl: '',
}
export const TESTNET: Network = {
  id: 'testnet', name: 'Thunder Testnet', rpcUrl: 'http://127.0.0.1:8080', symbol: 'THDR', chainId: 100n, explorerUrl: 'http://localhost:5173',
}

// ── Where the testnet is: the user may point the wallet at another node ─────

const SETTINGS_KEY = 'thunder_testnet_settings'

export interface TestnetSettings {
  rpcUrl: string
  explorerUrl: string
}

const isLoopback = (host: string) => host === 'localhost' || host === '127.0.0.1' || host === '[::1]'

/**
 * A node or explorer address the wallet will use: https, or http on this
 * computer only. The chain id stays pinned whatever node is chosen, so a
 * hostile node cannot redirect signatures; https keeps others on the way from
 * showing false balances or swallowing transactions.
 */
export function checkServiceUrl(text: string, what: string): string {
  let url: URL
  try {
    url = new URL(text.trim())
  } catch {
    throw new Error(`Enter the full ${what} address, starting with https://`)
  }
  if (url.username || url.password) throw new Error(`The ${what} address must not contain a user name or password`)
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && isLoopback(url.hostname))) {
    throw new Error(`The ${what} address must use https:// (http:// is only allowed for this computer)`)
  }
  if (url.search || url.hash) throw new Error(`The ${what} address must not contain ? or #`)
  return url.origin + url.pathname.replace(/\/+$/, '')
}

/** Host permission pattern the extension needs to call `rpcUrl`; undefined
 *  when the manifest already grants it (this computer). */
export function permissionFor(rpcUrl: string): string | undefined {
  const url = new URL(rpcUrl)
  return isLoopback(url.hostname) ? undefined : `${url.protocol}//${url.hostname}/*`
}

export async function loadTestnet(): Promise<Network> {
  const saved = await localKv.get<TestnetSettings>(SETTINGS_KEY)
  if (!saved) return TESTNET
  try {
    return {
      ...TESTNET,
      rpcUrl: checkServiceUrl(saved.rpcUrl, 'node'),
      explorerUrl: checkServiceUrl(saved.explorerUrl, 'explorer'),
    }
  } catch {
    return TESTNET // stored by a version with other rules: fall back safely
  }
}

export async function saveTestnet(settings: TestnetSettings): Promise<Network> {
  const checked = {
    rpcUrl: checkServiceUrl(settings.rpcUrl, 'node'),
    explorerUrl: checkServiceUrl(settings.explorerUrl, 'explorer'),
  }
  await localKv.set(SETTINGS_KEY, checked)
  return { ...TESTNET, ...checked }
}

export const resetTestnet = () => localKv.remove(SETTINGS_KEY)

/** ThunderScan page of a transaction, or undefined without an explorer. */
export const explorerTxUrl = (network: Network, hash: string) =>
  network.explorerUrl ? `${network.explorerUrl}/thunderscan/${network.id}?tx=${encodeURIComponent(hash)}` : undefined

export const TRANSFER_GAS = 21_000n
export const CALL_GAS = 200_000n
/** The lowest gas price, in nano-THDR: used when the node cannot be asked. */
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
  /** stake: a validator's own stake. delegate: stake on behalf of
   *  `validator`. unstake: all of the sender's stake and delegation leave. */
  kind: 'transfer' | 'call' | 'stake' | 'delegate' | 'unstake'
  /** The recipient; for staking kinds, the StakingPool contract. */
  to: string
  value: bigint
  /** Contract function to run, for kind 'call'. */
  functionName?: string
  /** The validator to delegate to, for kind 'delegate'. */
  validator?: string
  /** For kind 'unstake': take only this much, nano-THDR (the network must
   *  have partial unstaking on). Without it, everything is unstaked. */
  amount?: bigint
}

/** The data of a partial unstake: "withdraw", then the amount as a u64 LE. */
export function partialUnstakeData(amount: bigint): Uint8Array {
  if (amount <= 0n || amount >= 1n << 64n) throw new Error('Enter an amount to unstake')
  const data = new Uint8Array(16)
  data.set(new TextEncoder().encode('withdraw'))
  new DataView(data.buffer).setBigUint64(8, amount, true)
  return data
}

export const gasLimitFor = (kind: TxRequest['kind']) => (kind === 'transfer' ? TRANSFER_GAS : CALL_GAS)
export const maxFee = (kind: TxRequest['kind'], gasPrice: bigint = GAS_PRICE) => gasLimitFor(kind) * gasPrice

/**
 * The gas price the node asks for now: the next block's base fee, or more
 * when its mempool is full. Blocks take nothing below their base fee, which
 * rises while blocks are busy.
 */
export async function fetchGasPrice(network: Network): Promise<bigint> {
  try {
    const { gas_price } = await rpc<{ gas_price: number | string }>(network, 'thunder_gasPrice', {})
    const price = BigInt(gas_price)
    return price > GAS_PRICE ? price : GAS_PRICE
  } catch {
    return GAS_PRICE
  }
}

const KINDS = {
  transfer: TransactionKind.Transfer,
  call: TransactionKind.ContractCall,
  stake: TransactionKind.Stake,
  // A delegation is a Stake whose data names the validator.
  delegate: TransactionKind.Stake,
  unstake: TransactionKind.Unstake,
}

/** Build and sign on this device. The private key never leaves the wallet. */
export function signTx(account: Account, chainId: bigint, nonce: bigint, req: TxRequest, gasPrice: bigint = GAS_PRICE): Transaction {
  const signer = new Wallet(hexToBytes(account.privateKey))
  let data = new Uint8Array(0)
  if (req.kind === 'call') data = new TextEncoder().encode(req.functionName ?? '')
  if (req.kind === 'stake') data = new Uint8Array(4) // lock duration in days, u32 LE: none
  if (req.kind === 'delegate') data = parseAddress(req.validator ?? '')
  if (req.kind === 'unstake') {
    if (req.value !== 0n) throw new Error('An unstake carries no value; name the part to take as its amount')
    data = req.amount === undefined ? new TextEncoder().encode('withdraw_all') : partialUnstakeData(req.amount)
  }
  const tx = new Transaction(
    chainId, nonce, signer.address, parseAddress(req.to), req.value, data,
    gasLimitFor(req.kind), gasPrice, KINDS[req.kind],
  )
  return signer.signTransaction(tx)
}

/**
 * Sign locally, submit the signed bytes to the node, return the tx hash.
 * `gasPrice` is the one the user was shown; without it, the node is asked.
 */
export async function sendTx(network: Network, account: Account, req: TxRequest, gasPrice?: bigint): Promise<string> {
  if (network.chainId === null) throw new Error(`${network.name} is not live yet`)
  const price = gasPrice ?? await fetchGasPrice(network)
  const { nonce } = await rpc<{ nonce: number | string }>(network, 'thunder_getNonce', { address: account.address })
  const tx = signTx(account, network.chainId, BigInt(nonce), req, price)
  const res = await rpc<{ tx_hash: string }>(network, 'thunder_sendTransaction', { data: bytesToHex(tx.serialize()) })
  return res.tx_hash
}

// ── Waiting transactions: speed up ─────────────────────────────────────────

/** A transaction of this account still in the node's mempool. */
export interface PendingTx {
  hash: string
  to: string
  value: bigint
  nonce: bigint
  /** The node's name for it: Transfer, ContractCall, Stake, Unstake… */
  kind: string
  gasLimit: bigint
  gasPrice: bigint
  data: Uint8Array
}

const NODE_KINDS: Record<string, TransactionKind> = {
  Transfer: TransactionKind.Transfer,
  ContractDeploy: TransactionKind.ContractDeploy,
  ContractCall: TransactionKind.ContractCall,
  Stake: TransactionKind.Stake,
  Unstake: TransactionKind.Unstake,
}

interface PendingResponse {
  transactions?: {
    hash: string; to: string; value: string | number; nonce: string | number; kind: string
    gas_limit: string | number; gas_price: string | number; data?: string
  }[]
  replace_bump_percent?: number
}

/** This account's waiting transactions, in nonce order. */
export async function fetchPending(network: Network, address: string): Promise<PendingTx[]> {
  const res = await rpc<PendingResponse>(network, 'thunder_getPendingTransactions', { address })
  return (res.transactions ?? []).map(t => ({
    hash: t.hash,
    to: t.to,
    value: BigInt(t.value),
    nonce: BigInt(t.nonce),
    kind: t.kind,
    gasLimit: BigInt(t.gas_limit),
    gasPrice: BigInt(t.gas_price),
    data: hexToBytes((t.data ?? '0x').replace(/^0x/, '')),
  }))
}

/** The gas price a replacement of a transaction priced `old` must offer:
 *  10% more (the node's rule, at least 1 more), and no less than the
 *  price the node asks for now. */
export function speedUpPrice(old: bigint, current: bigint): bigint {
  let bumped = old + (old * 10n) / 100n
  if (bumped <= old) bumped = old + 1n
  return bumped > current ? bumped : current
}

/** Sign the same transaction again, same nonce, at `gasPrice`, and submit
 *  it: the node keeps whichever pays more, so this one runs instead. */
export async function speedUp(network: Network, account: Account, tx: PendingTx, gasPrice: bigint): Promise<string> {
  if (network.chainId === null) throw new Error(`${network.name} is not live yet`)
  const kind = NODE_KINDS[tx.kind]
  if (kind === undefined) throw new Error(`A ${tx.kind} transaction cannot be sped up`)
  const signer = new Wallet(hexToBytes(account.privateKey))
  const replacement = new Transaction(
    network.chainId, tx.nonce, signer.address, parseAddress(tx.to), tx.value, tx.data,
    tx.gasLimit, gasPrice, kind,
  )
  const signed = signer.signTransaction(replacement)
  const res = await rpc<{ tx_hash: string }>(network, 'thunder_sendTransaction', { data: bytesToHex(signed.serialize()) })
  return res.tx_hash
}

// ── Staking and delegation ─────────────────────────────────────────────────

export interface ValidatorInfo {
  address: string
  /** Its own stake and what is delegated to it: its vote. nano-THDR. */
  stake: bigint
  delegated: bigint
  /** Votes in the current epoch. */
  inCommittee: boolean
}

export interface StakingInfo {
  validators: ValidatorInfo[]
  /** This account's own stake (as a validator). */
  ownStake: bigint
  /** Whom this account delegates to, and what its shares are worth now. */
  delegation: { validator: string; amount: bigint } | null
  /** Unstaked coins of this account not paid out yet. */
  unbonding: { amount: bigint; releaseEpoch: number }[]
  epoch: number
  commissionPercent: number
  slashPercent: number
  unbondingEpochs: number
  minStake: bigint
  /** The StakingPool contract, which every staking transaction goes to. */
  pool: string
  /** The most of all stake a delegation may lift a validator to, when the
   *  network enforces it now (enough validators); null otherwise. */
  shareCapPercent: number | null
  /** Whether an unstake may take only part (the rest stays staked). */
  partialUnstake: boolean
}

/** Why the node would refuse unstaking `amount` of what this account has
 *  staked or delegated; null when it would take it. */
export function partialUnstakeProblem(info: Pick<StakingInfo, 'delegation' | 'ownStake' | 'minStake'>, amount: bigint): string | null {
  if (amount <= 0n) return 'Enter an amount to unstake.'
  if (info.delegation) {
    return amount > info.delegation.amount ? 'That is more than your delegation is worth.' : null
  }
  if (amount > info.ownStake) return 'That is more than you have staked.'
  const left = info.ownStake - amount
  if (left > 0n && left < info.minStake) {
    return 'What is left would be below the minimum stake; unstake all of it instead, or less.'
  }
  return null
}

/** All stake voting: the validators' own stake and what is delegated to them. */
export const totalStake = (validators: ValidatorInfo[]) => validators.reduce((sum, v) => sum + v.stake, 0n)

/** A validator's share of all stake, in percent, after `extra` more is
 *  delegated to it. */
export function shareAfter(validators: ValidatorInfo[], validator: string, extra = 0n): number {
  const v = validators.find(x => sameAddress(x.address, validator))
  const total = totalStake(validators) + extra
  if (!v || total === 0n) return 0
  return Number(((v.stake + extra) * 10_000n) / total) / 100
}

/** Whether the node would refuse delegating `amount` to `validator`: the
 *  same rule as the node, weight·100 > (total + amount)·cap. */
export function exceedsShareCap(info: Pick<StakingInfo, 'validators' | 'shareCapPercent'>, validator: string, amount: bigint): boolean {
  if (info.shareCapPercent === null) return false
  const v = info.validators.find(x => sameAddress(x.address, validator))
  if (!v) return false
  return (v.stake + amount) * 100n > (totalStake(info.validators) + amount) * BigInt(info.shareCapPercent)
}

interface ValidatorsResponse {
  validators?: { address: string; stake: number | string; delegated?: number | string; in_committee?: boolean }[]
  unbonding?: { address: string; amount: number | string; release_epoch: number }[]
  epoch?: number
}

interface SystemInfoResponse {
  validator_share_cap?: { percent: number; min_validators: number; applies: boolean } | null
  partial_unstake?: boolean
  params?: {
    min_stake?: number | string
    slash_percent?: number
    unbonding_epochs?: number
    delegation_commission_percent?: number
  }
  system_contracts?: { StakingPool?: string }
}

interface DelegationResponse {
  delegation?: { validator: string; amount: number | string } | null
  commission_percent?: number
}

const sameAddress = (a: string, b: string) => a.toLowerCase() === b.toLowerCase()

/** Everything the staking page shows, for `address`. */
export async function fetchStaking(network: Network, address: string): Promise<StakingInfo> {
  const [vals, info, mine] = await Promise.all([
    rpc<ValidatorsResponse>(network, 'thunder_getValidators'),
    rpc<SystemInfoResponse>(network, 'thunder_getSystemInfo'),
    rpc<DelegationResponse>(network, 'thunder_getDelegation', { address }),
  ])
  const validators: ValidatorInfo[] = (vals.validators ?? []).map(v => ({
    address: v.address,
    stake: BigInt(v.stake),
    delegated: BigInt(v.delegated ?? 0),
    inCommittee: v.in_committee ?? false,
  }))
  const me = validators.find(v => sameAddress(v.address, address))
  const p = info.params ?? {}
  return {
    validators,
    ownStake: me ? me.stake - me.delegated : 0n,
    delegation: mine.delegation
      ? { validator: mine.delegation.validator, amount: BigInt(mine.delegation.amount) }
      : null,
    unbonding: (vals.unbonding ?? [])
      .filter(u => sameAddress(u.address, address))
      .map(u => ({ amount: BigInt(u.amount), releaseEpoch: u.release_epoch })),
    epoch: vals.epoch ?? 0,
    commissionPercent: mine.commission_percent ?? p.delegation_commission_percent ?? 0,
    slashPercent: p.slash_percent ?? 0,
    unbondingEpochs: p.unbonding_epochs ?? 0,
    minStake: BigInt(p.min_stake ?? 0),
    pool: info.system_contracts?.StakingPool ?? '',
    shareCapPercent: info.validator_share_cap?.applies ? info.validator_share_cap.percent : null,
    partialUnstake: info.partial_unstake === true,
  }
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
  /** success, failed, or unknown for transactions from before nodes kept
   *  outcomes. A failed transaction still cost its fee. */
  status: 'success' | 'failed' | 'unknown'
  nonce: number | null
  gas_limit: bigint | null
  gas_price: bigint | null
  /** Known only where the node recorded how the transaction ran. */
  gas_used: bigint | null
  /** nano-THDR actually paid; null where the node did not record it. */
  fee: bigint | null
  /** Why a failed transaction was rolled back. */
  error: string | null
  /** The address a ContractDeploy created. */
  contract_address: string | null
}

/** The most the node returns for one address. */
export const MAX_HISTORY = 100

const optionalBig = (v: string | number | null | undefined) => (v == null ? null : BigInt(v))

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
    status: tx.status === 'success' || tx.status === 'failed' ? tx.status : 'unknown',
    nonce: tx.nonce == null ? null : Number(tx.nonce),
    gas_limit: optionalBig(tx.gas_limit),
    gas_price: optionalBig(tx.gas_price),
    gas_used: optionalBig(tx.gas_used),
    fee: optionalBig(tx.fee),
    error: tx.error == null ? null : String(tx.error),
    contract_address: tx.contract_address == null ? null : String(tx.contract_address),
  }))
}
