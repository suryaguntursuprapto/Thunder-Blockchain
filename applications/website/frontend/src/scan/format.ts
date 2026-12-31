import { ApiError } from '../lib/api'
import type { Tx } from './types'

export const NETWORK_BASE = '/thunderscan/testnet'

export const paths = {
  home: NETWORK_BASE,
  blocks: (before?: number) => `${NETWORK_BASE}/blocks${before !== undefined ? `?before=${before}` : ''}`,
  txs: (before?: number) => `${NETWORK_BASE}/txs${before !== undefined ? `?before=${before}` : ''}`,
  block: (height: number) => `${NETWORK_BASE}/block/${height}`,
  tx: (hash: string) => `${NETWORK_BASE}/tx/${hash}`,
  address: (address: string) => `${NETWORK_BASE}/address/${address}`,
  validators: `${NETWORK_BASE}/validators`,
  developers: `${NETWORK_BASE}/developers`,
}

/** 0xabcd…1234 */
export function short(hex: string | null | undefined, head = 6, tail = 4): string {
  if (!hex) return '—'
  return hex.length > head + tail + 2 ? `${hex.slice(0, head)}…${hex.slice(-tail)}` : hex
}

/** 12,345 */
export const count = (n: number | bigint | null | undefined) => (n === null || n === undefined ? '—' : n.toLocaleString('en-US'))

export function timeAgo(ts: number, now = Date.now() / 1000): string {
  const s = Math.max(0, Math.floor(now - ts))
  if (s < 60) return `${s}s ago`
  const m = Math.floor(s / 60)
  if (m < 60) return `${m} min ago`
  const h = Math.floor(m / 60)
  if (h < 24) return `${h} hr${h === 1 ? '' : 's'} ago`
  const d = Math.floor(h / 24)
  return `${d} day${d === 1 ? '' : 's'} ago`
}

/** 4.2s, 58.5 min, 3.1 h: a span of time in the unit that reads best. */
export function span(seconds: number): string {
  if (seconds < 120) return `${seconds.toFixed(1)}s`
  if (seconds < 7200) return `${(seconds / 60).toFixed(1)} min`
  return `${(seconds / 3600).toFixed(1)} h`
}

/** nano-THDR as a short THDR figure for tight spaces: 200M, 1.25K, 12.5. */
export function compactTHDR(nano: string | bigint): string {
  const whole = Number(BigInt(nano) / 1_000_000_000n)
  return new Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 2 }).format(whole)
}

export const fullDate = (ts: number) =>
  new Date(ts * 1000).toLocaleString('en-US', {
    timeZone: 'UTC', month: 'short', day: 'numeric', year: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
  }) + ' UTC'

/** The genesis block's time comes from the genesis file, not from when the
 *  network started, so "2 years ago" would mislead: it gets a date. */
export function when(height: number | null | undefined, ts: number | null | undefined): string {
  if (!ts) return 'Pending'
  if (height === 0) return 'Genesis · ' + new Date(ts * 1000).toLocaleDateString('en-US', { timeZone: 'UTC', month: 'short', day: 'numeric', year: 'numeric' })
  return timeAgo(ts)
}

const KIND_LABEL: Record<string, string> = {
  Transfer: 'Transfer',
  ContractCall: 'Contract call',
  ContractDeploy: 'Deploy',
  Stake: 'Stake',
  Delegate: 'Delegate',
  Unstake: 'Unstake',
  Undelegate: 'Undelegate',
  SystemReward: 'Block reward',
  StakeRelease: 'Stake released',
}
export const kindLabel = (kind: string) => KIND_LABEL[kind] ?? kind
/** The node calls a delegation a Stake that names a validator. */
export const txKind = (tx: Pick<Tx, 'kind' | 'delegate_to' | 'undelegated_from'>) =>
  tx.kind === 'Stake' && tx.delegate_to ? 'Delegate'
    : tx.kind === 'Unstake' && tx.undelegated_from ? 'Undelegate'
      : tx.kind
/** Where a transaction goes: the contract it created, the validator it delegates to, or its recipient. */
export const txTarget = (tx: Pick<Tx, 'kind' | 'delegate_to' | 'undelegated_from' | 'contract_address' | 'to'>) =>
  tx.kind === 'ContractDeploy' ? tx.contract_address
    : txKind(tx) === 'Delegate' ? tx.delegate_to!
      : txKind(tx) === 'Undelegate' ? tx.undelegated_from!
        : tx.to
/** Made by the chain itself (rewards, unbonded stake paid out), not by a user. */
export const isSystemKind = (kind: string) => kind === 'SystemReward' || kind === 'StakeRelease'
/** Left out of transaction lists: one in every block. A stake release is
 *  rare and is someone's coins coming back, so lists show it. */
export const isBlockReward = (kind: string) => kind === 'SystemReward'

export function errorText(err: unknown, notFound = 'Not found.'): string {
  if (err instanceof ApiError) {
    if (err.status === 404) return notFound
    if (err.status === 503) return 'The Thunder node is not responding. Try again shortly.'
    if (err.status === 0) return 'ThunderScan cannot reach its API.'
    return err.message
  }
  return err instanceof Error ? err.message : 'Something went wrong.'
}

/** Two colours from an address, so addresses are told apart at a glance. */
export function avatarGradient(address: string): string {
  const hex = address.replace(/^0x/, '')
  const a = parseInt(hex.slice(0, 4) || '0', 16) % 360
  const b = (a + 50 + (parseInt(hex.slice(4, 6) || '0', 16) % 90)) % 360
  return `linear-gradient(135deg, hsl(${a} 80% 60%), hsl(${b} 75% 45%))`
}

/** A page cursor from ?before=, or undefined for the newest page. */
export function beforeParam(search: URLSearchParams): number | undefined {
  const v = search.get('before')
  return v !== null && /^\d+$/.test(v) ? Number(v) : undefined
}
