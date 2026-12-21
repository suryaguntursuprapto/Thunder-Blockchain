import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import App from './App.tsx'
import Approval from './Approval.tsx'
import Gate from './Gate.tsx'

const approvalId = new URLSearchParams(window.location.search).get('approve')

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Gate>
      {({ accounts, setAccounts, lockNow }) =>
        approvalId
          ? <Approval id={approvalId} accounts={accounts} />
          : <App wallets={accounts} onWalletsChange={setAccounts} onLock={lockNow} />
      }
    </Gate>
  </StrictMode>,
)
