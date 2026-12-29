/**
 * Key-value storage. In the extension this is chrome.storage; on the Vite dev
 * page it falls back to localStorage (persistent) and memory (session).
 */
export interface Kv {
  get<T>(key: string): Promise<T | undefined>
  set(key: string, value: unknown): Promise<void>
  remove(key: string): Promise<void>
}

const area = (name: 'local' | 'session') =>
  typeof chrome !== 'undefined' && chrome.storage ? chrome.storage[name] : undefined

function chromeKv(name: 'local' | 'session'): Kv | undefined {
  const store = area(name)
  if (!store) return undefined
  return {
    async get<T>(key: string) {
      return (await store.get(key))[key] as T | undefined
    },
    async set(key, value) {
      await store.set({ [key]: value })
    },
    async remove(key) {
      await store.remove(key)
    },
  }
}

const webLocal: Kv = {
  async get<T>(key: string) {
    const raw = localStorage.getItem(key)
    return raw === null ? undefined : (JSON.parse(raw) as T)
  },
  async set(key, value) {
    localStorage.setItem(key, JSON.stringify(value))
  },
  async remove(key) {
    localStorage.removeItem(key)
  },
}

const memory = new Map<string, unknown>()
const memoryKv: Kv = {
  async get<T>(key: string) {
    return memory.get(key) as T | undefined
  },
  async set(key, value) {
    memory.set(key, value)
  },
  async remove(key) {
    memory.delete(key)
  },
}

/** Persistent storage. Never put unencrypted secrets here. */
export const localKv: Kv = chromeKv('local') ?? webLocal
/** Memory-only storage: cleared when the browser closes, hidden from web pages. */
export const sessionKv: Kv = chromeKv('session') ?? memoryKv
