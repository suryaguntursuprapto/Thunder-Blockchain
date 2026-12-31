import { Link, Navigate, useSearchParams } from 'react-router-dom'
import { Activity, Box, Clock, Hourglass, Layers, ShieldCheck, Zap } from 'lucide-react'
import { compactTHDR, count, errorText, isBlockReward, isSystemKind, paths, span, timeAgo } from '../format'
import { useApi, useNow } from '../hooks'
import Search from '../Search'
import { useStats } from '../stats'
import type { BlockPage, Tx } from '../types'
import { BlockItem, Card, Empty, Problem, Skeleton, TxItem } from '../ui'

/** Blocks the activity figures are measured over. */
const WINDOW = 20

export default function Home() {
  const [params] = useSearchParams()
  const stats = useStats()
  const latest = useApi<BlockPage>(`/api/blocks/latest?limit=${WINDOW}`, 3000)
  const mempool = useApi<Tx[]>('/api/mempool', 3000)
  const now = useNow()

  // Links from before ThunderScan had a page per transaction.
  const legacyTx = params.get('tx')
  if (legacyTx) return <Navigate to={paths.tx(legacyTx)} replace />

  const blocks = latest.data?.blocks ?? []
  const s = stats.data
  const activity = measure(blocks)
  const newest = blocks[0]
  const pending = mempool.data ?? []
  const txs = (latest.data?.transactions ?? []).filter(t => !isBlockReward(t.kind)).slice(0, 8)

  return (
    <>
      <section className="ts-hero">
        <div className="ts-hero-inner">
          <div className="ts-eyebrow"><span className={`ts-pulse ${s ? 'on' : ''}`} /> Thunder Testnet · live</div>
          <h1>Explore the Thunder network</h1>
          <p>Blocks, transactions, accounts and validators, read straight from a Thunder node. Every block shown is final.</p>
          <Search big />
        </div>
      </section>

      <div className="ts-wrap">
        <div className="ts-stats">
          <Stat icon={<Box size={16} />} label="Latest block" value={s ? `#${count(s.blockHeight)}` : '—'}
            sub={newest ? `${timeAgo(newest.timestamp, now)} · epoch ${count(s?.epoch)}` : ''} />
          <Stat icon={<Clock size={16} />} label="Block time" value={activity.blockTime === null ? '—' : span(activity.blockTime)}
            sub={activity.blockTime === null ? 'Needs a few more blocks' : `Average of the last ${activity.blocks} blocks`} />
          <Stat icon={<Zap size={16} />} label="Throughput" value={activity.tps === null ? '—' : `${activity.tps.toFixed(2)}`} unit="tx/s"
            sub={activity.tps === null ? 'Needs a few more blocks' : `${count(activity.userTxs)} user txns in that span`} />
          <Stat icon={<ShieldCheck size={16} />} label="Validators" value={s ? `${s.committeeSize}` : '—'} unit={s ? `of ${s.activeValidators}` : ''}
            sub={s ? `in the committee · ${compactTHDR(s.totalStaked)} THDR staked` : ''} />
        </div>

        {pending.length > 0 && (
          <Card title={`Pending · ${pending.length}`} icon={<Hourglass size={16} />} className="ts-pending" flush>
            {pending.slice(0, 5).map(tx => <TxItem key={tx.hash} tx={tx} />)}
          </Card>
        )}

        <div className="ts-two">
          <Card title="Latest blocks" icon={<Layers size={16} />} flush action={<Link className="ts-more" to={paths.blocks()}>View all</Link>}>
            {latest.error !== undefined && !latest.data ? <Problem text={errorText(latest.error)} onRetry={latest.refresh} />
              : latest.loading ? <Skeleton rows={6} />
                : blocks.length === 0 ? <Empty title="No blocks yet" />
                  : blocks.slice(0, 7).map(b => <BlockItem key={b.height} block={b} />)}
          </Card>
          <Card title="Latest transactions" icon={<Activity size={16} />} flush action={<Link className="ts-more" to={paths.txs()}>View all</Link>}>
            {latest.error !== undefined && !latest.data ? <Problem text={errorText(latest.error)} onRetry={latest.refresh} />
              : latest.loading ? <Skeleton rows={6} />
                : txs.length === 0 ? <Empty title="No transactions yet" icon={<Activity size={20} />}>No one has sent anything in the last {WINDOW} blocks. The <Link className="ts-link" to="/faucet">faucet</Link> can start things off.</Empty>
                  : txs.map(tx => <TxItem key={tx.hash} tx={tx} />)}
          </Card>
        </div>
      </div>
    </>
  )
}

function Stat({ icon, label, value, unit, sub }: { icon: React.ReactNode; label: string; value: string; unit?: string; sub?: string }) {
  return (
    <div className="ts-stat">
      <div className="ts-stat-label">{icon}{label}</div>
      <div className="ts-stat-value">{value}{unit && <span>{unit}</span>}</div>
      <div className="ts-stat-sub">{sub || '\u00a0'}</div>
    </div>
  )
}

/**
 * Measured over the loaded blocks, not assumed. The genesis block has a fixed
 * timestamp from before the network started, so it is left out; the
 * transactions of the oldest block counted happened before the span began.
 */
function measure(blocks: BlockPage['blocks']) {
  const counted = blocks.filter(b => b.height > 0)
  const n = counted.length
  const none = { blocks: n, tps: null, blockTime: null, userTxs: 0 }
  if (n < 2) return none
  const span = counted[0].timestamp - counted[n - 1].timestamp
  if (span <= 0) return none
  const userTxs = counted.slice(0, -1).reduce((sum, b) => sum + b.transactions.filter(t => !isSystemKind(t.kind)).length, 0)
  return { blocks: n, tps: userTxs / span, blockTime: span / (n - 1), userTxs }
}
