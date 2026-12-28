// The ThunderScan API (applications/website/backend). Set VITE_THUNDERSCAN_API
// at build time to publish the explorer anywhere but this machine.
export const API_BASE: string = (import.meta.env.VITE_THUNDERSCAN_API || 'http://127.0.0.1:5050').replace(/\/+$/, '')

export class ApiError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

/** GET or POST to the API. Errors carry the HTTP status: 404 means "not
 *  found", 503 that the node cannot be reached. */
export async function api<T>(path: string, init?: RequestInit): Promise<T> {
  let res: Response
  try {
    res = await fetch(API_BASE + path, init)
  } catch {
    throw new ApiError(0, 'The ThunderScan API cannot be reached')
  }
  const body = await res.json().catch(() => ({}))
  if (!res.ok) throw new ApiError(res.status, body?.error || `Request failed (${res.status})`)
  return body as T
}

export const NANO_PER_THDR = 1_000_000_000n

/** Exact integer from an amount as the API sends it: a decimal string, or a
 *  number for small values. */
export function toNano(value: string | number | bigint | null | undefined): bigint {
  if (value === null || value === undefined || value === '') return 0n
  if (typeof value === 'bigint') return value
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value)) throw new Error(`inexact amount ${value}`)
    return BigInt(value)
  }
  if (!/^\d+$/.test(value)) throw new Error(`invalid amount ${value}`)
  return BigInt(value)
}

/** nano-THDR as THDR with thousands separators, without rounding through a
 *  float: 18446744073709551615 → "18,446,744,073.709551615". */
export function formatTHDR(value: string | number | bigint | null | undefined, maxDecimals = 9): string {
  let nano: bigint
  try {
    nano = toNano(value)
  } catch {
    return '?'
  }
  const whole = (nano / NANO_PER_THDR).toString().replace(/\B(?=(\d{3})+(?!\d))/g, ',')
  const fraction = (nano % NANO_PER_THDR).toString().padStart(9, '0').slice(0, maxDecimals).replace(/0+$/, '')
  return fraction ? `${whole}.${fraction}` : whole
}

/** 0x followed by 64 hex characters: an address or a hash. */
export const isHex32 = (s: string) => /^0x[0-9a-fA-F]{64}$/.test(s)
