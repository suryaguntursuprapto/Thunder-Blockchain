import { useEffect, useMemo, useState, type FormEvent } from 'react'
import { useSearchParams } from 'react-router-dom'
import { AlertTriangle, Check, ClipboardPaste, Copy, Droplet, ExternalLink, PowerOff, X } from 'lucide-react'
import '../App.css'
import './Faucet.css'
import { NANO_PER_THDR, api, formatTHDR, isHex32, toNano } from '../lib/api'

/** What the node's faucet allows, from GET /api/faucet. */
interface FaucetInfo {
  enabled: boolean
  max_amount?: string
  cooldown_secs?: number
  address?: string
  balance?: string
  wait_secs?: number | null
}

type Phase =
  | { kind: 'idle' }
  | { kind: 'sending' }
  | { kind: 'error'; message: string }
  | { kind: 'sent'; hash: string; amount: bigint; to: string; block?: number; failed?: boolean }

/** An amount typed in THDR, read exactly into nano-THDR. */
function parseAmount(text: string): bigint | string {
  const t = text.trim()
  if (!t) return 'Enter an amount'
  const m = /^(\d*)(?:\.(\d*))?$/.exec(t)
  if (!m || (!m[1] && !m[2])) return 'Use digits and at most one decimal point'
  if ((m[2] ?? '').length > 9) return 'THDR has at most 9 decimals'
  const nano = BigInt(m[1] || '0') * NANO_PER_THDR + BigInt(((m[2] ?? '') + '000000000').slice(0, 9))
  return nano > 0n ? nano : 'The amount must be more than 0'
}

/** nano-THDR as text for the amount field: no separators, no trailing zeros. */
const plain = (nano: bigint) => formatTHDR(nano).replace(/,/g, '')

function duration(secs: number) {
  if (secs <= 0) return 'none'
  if (secs < 60) return `${secs} s`
  const m = Math.ceil(secs / 60)
  if (m < 60) return `${m} min`
  const h = Math.floor(m / 60)
  return m % 60 ? `${h} h ${m % 60} min` : `${h} h`
}

const errorText = (err: unknown) => (err instanceof Error ? err.message : 'Something went wrong')

