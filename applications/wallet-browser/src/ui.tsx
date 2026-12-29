import type { ReactNode } from 'react'
import { ArrowLeft } from 'lucide-react'
import { avatarStyle } from './lib/display'

/** The bar at the top of every screen below home: back, title, and an optional action. */
export function PageHeader({ title, onBack, right }: { title: string; onBack: () => void; right?: ReactNode }) {
  return (
    <header className="header page">
      <button className="icon-btn" onClick={onBack} aria-label="Back" title="Back">
        <ArrowLeft size={18} />
      </button>
      <h2 className="header-title">{title}</h2>
      <div>{right}</div>
    </header>
  )
}

export function Avatar({ address, small = false }: { address: string; small?: boolean }) {
  return <span className={`avatar${small ? ' sm' : ''}`} style={avatarStyle(address)} aria-hidden="true" />
}

export function Empty({ icon, title, children }: { icon: ReactNode; title: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <div className="empty-icon">{icon}</div>
      <strong>{title}</strong>
      {children && <div>{children}</div>}
    </div>
  )
}

export function Loading({ text }: { text?: string }) {
  return (
    <div className="app-container">
      <div className="centered">
        <div className="spinner" role="status" aria-label="Loading" />
        {text && <p className="muted">{text}</p>}
      </div>
    </div>
  )
}
