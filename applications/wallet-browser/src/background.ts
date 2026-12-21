import {
  DAPP_REQUEST, allPending, connectedAddress, getPending, parseDappTx, savePending, settle, type DappTx,
} from './lib/dapp'
import { isUnlocked } from './lib/vault'

// The worker never touches private keys: it checks permissions and opens an
// approval window, and that window signs after the user agrees.

// Content scripts run inside web pages and have no business reading our storage.
void chrome.storage.local.setAccessLevel?.({ accessLevel: 'TRUSTED_CONTEXTS' })

// Wipe the unlocked key once the auto-lock deadline has passed, even with no
// wallet window open.
chrome.alarms.create('auto-lock', { periodInMinutes: 1 })
chrome.alarms.onAlarm.addListener(() => void isUnlocked())

interface DappMessage {
  type: typeof DAPP_REQUEST
  id: string
  method: string
  params?: unknown
}

type Answer = { result: unknown } | { error: string } | { pending: true }

async function openApproval(
  msg: DappMessage, sender: chrome.runtime.MessageSender, origin: string, tx?: DappTx,
): Promise<Answer> {
  const open = (await allPending()).find(p => p.origin === origin)
  if (open) {
    if (open.windowId !== undefined) await chrome.windows.update(open.windowId, { focused: true }).catch(() => {})
    return { error: 'This site already has a request waiting for approval' }
  }
  const request = {
    id: crypto.randomUUID(),
    origin,
    tabId: sender.tab!.id!,
    documentId: sender.documentId,
    pageRequestId: msg.id,
    kind: tx ? ('transaction' as const) : ('connect' as const),
    tx,
  }
  // Saved before the window opens so the window always finds it.
  await savePending(request)
  try {
    const win = await chrome.windows.create({
      url: `index.html?approve=${request.id}`, type: 'popup', width: 376, height: 640,
    })
    // Skip if the user already answered, or the request would come back to life.
    if (await getPending(request.id)) await savePending({ ...request, windowId: win?.id })
  } catch {
    await settle(request, { error: 'Could not open the approval window' })
  }
  return { pending: true }
}

async function handle(msg: DappMessage, sender: chrome.runtime.MessageSender): Promise<Answer> {
  // Browser-supplied, so a page cannot claim to be another site.
  const origin = sender.origin
  if (!origin || !/^https?:\/\//.test(origin) || sender.tab?.id === undefined || typeof msg.id !== 'string') {
    return { error: 'Unsupported page' }
  }
  const address = await connectedAddress(origin)

  switch (msg.method) {
    case 'thunder_accounts':
      return { result: address && (await isUnlocked()) ? [address] : [] }
    case 'thunder_requestAccounts':
      if (address && (await isUnlocked())) return { result: [address] }
      return openApproval(msg, sender, origin)
    case 'thunder_sendTransaction': {
      if (!address) return { error: 'Connect the wallet first with thunder_requestAccounts' }
      return openApproval(msg, sender, origin, parseDappTx(msg.params))
    }
    default:
      return { error: 'Unsupported method' }
  }
}

// One at a time: "one pending request per origin" must hold under bursts.
let queue: Promise<unknown> = Promise.resolve()
const enqueue = <T>(job: () => Promise<T>): Promise<T> => {
  const run = queue.then(job)
  queue = run.catch(() => {})
  return run
}

chrome.runtime.onMessage.addListener((msg: DappMessage, sender, sendResponse) => {
  if (sender.id !== chrome.runtime.id || msg?.type !== DAPP_REQUEST) return false
  enqueue(() => handle(msg, sender)).then(
    sendResponse,
    err => sendResponse({ error: err instanceof Error ? err.message : 'Request failed' }),
  )
  return true // answered asynchronously
})

// Closing the approval window is a rejection.
chrome.windows.onRemoved.addListener(windowId => {
  void enqueue(async () => {
    const req = (await allPending()).find(p => p.windowId === windowId)
    if (!req) return
    await settle(req, {
      error: req.approved ? 'Window closed while sending; the transaction may have been submitted' : 'User rejected the request',
    })
  })
})