export function Faucet() {
  const [params] = useSearchParams()
  const [info, setInfo] = useState<FaucetInfo | null>(null)
  const [infoError, setInfoError] = useState('')
  const [address, setAddress] = useState(() => params.get('address') ?? '')
  const [amount, setAmount] = useState('')
  const [wait, setWait] = useState<number | null>(null)
  const [phase, setPhase] = useState<Phase>({ kind: 'idle' })
  const [copied, setCopied] = useState(false)

  const loadInfo = () =>
    api<FaucetInfo>('/api/faucet')
      .then(i => { setInfo(i); setInfoError('') })
      .catch(err => setInfoError(errorText(err)))
  useEffect(() => { void loadInfo() }, [])

  const max = info?.max_amount ? toNano(info.max_amount) : 0n
  const balance = info?.balance ? toNano(info.balance) : null

  // Start at 100 THDR, or the most allowed if that is less.
  useEffect(() => {
    if (max > 0n && amount === '') setAmount(plain(max < 100n * NANO_PER_THDR ? max : 100n * NANO_PER_THDR))
  }, [max]) // eslint-disable-line react-hooks/exhaustive-deps

  const trimmed = address.trim()
  const addressOk = isHex32(trimmed)

  // Ask, for a complete address, whether it still has to wait.
  useEffect(() => {
    setWait(null)
    if (!addressOk || !info?.enabled) return
    const timer = setTimeout(() => {
      api<FaucetInfo>(`/api/faucet?address=${trimmed}`).then(i => setWait(i.wait_secs ?? null), () => {})
    }, 300)
    return () => clearTimeout(timer)
  }, [trimmed, addressOk, info?.enabled, phase.kind])

  const parsed = parseAmount(amount)
  const amountError =
    typeof parsed === 'string' ? (amount ? parsed : '')
      : max > 0n && parsed > max ? `At most ${formatTHDR(max)} THDR per request`
        : balance !== null && parsed > balance ? `The faucet only has ${formatTHDR(balance)} THDR left`
          : ''
  const nano = typeof parsed === 'bigint' && !amountError ? parsed : null

  // Round steps below the limit, then the limit itself.
  const presets = useMemo(() => {
    if (max <= 0n) return []
    const steps = [1n, 10n, 100n, 1_000n, 10_000n, 100_000n, 1_000_000n].map(t => t * NANO_PER_THDR).filter(n => n < max)
    return [...steps.slice(-3), max]
  }, [max])

  const canSend = info?.enabled && addressOk && nano !== null && !wait && phase.kind !== 'sending'

  // After sending, follow the transaction until a block holds it.
  const sentHash = phase.kind === 'sent' && phase.block === undefined ? phase.hash : null
  useEffect(() => {
    if (!sentHash) return
    let tries = 0
    const timer = setInterval(async () => {
      tries++
      try {
        const tx = await api<{ status?: string; block_height?: number | null }>(`/api/tx/${sentHash}`)
        if (tx.block_height != null) {
          setPhase(p => (p.kind === 'sent' && p.hash === sentHash ? { ...p, block: tx.block_height!, failed: tx.status === 'failed' } : p))
          void loadInfo()
        }
      } catch { /* not seen yet */ }
      if (tries >= 60) clearInterval(timer)
    }, 2000)
    return () => clearInterval(timer)
  }, [sentHash])

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    if (!canSend || nano === null) return
    setPhase({ kind: 'sending' })
    try {
      const res = await api<{ tx_hash: string }>('/api/faucet', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        // Sent as text so no float ever rounds it.
        body: JSON.stringify({ address: trimmed, amount: plain(nano) }),
      })
      setPhase({ kind: 'sent', hash: res.tx_hash, amount: nano, to: trimmed })
    } catch (err) {
      setPhase({ kind: 'error', message: errorText(err) })
    }
  }

  const paste = async () => {
    try { setAddress((await navigator.clipboard.readText()).trim()) } catch { /* permission refused */ }
  }

  const status = infoError ? { dot: 'off', text: 'Faucet unreachable' }
    : !info ? { dot: '', text: 'Checking the faucet…' }
      : info.enabled ? { dot: 'on', text: 'Thunder Testnet faucet is online' }
        : { dot: 'off', text: 'Faucet is off on this node' }

  return (
    <div className="fc">
      <div className="fc-wrap">
        <header className="fc-head">
          <div className="fc-badge"><span className={`fc-dot ${status.dot}`} />{status.text}</div>
          <h1 className="fc-title">Get test <span>THDR</span></h1>
          <p className="fc-sub">Free coins for the Thunder testnet, for trying the wallet and building apps. They have no value and exist only on the testnet.</p>
        </header>

        <div className="fc-grid">
          <section className="fc-card">
            {infoError ? (
              <div className="fc-off">
                <div className="fc-off-icon"><AlertTriangle size={24} /></div>
                <h2>Cannot reach the faucet</h2>
                <p>{infoError}. Check that the node and the ThunderScan API are running, then try again.</p>
                <button className="fc-ghost" style={{ margin: '18px auto 0' }} onClick={() => { setInfoError(''); void loadInfo() }}>Try again</button>
              </div>
            ) : info && !info.enabled ? (
              <div className="fc-off">
                <div className="fc-off-icon"><PowerOff size={24} /></div>
                <h2>The faucet is turned off</h2>
                <p>This node does not give out coins. Its operator can turn the faucet on by starting it with <code>--faucet</code>, and choose the limits with <code>--faucet-max</code> and <code>--faucet-cooldown</code>.</p>
              </div>
            ) : (
              <form onSubmit={submit} noValidate>
                <div className="fc-field">
                  <div className="fc-label"><label htmlFor="fc-address">Your wallet address</label><span>0x + 64 characters</span></div>
                  <div className={`fc-input ${trimmed && !addressOk ? 'bad' : ''}`}>
                    <input
                      id="fc-address" className="mono" placeholder="0x…" value={address} spellCheck={false} autoComplete="off"
                      onChange={e => { setAddress(e.target.value); if (phase.kind !== 'sending') setPhase({ kind: 'idle' }) }}
                    />
                    <button type="button" className="fc-ghost" onClick={paste}><ClipboardPaste size={14} /> Paste</button>
                  </div>
                  <div className={`fc-hint ${!trimmed ? '' : !addressOk ? 'bad' : wait ? 'warn' : 'ok'}`}>
                    {!trimmed ? 'Copy it from Thunder Wallet: tap the address on the balance card.'
                      : !addressOk ? `Not a Thunder address (${trimmed.length} of 66 characters)`
                        : wait ? <><AlertTriangle size={13} /> This address already got coins. It can ask again in {duration(wait)}.</>
                          : <><Check size={13} /> Valid address</>}
                  </div>
                </div>

                <div className="fc-field">
                  <div className="fc-label">
                    <label htmlFor="fc-amount">Amount</label>
                    <span>{max > 0n ? `Up to ${formatTHDR(max)} THDR per request` : <span className="fc-skel" />}</span>
                  </div>
                  <div className={`fc-input big ${amountError ? 'bad' : ''}`}>
                    <input
                      id="fc-amount" inputMode="decimal" placeholder="0" value={amount} autoComplete="off"
                      onChange={e => setAmount(e.target.value.replace(',', '.'))}
                    />
                    <span className="fc-unit">THDR</span>
                  </div>
                  <div className={`fc-hint ${amountError ? 'bad' : ''}`}>
                    {amountError || 'Any amount, down to 0.000000001 THDR.'}
                  </div>
                  <div className="fc-presets">
                    {presets.map(p => (
                      <button key={p.toString()} type="button" className={`fc-preset ${nano === p ? 'on' : ''}`} onClick={() => setAmount(plain(p))}>
                        {p === max ? `Max · ${formatTHDR(p)}` : formatTHDR(p)}
                      </button>
                    ))}
                  </div>
                </div>

                <button className="fc-submit" type="submit" disabled={!canSend}>
                  {phase.kind === 'sending'
                    ? <><span className="fc-spin" /> Sending…</>
                    : <><Droplet size={18} /> {nano !== null ? `Send ${formatTHDR(nano)} THDR` : 'Send THDR'}</>}
                </button>

                {phase.kind === 'error' && (
                  <div className="fc-result bad" role="alert">
                    <div className="fc-result-title"><X size={18} /> The faucet did not send anything</div>
                    <p>{phase.message}</p>
                  </div>
                )}

                {phase.kind === 'sent' && (
                  <div className="fc-result" role="status">
                    <div className="fc-result-title">
                      {phase.block === undefined ? <span className="fc-spin" style={{ color: 'var(--cyan)' }} /> : <Check size={18} color="var(--fc-ok)" />}
                      {phase.block === undefined ? `Sending ${formatTHDR(phase.amount)} THDR…`
                        : phase.failed ? 'The transfer was included but failed' : `${formatTHDR(phase.amount)} THDR arrived`}
                    </div>
                    <div className="fc-steps">
                      <div className="fc-step done"><span className="fc-step-icon"><Check size={13} /></span>Accepted by the node</div>
                      <div className={`fc-step ${phase.block === undefined ? '' : phase.failed ? 'fail' : 'done'}`}>
                        <span className="fc-step-icon">{phase.block === undefined ? <span className="fc-spin" style={{ width: 12, height: 12 }} /> : phase.failed ? <X size={13} /> : <Check size={13} />}</span>
                        {phase.block === undefined ? 'Waiting for the next block' : `In block #${phase.block.toLocaleString('en-US')}: final`}
                      </div>
                    </div>
                    <div className="fc-hash">
                      <code>{phase.hash}</code>
                      <button type="button" title="Copy transaction hash" aria-label="Copy transaction hash"
                        onClick={() => { void navigator.clipboard.writeText(phase.hash); setCopied(true); setTimeout(() => setCopied(false), 1500) }}>
                        {copied ? <Check size={15} /> : <Copy size={15} />}
                      </button>
                      <a href={`/thunderscan/testnet/tx/${phase.hash}`} target="_blank" rel="noreferrer" title="Open in ThunderScan" aria-label="Open in ThunderScan">
                        <ExternalLink size={15} />
                      </a>
                    </div>
                  </div>
                )}
              </form>
            )}
          </section>

          <aside>
            <section className="fc-card fc-side">
              <h3>This faucet</h3>
              <dl>
                <div className="fc-stat"><dt>Per request</dt><dd>{max > 0n ? `up to ${formatTHDR(max)} THDR` : '—'}</dd></div>
                <div className="fc-stat"><dt>Wait per address</dt><dd>{info?.cooldown_secs !== undefined ? duration(info.cooldown_secs) : '—'}</dd></div>
                <div className="fc-stat"><dt>Coins left</dt><dd>{balance !== null ? `${formatTHDR(balance, 2)} THDR` : '—'}</dd></div>
                <div className="fc-stat"><dt>Network</dt><dd>Thunder Testnet</dd></div>
              </dl>
            </section>
            <section className="fc-card fc-side">
              <h3>How it works</h3>
              <ol className="fc-list">
                <li><span>Paste the address from <b>Thunder Wallet</b>.</span></li>
                <li><span>Pick an amount, up to the limit above.</span></li>
                <li><span>The node sends it; it is <b>final</b> once the next block holds it.</span></li>
              </ol>
            </section>
          </aside>
        </div>
      </div>
    </div>
  )
}
