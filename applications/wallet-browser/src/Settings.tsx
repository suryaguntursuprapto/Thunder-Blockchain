import { useEffect, useState, type FormEvent, type ReactNode } from 'react'
import { CheckCircle2, Globe, ShieldAlert, XCircle } from 'lucide-react'
import { TESTNET, checkServiceUrl, permissionFor, resetTestnet, rpc, saveTestnet, type Network } from './lib/chain'
import { connectedSites, disconnectSite } from './lib/dapp'
import type { Account } from './lib/keys'
import { MIN_PASSWORD_LENGTH, changePassword, revealAccounts } from './lib/vault'
import { PageHeader } from './ui'
import { shortAddress } from './lib/display'

interface SettingsProps {
  wallet: Account
  wallets: Account[]
  testnet: Network
  onTestnetChange: (network: Network) => void
  onRemoveAccount: () => void
  onBack: () => void
}

const messageOf = (err: unknown) => (err instanceof Error ? err.message : 'Something went wrong')

function Section({ title, danger = false, children }: { title: string; danger?: boolean; children: ReactNode }) {
  return (
    <section className={`settings-section${danger ? ' danger' : ''}`}>
      <h3>{title}</h3>
      <div className="card stack">{children}</div>
    </section>
  )
}

function Result({ value }: { value: { ok: boolean; text: string } | null }) {
  if (!value) return null
  return (
    <p role="status" className={`status ${value.ok ? 'ok' : 'bad'}`}>
      {value.ok ? <CheckCircle2 size={14} /> : <XCircle size={14} />}
      <span>{value.text}</span>
    </p>
  )
}

/** The sites that can see an account, and a way to cut them off. */
function ConnectedSites({ wallets }: { wallets: Account[] }) {
  const [sites, setSites] = useState<{ origin: string; address: string }[] | null>(null)
  const refresh = () => connectedSites().then(setSites)
  useEffect(() => { void refresh() }, [])

  if (!sites) return null
  if (sites.length === 0) return <p className="note">No site is connected. A site has to ask, and you approve, before it can see an address.</p>
  return (
    <div style={{ margin: '-4px -8px' }}>
      {sites.map(site => {
        const index = wallets.findIndex(w => w.address === site.address)
        return (
          <div key={site.origin} className="list-item" style={{ padding: '8px' }}>
            <div className="list-item-left">
              <div className="list-item-icon" style={{ width: 32, height: 32, borderRadius: 9 }}><Globe size={16} /></div>
              <div style={{ minWidth: 0 }}>
                <div className="list-item-title" style={{ whiteSpace: 'normal', overflowWrap: 'anywhere', fontSize: 13 }}>{site.origin}</div>
                <div className="list-item-subtitle">sees {index >= 0 ? `Account ${index + 1}` : shortAddress(site.address)}</div>
              </div>
            </div>
            <button className="btn-outline btn-sm" onClick={async () => { await disconnectSite(site.origin); await refresh() }}>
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
        <div className="callout warning" style={{ marginBottom: 10 }}>
          <ShieldAlert size={16} />
          <span>Anyone who sees this can take everything in the account. Write it down offline; never paste it into a website.</span>
        </div>
        <div data-testid="secret" className="secret-box" style={{ marginBottom: 10 }}>
          {secret}
        </div>
        <button className="btn-outline btn-sm" onClick={() => { setSecret(null); setWhat(null) }}>Hide</button>
      </div>
    )
  }
  if (what) {
    return (
      <form onSubmit={reveal} className="stack">
        <p className="note">Enter your password to show the {what === 'phrase' ? 'recovery phrase' : 'private key'} of this account.</p>
        <input className="input-field" type="password" autoComplete="current-password" placeholder="Password" value={password} onChange={e => setPassword(e.target.value)} autoFocus />
        <div className="row">
          <button type="submit" className="btn-primary btn-sm" disabled={!password}>Show</button>
          <button type="button" className="btn-outline btn-sm" onClick={() => { setWhat(null); setResult(null) }}>Cancel</button>
        </div>
        <Result value={result} />
      </form>
    )
  }
  return (
    <>
      <p className="note">Needs your password. Nobody from Thunder will ever ask you for these.</p>
      {!wallet.mnemonic && <p className="note">This account was imported from a private key; it has no recovery phrase.</p>}
      <div className="row">
        {wallet.mnemonic && <button className="btn-outline btn-sm" onClick={() => setWhat('phrase')}>Show recovery phrase</button>}
        <button className="btn-outline btn-sm" onClick={() => setWhat('key')}>Show private key</button>
      </div>
    </>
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
    <form onSubmit={submit} className="stack">
      <input className="input-field" type="password" autoComplete="current-password" placeholder="Current password" value={current} onChange={e => setCurrent(e.target.value)} />
      <input className="input-field" type="password" autoComplete="new-password" placeholder={`New password (at least ${MIN_PASSWORD_LENGTH} characters)`} value={next} onChange={e => setNext(e.target.value)} />
      <input className="input-field" type="password" autoComplete="new-password" placeholder="Repeat the new password" value={repeat} onChange={e => setRepeat(e.target.value)} />
      <button type="submit" className="btn-primary btn-sm" style={{ alignSelf: 'flex-start' }} disabled={busy || !current || !next}>{busy ? 'Changing…' : 'Change password'}</button>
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
    <form onSubmit={save} className="stack">
      <div className="field">
        <label className="field-label" htmlFor="rpc">Node (JSON-RPC)</label>
        <input id="rpc" className="input-field mono" value={rpcUrl} onChange={e => setRpcUrl(e.target.value)} spellCheck={false} />
      </div>
      <div className="field">
        <label className="field-label" htmlFor="explorer">ThunderScan</label>
        <input id="explorer" className="input-field mono" value={explorerUrl} onChange={e => setExplorerUrl(e.target.value)} spellCheck={false} />
      </div>
      <p className="note">
        Transactions are always signed for chain {String(TESTNET.chainId)}, whichever node you choose. Use https:// for any node
        that is not on this computer.
      </p>
      <div className="row">
        <button type="submit" className="btn-primary btn-sm">Save</button>
        <button type="button" className="btn-outline btn-sm" onClick={reset}>Use default</button>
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
      <PageHeader title="Settings" onBack={onBack} />
      <main className="main-content">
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
        <Section title={`Remove Account ${number}`} danger>
          <p className="note">Removes the account from this device and disconnects its sites. Only its recovery phrase or private key can bring it back.</p>
          <button className="btn-danger btn-sm" style={{ alignSelf: 'flex-start' }} onClick={onRemoveAccount}>Remove Account {number}</button>
        </Section>
      </main>
    </div>
  )
}
