import { useState, type ReactNode } from 'react'
import { Link } from 'react-router-dom'
import { AlertTriangle, ArrowDownLeft, ArrowRight, ArrowUpRight, Box, Check, CheckCircle2, ChevronLeft, ChevronRight, Clock, Copy, FileCode2, Gift, Handshake, HelpCircle, Layers, LockOpen, Repeat, SearchX, XCircle } from 'lucide-react'
import { formatTHDR } from '../lib/api'
import { avatarGradient, count, kindLabel, paths, short, txKind, txTarget, when } from './format'
import type { Block, Tx, TxStatus } from './types'

export function Card({ title, icon, action, children, flush = false, className = '' }: {
  title?: ReactNode; icon?: ReactNode; action?: ReactNode; children: ReactNode; flush?: boolean; className?: string
}) {
  return (
    <section className={`ts-card ${flush ? 'flush' : ''} ${className}`}>
      {(title || action) && (
        <header className="ts-card-head">
          <h2>{icon}{title}</h2>
          {action}
        </header>
      )}
      {children}
    </section>
  )
}

export function CopyButton({ text, label = 'Copy' }: { text: string; label?: string }) {
  const [done, setDone] = useState(false)
  return (
    <button
      type="button" className="ts-copy" title={label} aria-label={label}
      onClick={e => { e.preventDefault(); e.stopPropagation(); void navigator.clipboard.writeText(text); setDone(true); setTimeout(() => setDone(false), 1400) }}
    >
      {done ? <Check size={13} /> : <Copy size={13} />}
    </button>
  )
}

export function Avatar({ address, size = 28 }: { address: string; size?: number }) {
  return <span className="ts-avatar" style={{ width: size, height: size, background: avatarGradient(address) }} aria-hidden="true" />
}

/** An address that links to its page; `full` shows all of it. */
export function AddressLink({ address, full = false, copy = false, me }: { address: string | null | undefined; full?: boolean; copy?: boolean; me?: string }) {
  if (!address) return <span className="ts-faint">—</span>
  const isMe = me && me.toLowerCase() === address.toLowerCase()
  return (
    <span className={`ts-inline ${full ? 'whole' : ''}`}>
      {isMe ? <span className="ts-mono">{full ? address : short(address)}</span>
        : <Link className="ts-link ts-mono" to={paths.address(address)} title={address}>{full ? address : short(address)}</Link>}
      {copy && <CopyButton text={address} label="Copy address" />}
    </span>
  )
}

export function TxLink({ hash, full = false }: { hash: string; full?: boolean }) {
  return <Link className="ts-link ts-mono" to={paths.tx(hash)} title={hash}>{full ? hash : short(hash, 10, 6)}</Link>
}

export function BlockLink({ height }: { height: number | null | undefined }) {
  if (height === null || height === undefined) return <span className="ts-faint">Pending</span>
  return <Link className="ts-link" to={paths.block(height)}>#{count(height)}</Link>
}

export function Amount({ nano, decimals = 6, big = false }: { nano: string | null | undefined; decimals?: number; big?: boolean }) {
  return (
    <span className={`ts-amount ${big ? 'big' : ''}`}>
      {formatTHDR(nano, decimals)} <span className="ts-unit">THDR</span>
    </span>
  )
}

const STATUS: Record<TxStatus, { label: string; icon: ReactNode; title: string }> = {
  success: { label: 'Success', icon: <CheckCircle2 size={12} />, title: 'It ran and its changes are final' },
  failed: { label: 'Failed', icon: <XCircle size={12} />, title: 'It ran and was rolled back; the fee was still charged' },
  pending: { label: 'Pending', icon: <Clock size={12} />, title: 'Waiting in the mempool for the next block' },
  unknown: { label: 'Included', icon: <HelpCircle size={12} />, title: 'In a block; this node did not record how it ran' },
}

export function StatusBadge({ status }: { status: TxStatus }) {
  const s = STATUS[status] ?? STATUS.unknown
  return <span className={`ts-badge status-${status}`} title={s.title}>{s.icon}{s.label}</span>
}

const KIND_ICON: Record<string, ReactNode> = {
  Transfer: <ArrowRight size={12} />,
  ContractCall: <FileCode2 size={12} />,
  ContractDeploy: <Layers size={12} />,
  Stake: <Repeat size={12} />,
  Delegate: <Handshake size={12} />,
  Unstake: <Repeat size={12} />,
  SystemReward: <Gift size={12} />,
  StakeRelease: <LockOpen size={12} />,
}

