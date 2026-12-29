import { lazy, Suspense } from 'react'
import { BrowserRouter as Router, Routes, Route } from 'react-router-dom'
import './App.css'
import { Landing, Docs, ComingSoon, Navbar, Footer } from './pages/Landing'
import { Faucet } from './pages/Faucet'

// The explorer is its own bundle: visitors of the website do not load it.
const ScanApp = lazy(() => import('./scan/ScanApp'))

// ── Main App ─────────────────────────────────────────────────── */
function App() {
  return (
    <Router>
      <Routes>
        <Route path="/" element={<><Navbar /><Landing /><Footer /></>} />
        <Route path="/docs" element={<><Navbar /><Docs /><Footer /></>} />
        <Route path="/faucet" element={<><Navbar /><Faucet /><Footer /></>} />
        <Route path="/coming-soon" element={<><Navbar /><ComingSoon /><Footer /></>} />

        <Route path="/thunderscan/*" element={<Suspense fallback={<div className="ts-boot" />}><ScanApp /></Suspense>} />
      </Routes>
    </Router>
  )
}

export default App
