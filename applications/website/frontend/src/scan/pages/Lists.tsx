import { useSearchParams } from 'react-router-dom'
import { Activity, Hourglass } from 'lucide-react'
import { beforeParam, count, errorText, isBlockReward, paths } from '../format'
import { useApi } from '../hooks'
import type { BlockPage, Tx } from '../types'
import { BlockItem, Card, Empty, PageTitle, Pager, Problem, Skeleton, TxItem } from '../ui'

const PER_PAGE = 25

/** The blocks below ?before= (newest first), and links to the pages around them. */
function usePage(per: number) {
  const [params] = useSearchParams()
  const before = beforeParam(params)
  // The newest page follows the chain; older pages do not change.
  const page = useApi<BlockPage>(`/api/blocks/latest?limit=${per}${before !== undefined ? `&before=${before}` : ''}`, before === undefined ? 4000 : 0)
  const blocks = page.data?.blocks ?? []
  const tip = page.data?.height
  const top = blocks[0]?.height
  const bottom = blocks[blocks.length - 1]?.height
  return {
    page, blocks, before,
    range: top !== undefined ? `Blocks #${count(bottom)} – #${count(top)}${tip !== undefined ? ` of ${count(tip)}` : ''}` : '',
    newer: before === undefined ? undefined : top !== undefined && tip !== undefined && top + per < tip ? top + per + 1 : -1,
    older: bottom !== undefined && bottom > 0 ? bottom : undefined,
  }
}

export function Blocks() {
  const { page, blocks, range, newer, older } = usePage(PER_PAGE)
  return (
    <div className="ts-wrap">
      <PageTitle title="Blocks" sub="Every block is final the moment it is added: Thunder's consensus never reverts one." />
      <Card flush>
        {page.error !== undefined && !page.data ? <Problem text={errorText(page.error)} onRetry={page.refresh} />
          : page.loading ? <Skeleton rows={10} />
            : blocks.length === 0 ? <Empty title="No blocks here" />
              : blocks.map(b => <BlockItem key={b.height} block={b} />)}
      </Card>
      <Pager label={range} newer={newer === undefined ? undefined : newer < 0 ? paths.blocks() : paths.blocks(newer)} older={older !== undefined ? paths.blocks(older) : undefined} />
    </div>
  )
}

export function Transactions() {
  const { page, blocks, before, range, newer, older } = usePage(PER_PAGE)
  const mempool = useApi<Tx[]>(before === undefined ? '/api/mempool' : null, 3000)
  const txs = blocks.flatMap(b => b.transactions).filter(t => !isBlockReward(t.kind))
  const pending = mempool.data ?? []
  return (
    <div className="ts-wrap">
      <PageTitle title="Transactions" sub={`Sent by users, and unbonded stake paid back, block by block. ${range ? `${range}.` : ''} Block rewards are listed on each block.`} />
      {pending.length > 0 && (
        <Card title={`Pending · ${pending.length}`} icon={<Hourglass size={16} />} className="ts-pending" flush>
          {pending.map(tx => <TxItem key={tx.hash} tx={tx} />)}
        </Card>
      )}
      <Card flush>
        {page.error !== undefined && !page.data ? <Problem text={errorText(page.error)} onRetry={page.refresh} />
          : page.loading ? <Skeleton rows={10} />
            : txs.length === 0 ? <Empty icon={<Activity size={20} />} title="No transactions in these blocks">Try older blocks.</Empty>
              : txs.map(tx => <TxItem key={tx.hash} tx={tx} />)}
      </Card>
      <Pager label={range} newer={newer === undefined ? undefined : newer < 0 ? paths.txs() : paths.txs(newer)} older={older !== undefined ? paths.txs(older) : undefined} />
    </div>
  )
}
