import { beforeEach, describe, expect, it, vi } from 'vitest'

type Json = Record<string, unknown>
type Listener = (msg: unknown, sender: unknown, reply: (answer: unknown) => void) => boolean

const ADDRESS = '0x' + '11'.repeat(32)
const TO = '0x' + 'ab'.repeat(32)
const SITE = 'https://dapp.example'

let local: Json, session: Json, onMessage: Listener, onRemoved: (id: number) => void
let sent: { tabId: number; msg: Json; options: Json }[]
let windows: string[]

const area = (data: () => Json) => ({
  get: async (key: string) => (key in data() ? { [key]: structuredClone(data()[key]) } : {}),
  set: async (values: Json) => void Object.assign(data(), structuredClone(values)),
  remove: async (key: string) => void delete data()[key],
  setAccessLevel: async () => {},
})

beforeEach(async () => {
  local = {}
  session = { thunder_unlocked: { key: '00'.repeat(32), expiresAt: Date.now() + 60_000 } }
  sent = []
  windows = []
  vi.stubGlobal('chrome', {
    storage: { local: area(() => local), session: area(() => session) },
    alarms: { create: () => {}, onAlarm: { addListener: () => {} } },
    runtime: { id: 'self', onMessage: { addListener: (l: Listener) => (onMessage = l) } },
    windows: {
      create: async ({ url }: { url: string }) => ({ id: windows.push(url) }),
      update: async () => {},
      onRemoved: { addListener: (l: (id: number) => void) => (onRemoved = l) },
    },
    tabs: { sendMessage: async (tabId: number, msg: Json, options: Json) => void sent.push({ tabId, msg, options }) },
  })
  vi.resetModules()
  await import('../background')
})

let nextId = 0
const ask = (method: string, params?: unknown, sender: Json = {}) =>
  new Promise<Json>(resolve => {
    const handled = onMessage(
      { type: 'THUNDER_DAPP_REQUEST', id: `r${nextId++}`, method, params },
      { id: 'self', origin: SITE, tab: { id: 5 }, documentId: 'doc', ...sender },
      answer => resolve(answer as Json),
    )
    if (!handled) resolve({ ignored: true })
  })
const connect = () => (local.thunder_connected_sites = { [SITE]: ADDRESS })

describe('dApp requests', () => {
  it('tells an unknown site nothing', async () => {
    expect(await ask('thunder_accounts')).toEqual({ result: [] })
    expect(await ask('thunder_sendTransaction', { to: TO, value: '1' })).toHaveProperty('error')
    expect(windows).toHaveLength(0)
  })

  it('shows the address only to the connected origin, and only while unlocked', async () => {
    connect()
    expect(await ask('thunder_accounts')).toEqual({ result: [ADDRESS] })
    expect(await ask('thunder_accounts', undefined, { origin: 'https://evil.example' })).toEqual({ result: [] })
    session = {}
    expect(await ask('thunder_accounts')).toEqual({ result: [] })
  })

  it('never answers a transaction itself: it waits for the approval window', async () => {
    connect()
    expect(await ask('thunder_sendTransaction', { to: TO, value: '1' })).toEqual({ pending: true })
    expect(windows).toHaveLength(1)
    expect(sent).toHaveLength(0)
    onRemoved(1)
    await vi.waitFor(() => expect(sent).toHaveLength(1))
    expect(sent[0]).toMatchObject({ tabId: 5, options: { documentId: 'doc' }, msg: { error: 'User rejected the request' } })
    expect(session.thunder_pending).toEqual([])
  })

  it('opens one window per site even in a burst', async () => {
    const answers = await Promise.all([1, 2, 3].map(() => ask('thunder_requestAccounts')))
    expect(answers.filter(a => a.pending)).toHaveLength(1)
    expect(windows).toHaveLength(1)
  })

  it('rejects bad parameters, removed eth_ methods and foreign senders', async () => {
    connect()
    expect(await ask('thunder_sendTransaction', { to: '0x1', value: '1' })).toHaveProperty('error')
    expect(await ask('eth_sendTransaction', [{ to: TO, value: '1' }])).toEqual({ error: 'Unsupported method' })
    expect(await ask('thunder_accounts', undefined, { origin: 'null' })).toEqual({ error: 'Unsupported page' })
    expect(await ask('thunder_accounts', undefined, { id: 'other-extension' })).toEqual({ ignored: true })
    expect(windows).toHaveLength(0)
  })
})
