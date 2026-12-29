// Relays requests between the page and the background worker. The page is
// untrusted: everything is validated in background.ts.
// This file must not import anything: content scripts are not ES modules.

const post = (message: object) => window.postMessage(message, window.location.origin)

window.addEventListener('message', event => {
  if (event.source !== window || event.data?.type !== 'THUNDER_REQUEST') return
  const { id, method, params } = event.data
  chrome.runtime.sendMessage({ type: 'THUNDER_DAPP_REQUEST', id, method, params }).then(
    answer => {
      // { pending: true } means the user is deciding; the answer arrives below.
      if (!answer?.pending) post({ type: 'THUNDER_RESPONSE', id, result: answer?.result, error: answer?.error })
    },
    () => post({ type: 'THUNDER_RESPONSE', id, error: 'Thunder Wallet is unavailable; reload the page' }),
  )
})

chrome.runtime.onMessage.addListener(msg => {
  if (msg?.type !== 'THUNDER_DAPP_RESULT') return
  post({ type: 'THUNDER_RESPONSE', id: msg.id, result: msg.result, error: msg.error })
})
