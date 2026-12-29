import { localKv, sessionKv } from './kv'
import { parseAddress, type TxRequest } from './chain'

/** Messages between the content script, the background worker and the approval window. */
export const DAPP_REQUEST = 'THUNDER_DAPP_REQUEST'
export const DAPP_RESULT = 'THUNDER_DAPP_RESULT'

/** Transaction a site asks for; amounts are strings so they survive messaging. */
export interface DappTx {
  to: string
  /** nano-THDR, decimal */
  value: string
  functionName?: string
}

export interface PendingRequest {
  id: string
  origin: string
  /** Where to deliver the answer. documentId stops a page that navigated away
   *  (possibly to another site) from receiving it. */
  tabId: number
  documentId?: string
  pageRequestId: string
  windowId?: number
  kind: 'connect' | 'transaction'
  tx?: DappTx
  /** The user approved and the transaction is being signed and submitted. */
  approved?: boolean
}

const U64_MAX = 2n ** 64n - 1n

/** Validate untrusted transaction parameters from a web page. */
export function parseDappTx(params: unknown): DappTx {
  const raw = Array.isArray(params) ? params[0] : params
  if (typeof raw !== 'object' || raw === null) throw new Error('Invalid transaction parameters')
  const { to, value = '0', function: fn } = raw as Record<string, unknown>
  if (typeof to !== 'string') throw new Error('"to" must be an address')
  parseAddress(to)
  if (typeof value !== 'string' || !/^\d{1,20}$/.test(value) || BigInt(value) > U64_MAX) {
    throw new Error('"value" must be a decimal string in nano-THDR')
  }
  if (fn === undefined) {
    if (BigInt(value) === 0n) throw new Error('"value" must be greater than zero')
    return { to, value }
  }
  if (typeof fn !== 'string' || !/^[A-Za-z][A-Za-z0-9_]{0,63}$/.test(fn)) {
    throw new Error('"function" must be a contract function name')
  }
  return { to, value, functionName: fn }
}

export const toTxRequest = (tx: DappTx): TxRequest => ({
  kind: tx.functionName ? 'call' : 'transfer',
  to: tx.to,
  value: BigInt(tx.value),
  functionName: tx.functionName,
})

// ── Connected sites: origin → the one address it may see ────────────────────

const PERMISSIONS_KEY = 'thunder_connected_sites'

export async function connectedAddress(origin: string): Promise<string | undefined> {
  const sites = (await localKv.get<Record<string, string>>(PERMISSIONS_KEY)) ?? {}
  return Object.hasOwn(sites, origin) ? sites[origin] : undefined
}

export async function connectSite(origin: string, address: string): Promise<void> {
  const sites = (await localKv.get<Record<string, string>>(PERMISSIONS_KEY)) ?? {}
  await localKv.set(PERMISSIONS_KEY, { ...sites, [origin]: address })
}

/** Every connected site and the address it sees, sorted by origin. */
export async function connectedSites(): Promise<{ origin: string; address: string }[]> {
  const sites = (await localKv.get<Record<string, string>>(PERMISSIONS_KEY)) ?? {}
  return Object.entries(sites)
    .map(([origin, address]) => ({ origin, address }))
    .sort((a, b) => a.origin.localeCompare(b.origin))
}

/** Forget one site: it has to ask to connect again. */
export async function disconnectSite(origin: string): Promise<void> {
  const sites = (await localKv.get<Record<string, string>>(PERMISSIONS_KEY)) ?? {}
  await localKv.set(PERMISSIONS_KEY, Object.fromEntries(Object.entries(sites).filter(([o]) => o !== origin)))
}

/** Forget every site connected to an address (when the account is removed). */
export async function disconnectAddress(address: string): Promise<void> {
  const sites = (await localKv.get<Record<string, string>>(PERMISSIONS_KEY)) ?? {}
  await localKv.set(PERMISSIONS_KEY, Object.fromEntries(Object.entries(sites).filter(([, a]) => a !== address)))
}

// ── Requests waiting for the user ───────────────────────────────────────────

const PENDING_KEY = 'thunder_pending'

export const allPending = async () => (await sessionKv.get<PendingRequest[]>(PENDING_KEY)) ?? []
export const getPending = async (id: string) => (await allPending()).find(p => p.id === id)
export const savePending = async (req: PendingRequest) =>
  sessionKv.set(PENDING_KEY, [...(await allPending()).filter(p => p.id !== req.id), req])

/** Remove a request and deliver its answer to the page that asked. */
export async function settle(req: PendingRequest, answer: { result: unknown } | { error: string }): Promise<void> {
  await sessionKv.set(PENDING_KEY, (await allPending()).filter(p => p.id !== req.id))
  try {
    await chrome.tabs.sendMessage(
      req.tabId,
      { type: DAPP_RESULT, id: req.pageRequestId, ...answer },
      req.documentId ? { documentId: req.documentId } : { frameId: 0 },
    )
  } catch {
    // The page was closed or navigated away; nobody is left to tell.
  }
}
