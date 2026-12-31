import { useCallback, useEffect, useState } from 'react'
import { Check, Coins, Info, Users } from 'lucide-react'
import { formatAmount, parseAmount } from './lib/amount'
import { exceedsShareCap, fetchStaking, partialUnstakeProblem, shareAfter, type Network, type StakingInfo, type TxRequest } from './lib/chain'
import { shortAddress } from './lib/display'
import type { Account } from './lib/keys'
import { PageHeader } from './ui'

type Mode = 'delegate' | 'validate'

interface Props {
  network: Network
  wallet: Account
  /** Spendable balance, as shown on the home screen. */
  balance: string
  onBack: () => void
  /** Show the details, then sign and send; `onSent` runs once it is sent. */
  confirmAndSend: (req: TxRequest, question: string, done: string, onSent: () => void) => Promise<void>
}

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase()

/** A large amount in few characters, e.g. 200M THDR: for lists. */
const compact = (nano: bigint) =>
  new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 }).format(Number(nano / 1_000_000n) / 1000)

/** Delegate to a validator, stake as one, and unstake. */
export default function Staking({ network, wallet, balance, onBack, confirmAndSend }: Props) {
  const [info, setInfo] = useState<StakingInfo | null>(null)
  const [loadError, setLoadError] = useState('')
  const [mode, setMode] = useState<Mode>('delegate')
  const [chosen, setChosen] = useState('')
  const [amount, setAmount] = useState('')
  const [inputError, setInputError] = useState('')
  // A partial unstake: how much to take.
  const [part, setPart] = useState('')
  const [partError, setPartError] = useState('')

  const refresh = useCallback(async () => {
    if (network.chainId === null) return
    try {
      const next = await fetchStaking(network, wallet.address)
      setInfo(next)
      setLoadError('')
      // One validator at a time: an existing delegation fixes the choice.
      if (next.delegation) setChosen(next.delegation.validator)
      else {
        const choices = next.validators.filter(v => !same(v.address, wallet.address))
        if (choices.length === 1) setChosen(current => current || choices[0].address)
      }
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : String(err))
    }
  }, [network, wallet.address])

  useEffect(() => {
    void refresh()
    const interval = setInterval(() => void refresh(), 5000)
    return () => clearInterval(interval)
  }, [refresh])

  const delegation = info?.delegation ?? null
  const hasOwnStake = (info?.ownStake ?? 0n) > 0n
  const others = (info?.validators ?? []).filter(v => !same(v.address, wallet.address))

  const send = (req: TxRequest, question: string, done: string) => {
    void confirmAndSend(req, question, done, () => {
      setAmount('')
      setPart('')
      void refresh()
    })
  }

  const handleDelegate = () => {
    setInputError('')
    try {
      if (!info?.pool) throw new Error('The staking pool is not available on this network yet.')
      if (!chosen) throw new Error('Choose a validator first.')
      const value = parseAmount(amount)
      if (exceedsShareCap(info, chosen, value)) {
        throw new Error(
          `This would give the validator more than ${info.shareCapPercent}% of all stake, which the ` +
            'network refuses (one validator could halt it). Choose another validator or a smaller amount.',
        )
      }
      send(
        { kind: 'delegate', to: info.pool, value, validator: chosen },
        `Delegate ${formatAmount(value)} THDR to validator ${shortAddress(chosen, 10, 8)}? ` +
          `It keeps ${info.commissionPercent}% of the rewards your coins earn, and if it cheats ` +
          `${info.slashPercent}% of them is burned.`,
        `Submitted a delegation of ${formatAmount(value)} THDR.`,
      )
    } catch (err) {
      setInputError(err instanceof Error ? err.message : String(err))
    }
  }

  const handleValidate = () => {
    setInputError('')
    try {
      if (!info?.pool) throw new Error('The staking pool is not available on this network yet.')
      const value = parseAmount(amount)
      send(
        { kind: 'stake', to: info.pool, value },
        `Stake ${formatAmount(value)} THDR as a validator? This account votes only if a node runs with its key.`,
        `Submitted a stake of ${formatAmount(value)} THDR.`,
      )
    } catch (err) {
      setInputError(err instanceof Error ? err.message : String(err))
    }
  }

  const handleUnstake = () => {
    if (!info?.pool) return
    const what = delegation ? 'your delegation' : 'your stake'
    send(
      { kind: 'unstake', to: info.pool, value: 0n },
      `Unstake all of ${what}? The coins stop earning now and are paid back after ` +
        `${info.unbondingEpochs} epochs; until then they can still be slashed.`,
      'Submitted the unstake.',
    )
  }

  const handleUnstakePart = () => {
    setPartError('')
    if (!info?.pool) return
    try {
      const value = parseAmount(part)
      const problem = partialUnstakeProblem(info, value)
      if (problem) throw new Error(problem)
      const what = delegation ? 'of your delegation' : 'of your stake'
      send(
        { kind: 'unstake', to: info.pool, value: 0n, amount: value },
        `Unstake ${formatAmount(value)} THDR ${what}? The rest keeps earning. These coins are paid back ` +
          `after ${info.unbondingEpochs} epochs; until then they can still be slashed.`,
        `Submitted the unstake of ${formatAmount(value)} THDR.`,
      )
    } catch (err) {
      setPartError(err instanceof Error ? err.message : String(err))
    }
  }

  const renderSummary = () => {
    if (!info) return null
    const rows: { label: string; value: bigint; note: string }[] = []
    if (delegation) {
      rows.push({
        label: 'Delegated',
        value: delegation.amount,
        note: `to ${shortAddress(delegation.validator, 6, 4)} · grows with rewards`,
      })
    }
    if (hasOwnStake) rows.push({ label: 'Your validator stake', value: info.ownStake, note: 'votes while your node runs' })
    for (const u of info.unbonding) {
      rows.push({ label: 'Unbonding', value: u.amount, note: `paid at the end of epoch ${u.releaseEpoch} (now ${info.epoch})` })
    }
    if (rows.length === 0) return null
    return (
      <div className="stack" style={{ gap: 8 }}>
        {rows.map(row => (
          <div key={row.label + row.note} className="list-item boxed">
            <div style={{ minWidth: 0 }}>
              <div className="list-item-title">{row.label}</div>
              <div className="list-item-subtitle">{row.note}</div>
            </div>
            <div className="num" style={{ color: 'var(--cyan)', whiteSpace: 'nowrap', flexShrink: 0 }}>
              {formatAmount(row.value, 4)} THDR
            </div>
          </div>
        ))}
        {(delegation || hasOwnStake) && (
          <button className="btn-ghost btn-block" onClick={handleUnstake}>
            {delegation ? 'Undelegate all' : 'Unstake all'}
          </button>
        )}
        {(delegation || hasOwnStake) && info.partialUnstake && (
          <div className="stack" style={{ gap: 6 }}>
            <div style={{ display: 'flex', gap: 8 }}>
              <input
                className="input" inputMode="decimal" placeholder="Amount to take out (THDR)" aria-label="Amount to unstake"
                value={part} onChange={e => { setPart(e.target.value); setPartError('') }}
              />
              <button className="btn-ghost" style={{ whiteSpace: 'nowrap' }} onClick={handleUnstakePart}>
                {delegation ? 'Undelegate part' : 'Unstake part'}
              </button>
            </div>
            {partError && <div className="field-hint text-danger"><span>{partError}</span></div>}
          </div>
        )}
      </div>
    )
  }

  const renderValidators = () => {
    if (others.length === 0) {
      return <div className="field-hint"><span>No validator takes delegations yet.</span></div>
    }
    return (
      <div role="radiogroup" aria-label="Validator">
        {others.map(v => {
          const selected = same(v.address, chosen)
          const locked = delegation !== null && !selected
          return (
            <div
              key={v.address}
              role="radio"
              aria-checked={selected}
              aria-disabled={locked}
              tabIndex={locked ? -1 : 0}
              className={`list-item boxed ${locked ? '' : 'clickable'}`}
              style={{ opacity: locked ? 0.45 : 1, borderColor: selected ? 'var(--cyan)' : undefined }}
              onClick={() => !locked && setChosen(v.address)}
              onKeyDown={e => { if (!locked && (e.key === 'Enter' || e.key === ' ')) setChosen(v.address) }}
            >
              <div className="list-item-left">
                <div className="list-item-icon" style={{ background: 'var(--cyan-soft)', color: 'var(--cyan)' }}>
                  {selected ? <Check size={18} /> : <Users size={18} />}
                </div>
                <div style={{ minWidth: 0 }}>
                  <div className="list-item-title mono">{shortAddress(v.address, 10, 8)}</div>
                  <div className="list-item-subtitle">
                    {v.inCommittee ? 'Voting now' : 'Votes next epoch'}
                    {` · ${shareAfter(info?.validators ?? [], v.address).toFixed(1)}% of stake`}
                    {v.delegated > 0n && ` · ${compact(v.delegated)} delegated`}
                  </div>
                </div>
              </div>
              <div className="num list-item-subtitle" style={{ whiteSpace: 'nowrap', flexShrink: 0 }} title="Total stake">
                {compact(v.stake)} THDR
              </div>
            </div>
          )
        })}
        {info?.shareCapPercent != null && (
          <div className="field-hint">
            <span>To keep the network safe, delegations cannot lift a validator above {info.shareCapPercent}% of all stake.</span>
          </div>
        )}
      </div>
    )
  }

  const delegateBlocked = hasOwnStake
    ? 'This account stakes as a validator; unstake it before delegating.'
    : ''
  const validateBlocked = delegation
    ? 'This account delegates; undelegate before staking as a validator.'
    : ''
  const blocked = mode === 'delegate' ? delegateBlocked : validateBlocked

  return (
    <>
      <PageHeader title="Staking" onBack={onBack} />
      <main className="main-content">
        {/* Taller than the popup: it scrolls, keeping its height. */}
        <div className="stack" style={{ flex: '1 0 auto' }}>
          {loadError && (
            <div className="callout warning"><Info size={16} /><span>Could not ask the node: {loadError}</span></div>
          )}
          {renderSummary()}

          <div className="tabs" role="tablist">
            {(['delegate', 'validate'] as const).map(m => (
              <div
                key={m}
                role="tab"
                aria-selected={mode === m}
                className={`tab ${mode === m ? 'active' : ''}`}
                onClick={() => { setMode(m); setInputError('') }}
              >
                {m === 'delegate' ? 'Delegate' : 'Run a validator'}
              </div>
            ))}
          </div>

          {mode === 'delegate' ? (
            <>
              <div className="callout info">
                <Info size={16} />
                <span>
                  Your coins vote with the validator you choose and earn a share of its rewards,
                  less its {info?.commissionPercent ?? '…'}% commission. If it cheats, {info?.slashPercent ?? '…'}%
                  of them is burned. One validator at a time.
                </span>
              </div>
              {renderValidators()}
            </>
          ) : (
            <div className="callout info">
              <Coins size={16} />
              <span>
                Stake at least {info ? formatAmount(info.minStake) : '…'} THDR and run a node with this
                account's key to vote and earn block rewards. Without a node, delegate instead.
              </span>
            </div>
          )}

          {blocked ? (
            <div className="callout warning"><Info size={16} /><span>{blocked}</span></div>
          ) : (
            <div className="field" style={{ marginTop: 4 }}>
              <label className="field-label" htmlFor="stake-amount">
                {mode === 'delegate' ? 'Amount to delegate' : 'Amount to stake'}
              </label>
              <div className="input-affix">
                <input
                  id="stake-amount" className="input-field input-lg num" type="text" inputMode="decimal" placeholder="0.0"
                  value={amount} onChange={e => setAmount(e.target.value)} autoComplete="off"
                />
                <span className="affix">THDR</span>
              </div>
              <div className="field-hint"><span>Available</span><span className="num">{balance} THDR</span></div>
              {inputError && <p role="alert" className="status bad">{inputError}</p>}
            </div>
          )}
        </div>
        <button
          className="btn-primary btn-block"
          style={{ marginTop: 16 }}
          onClick={mode === 'delegate' ? handleDelegate : handleValidate}
          disabled={!info?.pool || !!blocked || !amount.trim() || (mode === 'delegate' && !chosen)}
        >
          {mode === 'delegate' ? 'Delegate' : 'Stake'}
        </button>
      </main>
    </>
  )
}
