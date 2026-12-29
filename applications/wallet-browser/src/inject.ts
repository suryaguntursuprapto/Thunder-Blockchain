// Runs in the page itself and exposes window.thunder. Holds no secrets.
// This file must not import anything: it is loaded as a classic script.

const provider = Object.freeze({
  isThunder: true,
  /**
   * Methods: thunder_requestAccounts, thunder_accounts, and
   * thunder_sendTransaction with { to, value: "<nano-THDR>", function?: "<name>" }.
   */
  request({ method, params }: { method: string; params?: unknown }): Promise<unknown> {
    return new Promise((resolve, reject) => {
      const id = crypto.randomUUID?.() ?? `${Date.now()}-${Math.random()}`
      const listener = (event: MessageEvent) => {
        if (event.source !== window || event.data?.type !== 'THUNDER_RESPONSE' || event.data.id !== id) return
        window.removeEventListener('message', listener)
        if (event.data.error) reject(new Error(event.data.error))
        else resolve(event.data.result)
      }
      window.addEventListener('message', listener)
      window.postMessage({ type: 'THUNDER_REQUEST', id, method, params }, window.location.origin)
    })
  },
})

Object.defineProperty(window, 'thunder', { value: provider, configurable: true })
