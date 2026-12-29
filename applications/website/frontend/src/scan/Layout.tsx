import { useEffect, useState } from 'react'
import { Link, NavLink, Outlet, useLocation } from 'react-router-dom'
import { AlertTriangle, ArrowUpRight, Menu, X } from 'lucide-react'
import { ApiError } from '../lib/api'
import { count, NETWORK_BASE, paths } from './format'
import { useApi } from './hooks'
import Search from './Search'
import { StatsContext } from './stats'
import type { Stats } from './types'
import './scan.css'

const NAV = [
  { to: paths.home, label: 'Overview', end: true },
  { to: `${NETWORK_BASE}/blocks`, label: 'Blocks' },
  { to: `${NETWORK_BASE}/txs`, label: 'Transactions' },
  { to: paths.validators, label: 'Validators' },
  { to: paths.developers, label: 'Developers' },
]

export default function Layout() {
  const stats = useApi<Stats>('/api/stats', 4000)
  const location = useLocation()
  const testnet = location.pathname.startsWith(NETWORK_BASE)
  const home = location.pathname.replace(/\/$/, '') === NETWORK_BASE
  const [open, setOpen] = useState(false)
  const [scrolled, setScrolled] = useState(false)

  useEffect(() => { setOpen(false); window.scrollTo(0, 0) }, [location.pathname])
  useEffect(() => {
    const onScroll = () => setScrolled(window.scrollY > 8)
    window.addEventListener('scroll', onScroll, { passive: true })
    return () => window.removeEventListener('scroll', onScroll)
  }, [])

  const down = stats.error !== undefined
  const live = !down && stats.data

  return (
    <StatsContext.Provider value={stats}>
      <div className="ts">
        <header className={`ts-nav ${scrolled ? 'scrolled' : ''}`}>
          <div className="ts-nav-inner">
            <Link to={paths.home} className="ts-brand">
              <img src="/logo.png" alt="" />
              <span>Thunder<b>Scan</b></span>
            </Link>

            {testnet && (
              <nav className={`ts-links ${open ? 'open' : ''}`} aria-label="ThunderScan">
                {NAV.map(n => <NavLink key={n.to} to={n.to} end={n.end} className={({ isActive }) => isActive ? 'active' : ''}>{n.label}</NavLink>)}
              </nav>
            )}

            <div className="ts-nav-end">
              {testnet && !home && <div className="ts-nav-search"><Search /></div>}
              <div className="ts-network" role="group" aria-label="Network">
                <NavLink to={NETWORK_BASE} className={testnet ? 'active' : ''}>
                  <span className={`ts-pulse ${live ? 'on' : down ? 'off' : ''}`} />Testnet
                </NavLink>
                <NavLink to="/thunderscan/mainnet">Mainnet</NavLink>
              </div>
              {testnet && (
                <button className="ts-menu" aria-label={open ? 'Close menu' : 'Open menu'} aria-expanded={open} onClick={() => setOpen(!open)}>
                  {open ? <X size={18} /> : <Menu size={18} />}
                </button>
              )}
            </div>
          </div>
        </header>

        {testnet && down && (
          <div className="ts-banner" role="alert">
            <AlertTriangle size={15} />
            {stats.error instanceof ApiError && stats.error.status === 503
              ? 'The Thunder node is not responding. What you see may be out of date.'
              : 'ThunderScan cannot reach its API. What you see may be out of date.'}
          </div>
        )}

        <main className="ts-main">
          <Outlet />
        </main>

        <footer className="ts-footer">
          <div className="ts-footer-inner">
            <span>ThunderScan · Thunder Testnet{live ? ` · block #${count(live.blockHeight)}` : ''}</span>
            <span className="ts-footer-links">
              <Link to="/faucet">Faucet</Link>
              <Link to="/docs">Docs</Link>
              <Link to="/">Thunder website <ArrowUpRight size={12} /></Link>
            </span>
          </div>
        </footer>
      </div>
    </StatsContext.Provider>
  )
}
