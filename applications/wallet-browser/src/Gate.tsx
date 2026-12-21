import { useCallback, useEffect, useState, type FormEvent, type ReactNode } from 'react'
import { LockKeyhole } from 'lucide-react'
import Onboarding from './Onboarding'
import type { Account } from './lib/keys'
import {
  MIN_PASSWORD_LENGTH, absorbLegacy, createVault, isUnlocked, loadAccounts, lock, readLegacyAccounts, touch, unlock, vaultExists,
} from './lib/vault'
import './index.css'

type State =
  | { stage: 'loading' }
  | { stage: 'broken'; message: string }
  | { stage: 'onboarding' }
  | { stage: 'set-password'; accounts: Account[]; migrating: boolean }
  | { stage: 'locked' }
  | { stage: 'unlocked'; accounts: Account[] }

export interface GateControls {
  accounts: Account[]
  setAccounts: (accounts: Account[]) => void
  lockNow: () => void
}

const messageOf = (err: unknown) => (err instanceof Error ? err.message : 'Something went wrong')

async function initialState(): Promise<State> {
  if (await vaultExists()) {
    return (await isUnlocked()) ? { stage: 'unlocked', accounts: await loadAccounts() } : { stage: 'locked' }
  }
  const legacy = await readLegacyAccounts()
  return legacy.length > 0 ? { stage: 'set-password', accounts: legacy, migrating: true } : { stage: 'onboarding' }
}

/** Shows its children only while the encrypted vault is unlocked. */
export default function Gate({ children }: { children: (controls: GateControls) => ReactNode }) {
  const [state, setState] = useState<State>({ stage: 'loading' })

  useEffect(() => {
    initialState().then(setState, err => setState({ stage: 'broken', message: messageOf(err) }))
  }, [])

  // While unlocked: activity extends the deadline, and passing it locks the UI.
  const unlocked = state.stage === 'unlocked'
  useEffect(() => {
    if (!unlocked) return
    let last = 0
    const onActivity = () => {
      if (Date.now() - last < 10_000) return
      last = Date.now()
      void touch()
    }
    onActivity()
    window.addEventListener('pointerdown', onActivity)
    window.addEventListener('keydown', onActivity)
    const timer = setInterval(async () => {
      if (!(await isUnlocked())) setState({ stage: 'locked' })
    }, 5_000)
    return () => {
      window.removeEventListener('pointerdown', onActivity)
      window.removeEventListener('keydown', onActivity)
      clearInterval(timer)
    }
  }, [unlocked])

  const setAccounts = useCallback((accounts: Account[]) => {
    setState(accounts.length > 0 ? { stage: 'unlocked', accounts } : { stage: 'onboarding' })
  }, [])
  const lockNow = useCallback(() => {
    void lock().then(() => setState({ stage: 'locked' }))
  }, [])

  switch (state.stage) {
    case 'loading':
      return <div className="app-container" style={{ display: 'flex', justifyContent: 'center', alignItems: 'center' }}>Loading...</div>
    case 'broken':
      return (
        <div className="app-container" style={{ padding: 24 }}>
          <p>Could not open the wallet data on this device: {state.message}. Nothing was deleted.</p>
        </div>
      )
    case 'onboarding':
      return <Onboarding onComplete={account => setState({ stage: 'set-password', accounts: [account], migrating: false })} />
    case 'set-password':
      return (
        <PasswordForm
          title="Set a password"
          text={
            state.migrating
              ? 'This version encrypts your keys. Choose a password to protect the wallet already on this device.'
              : 'It encrypts your wallet on this device. It cannot be recovered; only your seed phrase can restore the wallet.'
          }
          action="Protect Wallet"
          confirm
          onSubmit={async password => {
            await createVault(password, state.accounts)
            setAccounts(state.migrating ? await absorbLegacy() : await loadAccounts())
          }}
        />
      )
    case 'locked':
      return (
        <PasswordForm
          title="Wallet locked"
          text="Enter your password to continue."
          action="Unlock"
          onSubmit={async password => {
            const accounts = await unlock(password)
            // Finish a migration that was interrupted; never block unlocking on it.
            setAccounts(await absorbLegacy().catch(() => accounts))
          }}
        />
      )
    case 'unlocked':
      return <>{children({ accounts: state.accounts, setAccounts, lockNow })}</>
  }
}

interface PasswordFormProps {
  title: string
  text: string
  action: string
  confirm?: boolean
  onSubmit: (password: string) => Promise<void>
}

function PasswordForm({ title, text, action, confirm = false, onSubmit }: PasswordFormProps) {
  const [password, setPassword] = useState('')
  const [repeat, setRepeat] = useState('')
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    if (confirm && password.length < MIN_PASSWORD_LENGTH) return setError(`Use at least ${MIN_PASSWORD_LENGTH} characters`)
    if (confirm && password !== repeat) return setError('The passwords do not match')
    setError('')
    setBusy(true)
    try {
      await onSubmit(password)
    } catch (err) {
      setError(messageOf(err))
      setBusy(false)
    }
  }

  return (
    <div className="app-container" style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', padding: '32px 24px' }}>
      <form onSubmit={submit} style={{ width: '100%', display: 'flex', flexDirection: 'column', gap: 16 }}>
        <LockKeyhole size={40} color="var(--cyan)" style={{ alignSelf: 'center' }} />
        <h2 style={{ textAlign: 'center' }}>{title}</h2>
        <p style={{ color: 'var(--text-secondary)', textAlign: 'center', fontSize: 14 }}>{text}</p>
        <input
          className="input-field" type="password" placeholder="Password" aria-label="Password" autoFocus
          autoComplete={confirm ? 'new-password' : 'current-password'}
          value={password} onChange={e => setPassword(e.target.value)}
        />
        {confirm && (
          <input
            className="input-field" type="password" placeholder="Repeat password" aria-label="Repeat password"
            autoComplete="new-password" value={repeat} onChange={e => setRepeat(e.target.value)}
          />
        )}
        {error && <p role="alert" style={{ color: '#ff4d4f', fontSize: 13 }}>{error}</p>}
        <button className="btn-primary" type="submit" disabled={busy || !password}>
          {busy ? 'Please wait...' : action}
        </button>
      </form>
    </div>
  )
}
