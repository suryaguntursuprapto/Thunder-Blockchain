import { useState, type ReactNode } from 'react'
import { AlertTriangle, ArrowDownLeft, ArrowUpRight, Check, CheckCircle2, Copy, ExternalLink, HelpCircle, X } from 'lucide-react'
import { formatAmount } from './lib/amount'
import { explorerTxUrl, type HistoryEntry, type Network } from './lib/chain'
import { PageHeader } from './ui'

/** What each kind of transaction is, in words. */
const KIND: Record<string, string> = {
  Transfer: 'Transfer',
  ContractCall: 'Contract call',
  ContractDeploy: 'Contract deployment',
  Stake: 'Stake',
  Unstake: 'Unstake',
  SystemReward: 'Block reward',
  StakeRelease: 'Stake released',
}

function CopyButton({ text, label }: { text: string; label: string }) {
  const [done, setDone] = useState(false)
  return (
    <button
      className="icon-btn" style={{ width: 26, height: 26, borderRadius: 7, flexShrink: 0 }}
      title={`Copy ${label}`} aria-label={`Copy ${label}`}
      onClick={() => { void navigator.clipboard.writeText(text); setDone(true); setTimeout(() => setDone(false), 1500) }}
    >
      {done ? <Check size={13} /> : <Copy size={13} />}
    </button>
  )
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="detail-row">
      <span className="detail-label">{label}</span>
      <span className="detail-value">{children}</span>
    </div>
  )
}

/** An address in full, marked when it is this account, with a copy button. */
function Address({ value, mine, label }: { value: string; mine: boolean; label: string }) {
  return (
    <span className="detail-address">
      <span className="mono">{value}</span>
      {mine && <span className="tag">You</span>}
      <CopyButton text={value} label={label} />
    </span>
  )
}

/** Plain counts, grouped the same way as THDR amounts. */
const count = (n: number | bigint) => n.toLocaleString('en-US')

const dateOf = (seconds: number) =>
  new Date(seconds * 1000).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'medium' })

export default function TxDetails({ tx, address, network, onBack }: { tx: HistoryEntry; address: string; network: Network; onBack: () => void }) {
  const me = address.toLowerCase()
  const sent = tx.from.toLowerCase() === me
  const failed = tx.status === 'failed'
  const link = explorerTxUrl(network, tx.hash)
  const kind = KIND[tx.kind] ?? tx.kind
  // The fee is paid by the sender, so it is only this account's cost when it sent.
  const total = sent && tx.fee !== null ? (failed ? 0n : tx.value) + tx.fee : null

  const status = {
    success: { text: 'Success', cls: 'ok', icon: <CheckCircle2 size={13} /> },
    failed: { text: 'Failed', cls: 'bad', icon: <X size={13} /> },
    unknown: { text: 'Outcome not recorded', cls: '', icon: <HelpCircle size={13} /> },
  }[tx.status]

  return (
    <div className="app-container">
      <PageHeader title="Transaction" onBack={onBack} />
      <main className="main-content" style={{ gap: 14 }}>
        <div className="tx-hero">
          <div className={`list-item-icon ${failed ? 'failed' : sent ? 'out' : 'in'}`} style={{ width: 48, height: 48 }}>
            {failed ? <X size={22} /> : sent ? <ArrowUpRight size={22} /> : <ArrowDownLeft size={22} />}
          </div>
          <div className="muted" style={{ fontSize: 13 }}>{sent ? 'Sent' : 'Received'} · {kind}</div>
          <div className="balance-amount" style={{ fontSize: 28, color: failed ? 'var(--text-3)' : undefined }}>
            {tx.value === 0n ? '' : sent ? '−' : '+'}{formatAmount(tx.value)} <span className="symbol">THDR</span>
          </div>
          <span className={`status-pill ${status.cls}`}>{status.icon}{status.text}</span>
        </div>

        {failed && (
          <div className="callout warning">
            <AlertTriangle size={16} />
            <span>
              It ran and was rolled back, so no THDR moved{tx.error ? <>: <strong>{tx.error}</strong></> : ''}. The network fee was still paid.
            </span>
          </div>
        )}

        <div className="detail-list">
          <Row label="Date">{tx.timestamp ? dateOf(tx.timestamp) : '—'}</Row>
          <Row label="Block">{Number.isFinite(tx.block_height) ? `#${count(tx.block_height)}` : '—'} · final</Row>
          <Row label="From"><Address value={tx.from} mine={sent} label="sender address" /></Row>
          <Row label={tx.kind === 'ContractCall' ? 'Contract' : 'To'}>
            <Address value={tx.to} mine={tx.to.toLowerCase() === me} label="recipient address" />
          </Row>
          {tx.contract_address && (
            <Row label="Contract created"><Address value={tx.contract_address} mine={false} label="contract address" /></Row>
          )}
        </div>

        <div className="detail-list">
          <Row label="Amount">{formatAmount(tx.value)} THDR{failed && tx.value > 0n && <span className="faint"> · not moved</span>}</Row>
          <Row label="Network fee">
            {tx.fee !== null ? `${formatAmount(tx.fee)} THDR` : 'Not recorded by this node'}
            {tx.fee !== null && !sent && <span className="faint"> · paid by the sender</span>}
          </Row>
          {total !== null && <Row label="Total cost">{formatAmount(total)} THDR</Row>}
          <Row label="Gas used / limit">
            {tx.gas_used !== null ? count(tx.gas_used) : '—'} / {tx.gas_limit !== null ? count(tx.gas_limit) : '—'}
            {tx.gas_price !== null && <span className="faint"> · {tx.gas_price.toString()} nano-THDR per gas</span>}
          </Row>
          {tx.nonce !== null && <Row label="Nonce">{tx.nonce}</Row>}
        </div>

        <div className="detail-list">
          <Row label="Transaction hash">
            <span className="detail-address">
              <span className="mono">{tx.hash}</span>
              <CopyButton text={tx.hash} label="transaction hash" />
            </span>
          </Row>
        </div>

        {link && (
          <a className="btn-outline btn-block" href={link} target="_blank" rel="noreferrer" style={{ textDecoration: 'none', flexShrink: 0 }}>
            View on ThunderScan <ExternalLink size={15} />
          </a>
        )}
      </main>
    </div>
  )
}