export function KindBadge({ kind }: { kind: string }) {
  return <span className={`ts-badge kind kind-${kind}`}>{KIND_ICON[kind]}{kindLabel(kind)}</span>
}

export function Row({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <div className="ts-row">
      <dt title={hint}>{label}</dt>
      <dd>{children}</dd>
    </div>
  )
}

export function Empty({ icon = <SearchX size={20} />, title, children }: { icon?: ReactNode; title: string; children?: ReactNode }) {
  return (
    <div className="ts-empty">
      <div className="ts-empty-icon">{icon}</div>
      <strong>{title}</strong>
      {children && <p>{children}</p>}
    </div>
  )
}

export function Problem({ text, onRetry }: { text: string; onRetry?: () => void }) {
  return (
    <Empty icon={<AlertTriangle size={20} />} title={text}>
      {onRetry && <button className="ts-btn" onClick={onRetry}>Try again</button>}
    </Empty>
  )
}

export function Skeleton({ rows = 6 }: { rows?: number }) {
  return <div className="ts-skeleton" aria-busy="true">{Array.from({ length: rows }, (_, i) => <div key={i} />)}</div>
}

/** One line of a block list. */
export function BlockItem({ block }: { block: Block }) {
  return (
    <div className="ts-item">
      <div className="ts-item-icon"><Box size={17} /></div>
      <div className="ts-item-main">
        <BlockLink height={block.height} />
        <span className="ts-faint">{when(block.height, block.timestamp)}</span>
      </div>
      <div className="ts-item-mid">
        <span className="ts-inline"><span className="ts-faint">Proposer</span> <AddressLink address={block.validator} /></span>
        <span className="ts-faint">{block.txn_count} txn{block.txn_count === 1 ? '' : 's'}</span>
      </div>
      <div className="ts-item-end"><Amount nano={block.reward} decimals={4} /></div>
    </div>
  )
}

/** One line of a transaction list; with `me`, marks it in or out of that address. */
export function TxItem({ tx, me }: { tx: Tx; me?: string }) {
  const lower = me?.toLowerCase()
  const dir = !lower ? null : tx.from.toLowerCase() === lower ? 'out' : 'in'
  const to = txTarget(tx)
  const kind = txKind(tx)
  return (
    <div className="ts-item">
      <div className={`ts-item-icon tx ${tx.status}`}>
        {dir === 'out' ? <ArrowUpRight size={17} /> : dir === 'in' ? <ArrowDownLeft size={17} /> : <ArrowRight size={17} />}
      </div>
      <div className="ts-item-main">
        <TxLink hash={tx.hash} />
        <span className="ts-faint">{when(tx.block_height, tx.timestamp)}</span>
      </div>
      <div className="ts-item-mid">
        <span className="ts-inline">
          <span className="ts-faint">From</span>{' '}
          {/* Paid by the chain from the staking pools, not by an account. */}
          {tx.kind === 'StakeRelease' ? <span>Unbonded stake</span> : <AddressLink address={tx.from} me={me} />}
        </span>
        <span className="ts-inline">
          <span className="ts-faint">{tx.kind === 'ContractDeploy' ? 'Created' : kind === 'Delegate' || kind === 'Undelegate' ? 'Validator' : 'To'}</span> <AddressLink address={to} me={me} />
        </span>
      </div>
      <div className="ts-item-end">
        {/* A partial unstake carries its amount in its data, not as value. */}
        <Amount nano={tx.unstake_amount ?? tx.value} decimals={4} />
        <span className="ts-inline">
          {tx.status !== 'success' && tx.status !== 'unknown' && <StatusBadge status={tx.status} />}
          <KindBadge kind={kind} />
        </span>
      </div>
    </div>
  )
}

/** Newer / older links for lists that page by block height. */
export function Pager({ newer, older, label }: { newer?: string; older?: string; label: string }) {
  return (
    <nav className="ts-pager" aria-label="Pages">
      {newer ? <Link className="ts-btn" to={newer}><ChevronLeft size={15} /> Newer</Link> : <span className="ts-btn disabled"><ChevronLeft size={15} /> Newer</span>}
      <span className="ts-faint">{label}</span>
      {older ? <Link className="ts-btn" to={older}>Older <ChevronRight size={15} /></Link> : <span className="ts-btn disabled">Older <ChevronRight size={15} /></span>}
    </nav>
  )
}

export function PageTitle({ title, sub, children }: { title: ReactNode; sub?: ReactNode; children?: ReactNode }) {
  return (
    <div className="ts-page-title">
      <div>
        <h1>{title}</h1>
        {sub && <div className="ts-page-sub">{sub}</div>}
      </div>
      {children}
    </div>
  )
}
