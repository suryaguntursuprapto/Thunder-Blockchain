import { useEffect, useState, type CSSProperties, type FormEvent, type ReactNode } from 'react'
import { ArrowLeft } from 'lucide-react'
import { TESTNET, checkServiceUrl, permissionFor, resetTestnet, rpc, saveTestnet, type Network } from './lib/chain'
import { connectedSites, disconnectSite } from './lib/dapp'
import type { Account } from './lib/keys'
import { MIN_PASSWORD_LENGTH, changePassword, revealAccounts } from './lib/vault'

interface SettingsProps {
  wallet: Account
  wallets: Account[]
  testnet: Network
  onTestnetChange: (network: Network) => void
  onRemoveAccount: () => void
  onBack: () => void
}

const messageOf = (err: unknown) => (err instanceof Error ? err.message : 'Something went wrong')

const input: CSSProperties = {
  width: '100%', padding: '10px 12px', borderRadius: 8, border: '1px solid var(--border)',
  background: 'var(--bg-secondary)', color: 'white', marginBottom: 8, fontSize: '0.9rem',
}
const button: CSSProperties = {
  padding: '10px 14px', borderRadius: 10, background: 'var(--cyan-dim)', border: '1px solid var(--cyan)',
  color: 'var(--cyan)', fontWeight: 600, cursor: 'pointer', fontSize: '0.85rem',
}
const quiet: CSSProperties = { ...button, background: 'transparent', border: '1px solid var(--border)', color: 'var(--text-primary)' }
const danger: CSSProperties = { ...button, background: 'rgba(255, 77, 79, 0.1)', border: '1px solid rgba(255, 77, 79, 0.4)', color: '#ff4d4f' }
const note: CSSProperties = { fontSize: '0.8rem', color: 'var(--text-secondary)', marginBottom: 10, lineHeight: 1.4 }

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section style={{ marginBottom: 28 }}>
      <h3 style={{ fontSize: 13, textTransform: 'uppercase', letterSpacing: '1px', color: 'var(--text-secondary)', marginBottom: 12 }}>{title}</h3>
      {children}
    </section>
  )
}

function Result({ value }: { value: { ok: boolean; text: string } | null }) {
  if (!value) return null
  return <p role="status" style={{ fontSize: '0.8rem', marginTop: 4, color: value.ok ? 'var(--cyan)' : '#ff4d4f', overflowWrap: 'anywhere' }}>{value.text}</p>
}

/** The sites that can see an account, and a way to cut them off. */
function ConnectedSites({ wallets }: { wallets: Account[] }) {
  const [sites, setSites] = useState<{ origin: string; address: string }[] | null>(null)
  const refresh = () => connectedSites().then(setSites)
  useEffect(() => { void refresh() }, [])

  if (!sites) return null
  if (sites.length === 0) return <p style={note}>No site is connected. A site has to ask, and you approve, before it can see an address.</p>
  return (
    <div>
      {sites.map(site => {
        const index = wallets.findIndex(w => w.address === site.address)
        return (
          <div key={site.origin} className="list-item" style={{ gap: 8 }}>
            <div style={{ minWidth: 0 }}>
              <div className="list-item-title" style={{ overflowWrap: 'anywhere' }}>{site.origin}</div>
              <div className="list-item-subtitle">sees {index >= 0 ? `Account ${index + 1}` : site.address}</div>
            </div>
            <button style={quiet} onClick={async () => { await disconnectSite(site.origin); await refresh() }}>
              Disconnect
            </button>
          </div>
        )
      })}
    </div>
  )
}

