import { useEffect, useState } from 'react'
import { formatAmount } from './lib/amount'
import { TESTNET, loadTestnet, maxFee, sendTx } from './lib/chain'
import { connectSite, connectedAddress, getPending, savePending, settle, toTxRequest, type PendingRequest } from './lib/dapp'
import type { Account } from './lib/keys'

const row = { marginBottom: 16, overflowWrap: 'anywhere' as const }
const label = { display: 'block', fontSize: 12, color: 'var(--text-secondary)', marginBottom: 4 }

/** The window opened by background.ts when a site asks for something. */
export default function Approval({ id, accounts }: { id: string; accounts: Account[] }) {
  const [request, setRequest] = useState<PendingRequest | null | undefined>(undefined)
  const [account, setAccount] = useState<Account | undefined>(accounts[0])
  const [busy, setBusy] = useState(false)
  // The node chosen in Settings; the chain id stays pinned whichever it is.
  const [network, setNetwork] = useState(TESTNET)
  useEffect(() => { void loadTestnet().then(setNetwork) }, [])

  useEffect(() => {
    void (async () => {
      const req = await getPending(id)
      if (req?.kind === 'transaction') {
        // Always sign with the account this site was connected to.
        const address = await connectedAddress(req.origin)
        setAccount(accounts.find(a => a.address === address))
      }
      setRequest(req ?? null)
    })()
  }, [id, accounts])

  if (request === undefined) return null
  if (request === null) {
    return <div className="app-container" style={{ padding: 24 }}>This request is no longer waiting for approval.</div>
  }

  const answer = async (result: { result: unknown } | { error: string }) => {
    await settle(request, result)
    window.close()
  }

  const approve = async () => {
    if (!account) return
    setBusy(true)
    if (!request.tx) {
      await connectSite(request.origin, account.address)
      return answer({ result: [account.address] })
    }
    // From here on, closing the window can no longer promise a rejection.
    await savePending({ ...((await getPending(id)) ?? request), approved: true })
    try {
      await answer({ result: await sendTx(await loadTestnet(), account, toTxRequest(request.tx)) })
    } catch (err) {
      await answer({ error: err instanceof Error ? err.message : 'Transaction failed' })
    }
  }

  const tx = request.tx && toTxRequest(request.tx)
  return (
    <div className="app-container" style={{ padding: 24, display: 'flex', flexDirection: 'column' }}>
      <h2 style={{ marginBottom: 24 }}>{tx ? 'Approve transaction' : 'Connect to this site?'}</h2>
      <div style={{ flex: 1, overflowY: 'auto' }}>
        <div style={row}><span style={label}>Site</span><strong>{request.origin}</strong></div>
        {tx ? (
          <>
            <div style={row}><span style={label}>Action</span>{tx.functionName ? `Run contract function "${tx.functionName}"` : 'Send THDR'}</div>
            <div style={row}><span style={label}>To</span>{tx.to}</div>
            <div style={row}><span style={label}>Amount</span>{formatAmount(tx.value)} THDR</div>
            <div style={row}><span style={label}>Network fee, at most</span>{formatAmount(maxFee(tx.kind))} THDR on {network.name}</div>
            <div style={row}><span style={label}>From</span>{account?.address ?? 'The connected account is no longer in this wallet.'}</div>
          </>
        ) : (
          <>
            <div style={row}>
              <label style={label} htmlFor="account">Account</label>
              <select
                id="account" className="input-field" style={{ width: '100%' }} value={account?.address}
                onChange={e => setAccount(accounts.find(a => a.address === e.target.value))}
              >
                {accounts.map((a, i) => (
                  <option key={a.address} value={a.address}>Account {i + 1} ({a.address.slice(0, 8)}...{a.address.slice(-6)})</option>
                ))}
              </select>
            </div>
            <p style={{ color: 'var(--text-secondary)', fontSize: 14 }}>
              The site will see this address and can ask you to approve transactions. It cannot send anything by itself.
            </p>
          </>
        )}
      </div>
      <div style={{ display: 'flex', gap: 12, marginTop: 16 }}>
        <button className="btn-outline" style={{ flex: 1 }} disabled={busy} onClick={() => answer({ error: 'User rejected the request' })}>Reject</button>
        <button className="btn-primary" style={{ flex: 1 }} disabled={busy || !account} onClick={approve}>{busy ? 'Working...' : tx ? 'Approve' : 'Connect'}</button>
      </div>
    </div>
  )
}
