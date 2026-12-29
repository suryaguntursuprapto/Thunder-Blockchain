import { useState } from 'react'

import { Plus, Download, Copy, Check, X, ShieldAlert } from 'lucide-react'
import { accountFromMnemonic, newMnemonic, type Account } from './lib/keys'
import './index.css'

interface OnboardingProps {
  onComplete: (account: Account) => void;
  onCancel?: () => void;
}

export default function Onboarding({ onComplete, onCancel }: OnboardingProps) {
  const [view, setView] = useState<'home' | 'create' | 'import'>('home')
  const [mnemonicInput, setMnemonicInput] = useState('')
  const [generatedMnemonic, setGeneratedMnemonic] = useState('')
  const [error, setError] = useState('')
  const [copied, setCopied] = useState(false)

  const handleCopy = () => {
    navigator.clipboard.writeText(generatedMnemonic)
    setCopied(true)
    setTimeout(() => setCopied(false), 2000)
  }

  const handleCreate = () => {
    setError('')
    setGeneratedMnemonic(newMnemonic())
    setView('create')
  }

  const finish = (phrase: string) => {
    setError('')
    try {
      onComplete(accountFromMnemonic(phrase))
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not open this wallet')
    }
  }

  const words = generatedMnemonic.split(' ')

  return (
    <div className="app-container">
      {onCancel && (
        <button className="icon-btn" onClick={onCancel} aria-label="Cancel" title="Cancel" style={{ position: 'absolute', top: 12, right: 12, zIndex: 2 }}>
          <X size={18} />
        </button>
      )}

      {view === 'home' && (
        <main className="main-content" style={{ padding: '24px' }}>
          <div className="centered">
            <img src="/logo.png" alt="Thunder" className="brand-logo" />
            <h1 className="brand-title" style={{ marginTop: 12 }}>Thunder Wallet</h1>
            <p className="brand-sub">Hold, send and stake THDR. Your keys stay encrypted on this device.</p>
          </div>
          <div className="stack">
            <button className="btn-primary btn-block" onClick={handleCreate}>
              <Plus size={18} /> Create a new wallet
            </button>
            <button className="btn-outline btn-block" onClick={() => setView('import')}>
              <Download size={18} /> Import a recovery phrase
            </button>
          </div>
        </main>
      )}

      {view === 'create' && (
        <main className="main-content" style={{ gap: 14 }}>
          <div>
            <h2 className="brand-title" style={{ fontSize: 19 }}>Your recovery phrase</h2>
            <p className="note" style={{ marginTop: 4 }}>Write these {words.length} words down in order and keep them offline.</p>
          </div>
          <div className="callout warning">
            <ShieldAlert size={16} />
            <span>Anyone with these words can take everything in the wallet. Thunder can never recover them for you.</span>
          </div>
          <div className="word-grid">
            {words.map((word, i) => (
              <div key={i} className="word">
                <span className="n">{i + 1}</span>
                <span className="w">{word}</span>
              </div>
            ))}
          </div>
          <button className="btn-ghost btn-sm" style={{ alignSelf: 'center' }} onClick={handleCopy}>
            {copied ? <Check size={14} /> : <Copy size={14} />}
            {copied ? 'Copied' : 'Copy to clipboard'}
          </button>
          {error && <p role="alert" className="status bad">{error}</p>}
          <div className="stack" style={{ marginTop: 'auto', gap: 4 }}>
            <button className="btn-primary btn-block" onClick={() => finish(generatedMnemonic)}>
              I have saved it
            </button>
            <button className="btn-ghost btn-block" onClick={() => setView('home')}>
              Back
            </button>
          </div>
        </main>
      )}

      {view === 'import' && (
        <main className="main-content" style={{ gap: 14 }}>
          <div>
            <h2 className="brand-title" style={{ fontSize: 19 }}>Import a wallet</h2>
            <p className="note" style={{ marginTop: 4 }}>Enter your 12- or 24-word recovery phrase, separated by spaces.</p>
          </div>
          <textarea
            className="input-field mono"
            placeholder="word1 word2 word3 …"
            aria-label="Recovery phrase"
            value={mnemonicInput}
            onChange={(e) => setMnemonicInput(e.target.value)}
            spellCheck={false}
            autoComplete="off"
            autoFocus
          />
          {error && <p role="alert" className="status bad">{error}</p>}
          <div className="stack" style={{ marginTop: 'auto', gap: 4 }}>
            <button className="btn-primary btn-block" onClick={() => finish(mnemonicInput)} disabled={!mnemonicInput.trim()}>
              Import Wallet
            </button>
            <button className="btn-ghost btn-block" onClick={() => setView('home')}>
              Back
            </button>
          </div>
        </main>
      )}
    </div>
  )
}
