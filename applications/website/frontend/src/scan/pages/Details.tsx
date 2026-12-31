import { useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { AlertTriangle, ArrowRight, CheckCircle2, ChevronLeft, ChevronRight, Clock, FileCode2, Handshake, Info, Wallet } from 'lucide-react'
import { ApiError, api, formatTHDR, isHex32 } from '../../lib/api'
import { count, errorText, fullDate, isSystemKind, kindLabel, paths, short, txKind, txTarget, when } from '../format'
import { useApi } from '../hooks'
import { useStats } from '../stats'
import type { Account, Block, Staking, Tx } from '../types'
import { AddressLink, Amount, Avatar, BlockLink, Card, CopyButton, Empty, KindBadge, PageTitle, Problem, Row, Skeleton, StatusBadge, TxItem } from '../ui'

// ── Transaction ─────────────────────────────────────────────────────────

export function TxPage() {
  const { hash = '' } = useParams()
  const valid = isHex32(hash)
  // Followed while pending or not seen yet; once in a block it never changes.
  const tx = useApi<Tx>(valid ? `/api/tx/${hash.toLowerCase()}` : null, t => (t && t.status !== 'pending' ? 0 : 3000))
  const t = tx.data

  if (!valid) return <Missing title="That is not a transaction hash" text="A hash is 0x followed by 64 hex characters." />
  if (tx.error !== undefined && !t) {
    return tx.error instanceof ApiError && tx.error.status === 404
      ? <Missing title="Transaction not found" text="It may not have reached this node yet, or it was never sent. This page checks again every few seconds." hash={hash} />
      : <div className="ts-wrap"><Card><Problem text={errorText(tx.error)} onRetry={tx.refresh} /></Card></div>
  }

  const created = t?.kind === 'ContractDeploy'
  const kind = t ? txKind(t) : ''
  const delegates = kind === 'Delegate'
  return (
    <div className="ts-wrap">
      <PageTitle title="Transaction" sub={<span className="ts-inline whole ts-mono">{hash.toLowerCase()} <CopyButton text={hash.toLowerCase()} label="Copy hash" /></span>} />
      {!t ? <Card><Skeleton rows={8} /></Card> : (
        <>
          <div className={`ts-summary status-${t.status}`}>
            <div className="ts-summary-status">
              <StatusBadge status={t.status} />
              <KindBadge kind={kind} />
              <span className="ts-faint">{t.block_height === null ? 'Waiting for the next block' : when(t.block_height, t.timestamp)}</span>
            </div>
            <div className="ts-summary-amount"><Amount nano={t.value} decimals={9} big /></div>
            <div className="ts-flow">
              <div><span className="ts-faint">From</span><AddressLink address={t.from} /></div>
              <ArrowRight size={16} className="ts-faint" />
              <div><span className="ts-faint">{created ? 'Created contract' : delegates ? 'Delegated to validator' : 'To'}</span><AddressLink address={txTarget(t)} /></div>
            </div>
          </div>

          {t.status === 'failed' && (
            <div className="ts-callout bad"><AlertTriangle size={16} /><div><b>It ran and was rolled back{t.error ? `: ${t.error}` : ''}.</b> No THDR moved, but the fee was charged.</div></div>
          )}
          {t.status === 'pending' && (
            <div className="ts-callout"><Clock size={16} /><div>In the mempool. It becomes final as soon as a block includes it; this page updates by itself.</div></div>
          )}

          <Card title="Details">
            <dl className="ts-rows">
              <Row label="Status"><StatusBadge status={t.status} /></Row>
              <Row label="Block">
                {t.block_height === null ? <span className="ts-faint">Not in a block yet</span>
                  : <span className="ts-inline"><BlockLink height={t.block_height} /><span className="ts-badge final"><CheckCircle2 size={12} />Final</span></span>}
              </Row>
              <Row label="Time">{t.timestamp ? <span>{when(t.block_height, t.timestamp)}{t.block_height !== 0 && <span className="ts-faint"> · {fullDate(t.timestamp)}</span>}</span> : <span className="ts-faint">Pending</span>}</Row>
              <Row label="Type">{kindLabel(kind)}</Row>
              <Row label="From"><AddressLink address={t.from} full copy /></Row>
              {delegates ? (
                <>
                  <Row label="Validator" hint="The validator this stake is delegated to: it votes with it and shares its rewards"><AddressLink address={t.delegate_to!} full copy /></Row>
                  <Row label="Held by" hint="The coins stay in the staking pool; the delegator can undelegate them"><AddressLink address={t.to} full copy /></Row>
                </>
              ) : (
                <Row label={created ? 'Contract created' : t.kind === 'ContractCall' ? 'Contract' : 'To'}>
                  <AddressLink address={txTarget(t)} full copy />
                </Row>
              )}
              <Row label="Value"><Amount nano={t.value} decimals={9} /></Row>
              {t.unstake_amount && (
                <Row label="Unstaked" hint="A partial unstake: this much starts unbonding, the rest stays staked">
                  <Amount nano={t.unstake_amount} decimals={9} />
                </Row>
              )}
              {t.fee !== null ? (
                <Row label="Fee"><span><Amount nano={t.fee} decimals={9} /><span className="ts-faint"> · {count(t.gas_used)} of {count(t.gas_limit)} gas</span></span></Row>
              ) : !isSystemKind(t.kind) && (
                <Row label="Fee, at most" hint="Gas limit × gas price: the fee actually paid is not known yet">
                  <span><Amount nano={(BigInt(t.gas_limit) * BigInt(t.gas_price)).toString()} decimals={9} /><span className="ts-faint"> · gas limit × gas price</span></span>
                </Row>
              )}
              <Row label="Gas price">{count(t.gas_price)} <span className="ts-faint">nano-THDR per gas</span></Row>
              <Row label="Nonce">{count(t.nonce)}</Row>
              {t.error && <Row label="Error"><span className="ts-mono ts-bad">{t.error}</span></Row>}
            </dl>
          </Card>
        </>
      )}
    </div>
  )
}

// ── Block ───────────────────────────────────────────────────────────────

export function BlockPage() {
  const { height = '' } = useParams()
  const h = /^\d+$/.test(height) ? Number(height) : null
  const block = useApi<Block>(h === null ? null : `/api/block/${h}`)
  const tip = useStats().data?.blockHeight
  const b = block.data

  if (h === null) return <Missing title="That is not a block number" text="Blocks are numbered from 0, the genesis block." />
  if (block.error !== undefined && !b) {
    return block.error instanceof ApiError && block.error.status === 404
      ? <Missing title={`Block #${count(h)} does not exist yet`} text={tip !== undefined ? `The newest block is #${count(tip)}.` : undefined} />
      : <div className="ts-wrap"><Card><Problem text={errorText(block.error)} onRetry={block.refresh} /></Card></div>
  }

  const txs = b?.transactions ?? []
  return (
    <div className="ts-wrap">
      <PageTitle title={<>Block <span className="ts-accent">#{count(h)}</span></>} sub={b ? when(b.height, b.timestamp) : '\u00a0'}>
        <div className="ts-stepper">
          {h > 0 ? <Link className="ts-btn" to={paths.block(h - 1)} aria-label="Previous block"><ChevronLeft size={16} /></Link> : <span className="ts-btn disabled"><ChevronLeft size={16} /></span>}
          {tip === undefined || h < tip ? <Link className="ts-btn" to={paths.block(h + 1)} aria-label="Next block"><ChevronRight size={16} /></Link> : <span className="ts-btn disabled" title="The newest block"><ChevronRight size={16} /></span>}
        </div>
      </PageTitle>
      {!b ? <Card><Skeleton rows={10} /></Card> : (
        <>
          <Card title="Overview">
            <dl className="ts-rows">
              <Row label="Status"><span className="ts-badge final"><CheckCircle2 size={12} />Final</span></Row>
              <Row label="Time">{b.height === 0 ? when(0, b.timestamp) : <span>{when(b.height, b.timestamp)} <span className="ts-faint">· {fullDate(b.timestamp)}</span></span>}</Row>
              <Row label="Transactions">{count(b.txn_count)}</Row>
              <Row label="Proposer"><AddressLink address={b.validator} full copy /></Row>
              <Row label="Reward" hint="Half of the tips plus half of the block subsidy, shared with the proposer's delegators. The base fee is burned"><span><Amount nano={b.reward} decimals={9} /><span className="ts-faint"> · half the tips + subsidy</span></span></Row>
              <Row label="Gas used">
                {b.gas_used === null ? <span className="ts-faint">Unknown (stored before nodes kept outcomes)</span>
                  : <GasBar used={b.gas_used} limit={b.gas_limit} />}
              </Row>
              <Row label="Minimum gas price">{count(b.base_fee)} <span className="ts-faint">nano-THDR per gas</span></Row>
              <Row label="Size">{count(b.size)} <span className="ts-faint">bytes</span></Row>
              <Row label="Epoch · round">{count(b.epoch)} · {count(b.round)}</Row>
              <Row label="Signatures">{count(b.signatures)}{b.evidence > 0 && <span className="ts-bad"> · {b.evidence} slashing proof{b.evidence === 1 ? '' : 's'}</span>}</Row>
              <Row label="Hash"><span className="ts-inline whole ts-mono">{b.hash}<CopyButton text={b.hash} label="Copy block hash" /></span></Row>
              <Row label="Parent">{b.height > 0 ? <Link className="ts-link ts-mono ts-break" to={paths.block(b.height - 1)}>{b.prev_hash}</Link> : <span className="ts-faint">None: this is the genesis block</span>}</Row>
              <Row label="State root"><span className="ts-mono ts-break ts-faint">{b.state_root}</span></Row>
            </dl>
          </Card>
          <Card title={`Transactions · ${count(txs.length)}`} flush>
            {txs.length === 0 ? <Empty title="No transactions in this block" /> : txs.map(tx => <TxItem key={tx.hash} tx={tx} />)}
          </Card>
        </>
      )}
    </div>
  )
}

function GasBar({ used, limit }: { used: number; limit: number }) {
  const pct = limit > 0 ? (used / limit) * 100 : 0
  return (
    <span className="ts-gas">
      <span>{count(used)} <span className="ts-faint">of {count(limit)} · {pct < 0.01 && used > 0 ? '<0.01' : pct.toFixed(2)}%</span></span>
      <span className="ts-gas-bar"><span style={{ width: `${Math.max(pct, used > 0 ? 1 : 0)}%` }} /></span>
    </span>
  )
}

// ── Address ─────────────────────────────────────────────────────────────

export function AddressPage() {
  const { address = '' } = useParams()
  const valid = isHex32(address)
  const lower = address.toLowerCase()
  const account = useApi<Account>(valid ? `/api/account/${lower}` : null, 6000)
  const a = account.data

  if (!valid) return <Missing title="That is not an address" text="An address is 0x followed by 64 hex characters." />
  if (account.error !== undefined && !a) {
    return account.error instanceof ApiError && account.error.status === 404
      ? <Missing title="This address has never been used" text="It holds no THDR and has sent or received nothing. Send it something and it will show up here." hash={lower} />
      : <div className="ts-wrap"><Card><Problem text={errorText(account.error)} onRetry={account.refresh} /></Card></div>
  }

  const deploy = a?.transactions.find(t => t.kind === 'ContractDeploy' && t.contract_address === lower)
  return (
    <div className="ts-wrap">
      <div className="ts-account">
        <Avatar address={lower} size={52} />
        <div className="ts-account-main">
          <div className="ts-inline">
            <h1>{a?.isContract ? 'Contract' : 'Address'}</h1>
            {a && <span className={`ts-badge ${a.isContract ? 'kind-ContractCall' : ''}`}>{a.isContract ? <FileCode2 size={12} /> : <Wallet size={12} />}{a.isContract ? 'Smart contract' : 'Account'}</span>}
          </div>
          <span className="ts-inline whole ts-mono ts-faint">{lower}<CopyButton text={lower} label="Copy address" /></span>
        </div>
      </div>

      {!a ? <Card><Skeleton rows={4} /></Card> : (
        <>
          <div className="ts-stats three">
            <div className="ts-stat"><div className="ts-stat-label">Balance</div><div className="ts-stat-value">{formatTHDR(a.balance, 4)}<span>THDR</span></div><div className="ts-stat-sub">{formatTHDR(a.balance)} exactly</div></div>
            <div className="ts-stat"><div className="ts-stat-label">Transactions sent</div><div className="ts-stat-value">{count(a.nonce)}</div><div className="ts-stat-sub">The nonce of its next transaction</div></div>
            <div className="ts-stat"><div className="ts-stat-label">{a.isContract ? 'Code size' : 'Recent activity'}</div>
              <div className="ts-stat-value">{a.isContract ? count(a.codeLength) : count(a.transactions.length)}<span>{a.isContract ? 'bytes' : 'txns'}</span></div>
              <div className="ts-stat-sub">{a.isContract ? (deploy ? <>Created by <AddressLink address={deploy.from} /></> : 'Deployed at genesis or by the system') : 'Latest ones the node keeps'}</div>
            </div>
          </div>

          {a.staking && <StakingCard staking={a.staking} />}

          {a.isContract && <ContractSource address={lower} codeLength={a.codeLength} />}

          <Card title={`Transactions · ${count(a.transactions.length)}`} flush>
            {a.transactions.length === 0 ? <Empty title="No transactions yet" />
              : a.transactions.map(tx => <TxItem key={tx.hash} tx={tx} me={lower} />)}
            {a.transactions.length >= 100 && <p className="ts-note">Showing the newest {a.transactions.length}: the node keeps no more per address.</p>}
          </Card>
        </>
      )}
    </div>
  )
}

/** What the address has at stake, as a validator or as a delegator. */
function StakingCard({ staking: s }: { staking: Staking }) {
  const own = BigInt(s.ownStake)
  const toIt = BigInt(s.delegatedToIt)
  if (own === 0n && toIt === 0n && !s.delegation) return null
  return (
    <Card title="Staking" icon={<Handshake size={16} />}>
      <dl className="ts-rows">
        {s.delegation && (
          <>
            <Row label="Delegates to"><AddressLink address={s.delegation.validator} full copy /></Row>
            <Row label="Delegated" hint="What its share of the validator's pool is worth now: rewards add to it, slashing takes from it">
              <span><Amount nano={s.delegation.amount} decimals={9} /><span className="ts-faint"> · rewards included</span></span>
            </Row>
          </>
        )}
        {(own > 0n || toIt > 0n) && (
          <>
            <Row label="Own stake"><Amount nano={s.ownStake} decimals={9} /></Row>
            <Row label="Delegated to it"><Amount nano={s.delegatedToIt} decimals={9} /></Row>
            <Row label="Voting weight" hint="Own stake plus what was delegated to it"><Amount nano={(own + toIt).toString()} decimals={9} /></Row>
            <Row label="Delegations">
              {s.acceptsDelegations
                ? <span>Open <span className="ts-faint">· keeps {s.commissionPercent}% of its delegators' rewards</span></span>
                : <span className="ts-faint">Closed</span>}
            </Row>
          </>
        )}
      </dl>
    </Card>
  )
}

/** Verified source, or the bytecode and a form to verify it. */
function ContractSource({ address, codeLength }: { address: string; codeLength: number }) {
  const source = useApi<{ sourceCode: string }>(`/api/contract/source/${address}`)
  const code = useApi<{ code: string }>(source.error !== undefined ? `/api/code/${address}` : null)
  const [draft, setDraft] = useState('')
  const [state, setState] = useState<{ busy?: boolean; error?: string; verified?: string }>({})
  const verified = state.verified ?? source.data?.sourceCode

  const verify = async () => {
    setState({ busy: true })
    try {
      await api('/api/contract/verify', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ address, sourceCode: draft }) })
      setState({ verified: draft })
    } catch (err) {
      setState({ error: errorText(err, 'Verification failed.') })
    }
  }

  return (
    <Card title="Contract" icon={<FileCode2 size={16} />}
      action={source.loading ? null : verified ? <span className="ts-badge status-success"><CheckCircle2 size={12} />Verified source</span> : <span className="ts-badge status-pending">Unverified</span>}>
      {source.loading ? <Skeleton rows={3} /> : verified ? (
        <>
          <p className="ts-note"><Info size={14} /> The node compiled this ThunderScript source and got exactly the deployed code.</p>
          <pre className="ts-code">{verified}</pre>
        </>
      ) : (
        <>
          <div className="ts-sub-head">Bytecode · {count(codeLength)} bytes</div>
          <pre className="ts-code ts-bytecode">{code.data?.code ?? (code.error !== undefined ? errorText(code.error) : 'Loading…')}</pre>
          <div className="ts-sub-head">Verify the source</div>
          <p className="ts-note">Paste the ThunderScript (.ths) it was built from. The node compiles it, and it is published here only if the result matches the deployed code byte for byte.</p>
          <textarea className="ts-textarea" value={draft} onChange={e => setDraft(e.target.value)} placeholder="contract MyContract { … }" spellCheck={false} />
          {state.error && <p className="ts-callout bad small"><AlertTriangle size={14} />{state.error}</p>}
          <button className="ts-btn primary" disabled={!draft.trim() || state.busy} onClick={verify}>{state.busy ? 'Verifying…' : 'Verify and publish'}</button>
        </>
      )}
    </Card>
  )
}

// ── Not found ───────────────────────────────────────────────────────────

function Missing({ title, text, hash }: { title: string; text?: string; hash?: string }) {
  return (
    <div className="ts-wrap">
      <Card>
        <Empty title={title}>
          {text}
          {hash && <span className="ts-mono ts-break ts-faint" style={{ display: 'block', marginTop: 8 }}>{short(hash, 18, 12)}</span>}
          <Link className="ts-btn" style={{ marginTop: 16 }} to={paths.home}>Back to the overview</Link>
        </Empty>
      </Card>
    </div>
  )
}