/** Shows the recovery phrase or private key after the password is entered again. */
function Backup({ wallet }: { wallet: Account }) {
  const [what, setWhat] = useState<'phrase' | 'key' | null>(null)
  const [password, setPassword] = useState('')
  const [secret, setSecret] = useState<string | null>(null)
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null)

  // Secrets do not stay on screen: hidden after a minute or when leaving.
  useEffect(() => {
    if (!secret) return
    const timer = setTimeout(() => setSecret(null), 60_000)
    return () => clearTimeout(timer)
  }, [secret])
  useEffect(() => { setSecret(null); setWhat(null) }, [wallet.address])

  const reveal = async (e: FormEvent) => {
    e.preventDefault()
    try {
      const account = (await revealAccounts(password)).find(a => a.address === wallet.address)
      if (!account) throw new Error('This account is no longer in the wallet')
      setSecret(what === 'phrase' ? account.mnemonic ?? '' : account.privateKey)
      setResult(null)
    } catch (err) {
      setResult({ ok: false, text: messageOf(err) })
    } finally {
      setPassword('')
    }
  }

  if (secret) {
    return (
      <div>
        <p style={{ ...note, color: '#ffb400' }}>
          Anyone who sees this can take everything in the account. Write it down offline; never paste it into a website.
        </p>
        <div data-testid="secret" className="mono" style={{ padding: 12, borderRadius: 8, background: 'var(--bg-secondary)', border: '1px solid var(--border)', overflowWrap: 'anywhere', marginBottom: 10, userSelect: 'all' }}>
          {secret}
        </div>
        <button style={quiet} onClick={() => { setSecret(null); setWhat(null) }}>Hide</button>
      </div>
    )
  }
  if (what) {
    return (
      <form onSubmit={reveal}>
        <p style={note}>Enter your password to show the {what === 'phrase' ? 'recovery phrase' : 'private key'} of this account.</p>
        <input style={input} type="password" autoComplete="current-password" placeholder="Password" value={password} onChange={e => setPassword(e.target.value)} autoFocus />
        <div style={{ display: 'flex', gap: 8 }}>
          <button type="submit" style={button}>Show</button>
          <button type="button" style={quiet} onClick={() => { setWhat(null); setResult(null) }}>Cancel</button>
        </div>
        <Result value={result} />
      </form>
    )
  }
  return (
    <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
      {wallet.mnemonic
        ? <button style={quiet} onClick={() => setWhat('phrase')}>Show recovery phrase</button>
        : <p style={note}>This account was imported from a private key; it has no recovery phrase.</p>}
      <button style={quiet} onClick={() => setWhat('key')}>Show private key</button>
    </div>
  )
}

function ChangePassword() {
  const [current, setCurrent] = useState('')
  const [next, setNext] = useState('')
  const [repeat, setRepeat] = useState('')
  const [busy, setBusy] = useState(false)
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    if (next !== repeat) return setResult({ ok: false, text: 'The new passwords do not match' })
    setBusy(true)
    try {
      await changePassword(current, next)
      setResult({ ok: true, text: 'Password changed. Use the new one from now on.' })
      setCurrent(''); setNext(''); setRepeat('')
    } catch (err) {
      setResult({ ok: false, text: messageOf(err) })
    } finally {
      setBusy(false)
    }
  }

  return (
    <form onSubmit={submit}>
      <input style={input} type="password" autoComplete="current-password" placeholder="Current password" value={current} onChange={e => setCurrent(e.target.value)} />
      <input style={input} type="password" autoComplete="new-password" placeholder={`New password (at least ${MIN_PASSWORD_LENGTH} characters)`} value={next} onChange={e => setNext(e.target.value)} />
      <input style={input} type="password" autoComplete="new-password" placeholder="Repeat the new password" value={repeat} onChange={e => setRepeat(e.target.value)} />
      <button type="submit" style={button} disabled={busy}>{busy ? 'Changing…' : 'Change password'}</button>
      <Result value={result} />
    </form>
  )
}

