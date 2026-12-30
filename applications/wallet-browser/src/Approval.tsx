import { useEffect, useState, type ReactNode } from 'react'
import { Globe, Info } from 'lucide-react'
import { formatAmount } from './lib/amount'
import { GAS_PRICE, TESTNET, fetchGasPrice, loadTestnet, maxFee, sendTx } from './lib/chain'
import { connectSite, connectedAddress, getPending, savePending, settle, toTxRequest, type PendingRequest } from './lib/dapp'
import type { Account } from './lib/keys'
import { Avatar } from './ui'

function Detail({ label, children, mono = false }: { label: string; children: ReactNode; mono?: boolean }) {
  return (
    <div className="detail-row">
      <span className="detail-label">{label}</span>
      <span className={`detail-value${mono ? ' mono' : ''}`}>{children}</span>
    </div>
  )
}

/** The window opened by background.ts when a site asks for something. */
export default function Approval({ id, accounts }: { id: string; accounts: Account[] }) {
  const [request, setRequest] = useState<PendingRequest | null | undefined>(undefined)
  const [account, setAccount] = useState<Account | undefined>(accounts[0])
  const [busy, setBusy] = useState(false)
  // The node chosen in Settings; the chain id stays pinned whichever it is.
  const [network, setNetwork] = useState(TESTNET)
  // The price shown is the price signed.
  const [gasPrice, setGasPrice] = useState(GAS_PRICE)
  useEffect(() => {
    void loadTestnet().then(async net => {
      setNetwork(net)
      setGasPrice(await fetchGasPrice(net))
    })
  }, [])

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
    return (
      <div className="app-container">
        <div className="centered">
          <div className="empty-icon"><Info size={20} /></div>
          <p className="muted">This request is no longer waiting for approval.</p>
        </div>
      </div>
    )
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
      await answer({ result: await sendTx(await loadTestnet(), account, toTxRequest(request.tx), gasPrice) })
    } catch (err) {
      await answer({ error: err instanceof Error ? err.message : 'Transaction failed' })
    }
  }

  const tx = request.tx && toTxRequest(request.tx)
  return (
    <div className="app-container">
      <header className="header" style={{ gridTemplateColumns: '1fr' }}>
        <h2 className="header-title">{tx ? 'Approve transaction' : 'Connect to this site?'}</h2>
      </header>
      <main className="main-content" style={{ gap: 14 }}>
        <div className="site-badge">
          <span className="site-icon"><Globe size={16} /></span>
          <span>{request.origin}</span>
        </div>
        {tx ? (
          <>
            <div style={{ textAlign: 'center', padding: '6px 0' }}>
              <div className="balance-label">{tx.functionName ? 'Value sent with the call' : 'Amount'}</div>
              <div className="balance-amount" style={{ fontSize: 28 }}>{formatAmount(tx.value)} <span className="symbol">THDR</span></div>
            </div>
            <div className="detail-list">
              <Detail label="Action">{tx.functionName ? `Run contract function "${tx.functionName}"` : 'Send THDR'}</Detail>
              <Detail label="To" mono>{tx.to}</Detail>
              <Detail label="From" mono>{account?.address ?? 'The connected account is no longer in this wallet.'}</Detail>
              <Detail label="Network fee, at most">{formatAmount(maxFee(tx.kind, gasPrice))} THDR on {network.name}</Detail>
            </div>
          </>
        ) : (
          <>
            <div className="field">
              <label className="field-label" htmlFor="account">Account</label>
              <select
                id="account" className="input-field" value={account?.address}
                onChange={e => setAccount(accounts.find(a => a.address === e.target.value))}
              >
                {accounts.map((a, i) => (
                  <option key={a.address} value={a.address}>Account {i + 1} ({a.address.slice(0, 8)}...{a.address.slice(-6)})</option>
                ))}
              </select>
            </div>
            {account && (
              <div className="list-item boxed">
                <div className="list-item-left">
                  <Avatar address={account.address} />
                  <span className="mono" style={{ overflowWrap: 'anywhere', fontSize: 12 }}>{account.address}</span>
                </div>
              </div>
            )}
            <div className="callout info">
              <Info size={16} />
              <span>The site will see this address and can ask you to approve transactions. It cannot send anything by itself.</span>
            </div>
          </>
        )}
      </main>
      <div className="footer-bar row">
        <button className="btn-outline" disabled={busy} onClick={() => answer({ error: 'User rejected the request' })}>Reject</button>
        <button className="btn-primary" disabled={busy || !account} onClick={approve}>{busy ? 'Working…' : tx ? 'Approve' : 'Connect'}</button>
      </div>
    </div>
  )
}