/** Which node and explorer the testnet uses. */
function TestnetNode({ testnet, onChange }: { testnet: Network; onChange: (network: Network) => void }) {
  const [rpcUrl, setRpcUrl] = useState(testnet.rpcUrl)
  const [explorerUrl, setExplorerUrl] = useState(testnet.explorerUrl)
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null)

  const save = async (e: FormEvent) => {
    e.preventDefault()
    try {
      const node = checkServiceUrl(rpcUrl, 'node')
      checkServiceUrl(explorerUrl, 'explorer')
      // Asked right away, while the click still counts as the user's.
      const wanted = permissionFor(node)
      if (wanted && typeof chrome !== 'undefined' && chrome.permissions) {
        if (!(await chrome.permissions.request({ origins: [wanted] }))) {
          throw new Error('The wallet needs permission to talk to that node')
        }
      }
      const updated = await saveTestnet({ rpcUrl: node, explorerUrl })
      const old = permissionFor(testnet.rpcUrl)
      if (old && old !== wanted && typeof chrome !== 'undefined' && chrome.permissions) {
        await chrome.permissions.remove({ origins: [old] })
      }
      onChange(updated)
      setResult(await checkChain(updated))
    } catch (err) {
      setResult({ ok: false, text: messageOf(err) })
    }
  }

  const reset = async () => {
    await resetTestnet()
    const old = permissionFor(testnet.rpcUrl)
    if (old && typeof chrome !== 'undefined' && chrome.permissions) await chrome.permissions.remove({ origins: [old] })
    setRpcUrl(TESTNET.rpcUrl)
    setExplorerUrl(TESTNET.explorerUrl)
    onChange(TESTNET)
    setResult({ ok: true, text: 'Back to the node on this computer.' })
  }

  return (
    <form onSubmit={save}>
      <label style={note} htmlFor="rpc">Node (JSON-RPC)</label>
      <input id="rpc" style={input} value={rpcUrl} onChange={e => setRpcUrl(e.target.value)} spellCheck={false} />
      <label style={note} htmlFor="explorer">ThunderScan</label>
      <input id="explorer" style={input} value={explorerUrl} onChange={e => setExplorerUrl(e.target.value)} spellCheck={false} />
      <p style={note}>
        Transactions are always signed for chain {String(TESTNET.chainId)}, whichever node you choose. Use https:// for any node
        that is not on this computer.
      </p>
      <div style={{ display: 'flex', gap: 8 }}>
        <button type="submit" style={button}>Save</button>
        <button type="button" style={quiet} onClick={reset}>Use default</button>
      </div>
      <Result value={result} />
    </form>
  )
}

/** Whether the node answers, and is on the chain the wallet signs for. */
async function checkChain(network: Network): Promise<{ ok: boolean; text: string }> {
  try {
    const { chain_id } = await rpc<{ chain_id: number | string }>(network, 'thunder_chainId')
    if (BigInt(chain_id) !== network.chainId) {
      return { ok: false, text: `Saved, but that node is on chain ${chain_id}, not ${network.chainId}: it will refuse this wallet's transactions.` }
    }
    return { ok: true, text: 'Saved. The node answers and is on the right chain.' }
  } catch {
    return { ok: false, text: 'Saved, but the node does not answer right now.' }
  }
}

export default function Settings({ wallet, wallets, testnet, onTestnetChange, onRemoveAccount, onBack }: SettingsProps) {
  const number = wallets.indexOf(wallet) + 1
  return (
    <div className="app-container">
      <header className="header" style={{ justifyContent: 'flex-start', gap: 16 }}>
        <ArrowLeft size={20} style={{ cursor: 'pointer' }} onClick={onBack} aria-label="Back" />
        <h2 style={{ fontSize: '1.1rem' }}>Settings</h2>
      </header>
      <main className="main-content" style={{ overflowY: 'auto' }}>
        <Section title="Connected sites">
          <ConnectedSites wallets={wallets} />
        </Section>
        <Section title={`Back up Account ${number}`}>
          <Backup wallet={wallet} />
        </Section>
        <Section title="Password">
          <ChangePassword />
        </Section>
        <Section title="Testnet node">
          <TestnetNode testnet={testnet} onChange={onTestnetChange} />
        </Section>
        <Section title={`Remove Account ${number}`}>
          <p style={note}>Removes the account from this device and disconnects its sites. Only its recovery phrase or private key can bring it back.</p>
          <button style={danger} onClick={onRemoveAccount}>Remove Account {number}</button>
        </Section>
      </main>
    </div>
  )
}
