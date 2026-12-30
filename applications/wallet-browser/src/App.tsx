import { useState, useEffect } from 'react'
import { ArrowUpRight, ArrowDownLeft, Coins, LayoutGrid, ChevronDown, Settings as SettingsIcon, Lock, Copy, Check, X, AlertTriangle, Plus, Activity, Info } from 'lucide-react'
import Onboarding from './Onboarding'
import QrCode from './QrCode'
import Settings from './Settings'
import TxDetails from './TxDetails'
import { Avatar, Empty, Loading, PageHeader } from './ui'
import { shortAddress } from './lib/display'
import { formatAmount, parseAmount } from './lib/amount'
import { MAINNET, MAX_HISTORY, TESTNET, explorerTxUrl, fetchGasPrice, fetchHistory, loadTestnet, maxFee, parseAddress, rpc, sendTx, type HistoryEntry, type TxRequest } from './lib/chain'
import { disconnectAddress } from './lib/dapp'
import type { Account } from './lib/keys'
import { addAccount, removeAccount } from './lib/vault'
import './index.css'

type Tab = 'tokens' | 'nfts' | 'activity'
type View = 'home' | 'send' | 'receive' | 'stake' | 'token_details' | 'tx_details' | 'onboarding' | 'settings'

const ACTIVE_KEY = 'thunder_active_wallet_index'

interface AppProps {
  wallets: Account[]
  onWalletsChange: (wallets: Account[]) => void
  onLock: () => void
}

const errorMessage = (err: unknown) => (err instanceof Error ? err.message : 'Something went wrong')

function App({ wallets, onWalletsChange, onLock }: AppProps) {
  const [activeWalletIndex, setActiveWalletIndex] = useState(() => Number(localStorage.getItem(ACTIVE_KEY)) || 0)
  const wallet = wallets[activeWalletIndex] ?? wallets[0]

  const [activeTab, setActiveTab] = useState<Tab>('tokens')
  const [view, setView] = useState<View>('home')
  const [poolAddress, setPoolAddress] = useState('')
  // The transaction opened from a history list, and the screen to go back to.
  const [openTx, setOpenTx] = useState<{ tx: HistoryEntry; from: View } | null>(null)

  // Network & Balance State
  // Mainnet is not live, so the testnet is the only network; its node can be
  // changed in Settings.
  const [network, setNetwork] = useState(TESTNET)
  useEffect(() => { void loadTestnet().then(setNetwork) }, [])
  const [showNetworkDropdown, setShowNetworkDropdown] = useState(false)
  const [historyLimit, setHistoryLimit] = useState(20)
  const [balance, setBalance] = useState('0.00')
  const [isLoading, setIsLoading] = useState(false)
  const [transactions, setTransactions] = useState<HistoryEntry[]>([])
  const [isLoadingActivity, setIsLoadingActivity] = useState(false)
  const [stakedBalance, setStakedBalance] = useState(0n)
  const [modal, setModal] = useState<{ show: boolean, type: 'success' | 'error' | 'confirm', message: string, onConfirm?: () => void }>({ show: false, type: 'success', message: '' })

  const selectAccount = (index: number) => {
    setActiveWalletIndex(index)
    localStorage.setItem(ACTIVE_KEY, index.toString())
  }

  const handleOnboardingComplete = async (account: Account) => {
    try {
      const updated = await addAccount(account)
      onWalletsChange(updated)
      selectAccount(updated.findIndex(w => w.address === account.address))
      setView('home')
    } catch (err) {
      setView('home')
      setModal({ show: true, type: 'error', message: errorMessage(err) })
    }
  }

  const handleAddAccount = async () => {
    setShowAccountDropdown(false)
    setView('onboarding')
  }

  const handleSwitchAccount = (index: number) => {
    selectAccount(index)
    setShowAccountDropdown(false)
  }

  const [showAccountDropdown, setShowAccountDropdown] = useState(false)

  // Fetch Live Balance
  useEffect(() => {
    const fetchBalance = async () => {
      if (!wallet) return
      try {
        if (network.chainId !== null) {
          const { balance } = await rpc<{ balance?: number | string }>(network, 'thunder_getBalance', { address: wallet.address })
          setBalance(formatAmount(BigInt(balance ?? 0), 4))

          const { validators } = await rpc<{ validators?: { address: string; stake: number | string }[] }>(network, 'thunder_getValidators')
          const mine = validators?.find(v => v.address.toLowerCase() === wallet.address.toLowerCase())
          setStakedBalance(BigInt(mine?.stake ?? 0))

          const info = await rpc<{ system_contracts?: { StakingPool?: string } }>(network, 'thunder_getSystemInfo')
          setPoolAddress(info.system_contracts?.StakingPool ?? '')
        } else {
          setBalance('0.00')
          setStakedBalance(0n)
        }
      } catch (err) {
        console.error('Failed to fetch balance', err)
        setBalance('0.00')
      }
    }

    fetchBalance()
    const interval = setInterval(fetchBalance, 5000)
    return () => clearInterval(interval)
  }, [wallet, network])

  // Fetch Activity
  useEffect(() => {
    let interval: ReturnType<typeof setInterval> | undefined
    const fetchActivity = async () => {
      if (!wallet || network.id !== 'testnet') {
        setTransactions([])
        return
      }

      try {
        // Only set loading on first fetch
        if (transactions.length === 0) setIsLoadingActivity(true)
        setTransactions(await fetchHistory(network, wallet.address, historyLimit))
      } catch (err) {
        console.error('Failed to fetch activity', err)
      } finally {
        setIsLoadingActivity(false)
      }
    }

    if (activeTab === 'activity' || view === 'token_details') {
      fetchActivity()
      interval = setInterval(fetchActivity, 5000)
    }
    return () => clearInterval(interval)
  }, [wallet, network, activeTab, view, historyLimit])

  // Send Form State
  const [sendTo, setSendTo] = useState('')
  const [sendAmount, setSendAmount] = useState('')

  // Stake Form State
  const [stakeAmount, setStakeAmount] = useState('')

  const [copied, setCopied] = useState(false)

  /** Show the full details, then sign on this device and submit. */
  const confirmAndSend = async (req: TxRequest, question: string, done: string, onSent: () => void) => {
    // The price shown is the price signed.
    const gasPrice = await fetchGasPrice(network)
    setModal({
      show: true,
      type: 'confirm',
      message: `${question} Network fee: up to ${formatAmount(maxFee(req.kind, gasPrice))} THDR.`,
      onConfirm: async () => {
        setModal({ show: false, type: 'confirm', message: '' })
        setIsLoading(true)
        try {
          const hash = await sendTx(network, wallet, req, gasPrice)
          onSent()
          setModal({ show: true, type: 'success', message: `${done} Transaction: ${hash}` })
        } catch (err) {
          setModal({ show: true, type: 'error', message: errorMessage(err) })
        } finally {
          setIsLoading(false)
        }
      }
    })
  }

  const handleSend = (e: React.FormEvent) => {
    e.preventDefault()
    try {
      const to = sendTo.trim()
      parseAddress(to)
      const value = parseAmount(sendAmount)
      // The whole address is shown: look-alike addresses match at the ends.
      void confirmAndSend({ kind: 'transfer', to, value }, `Send ${formatAmount(value)} THDR to ${to}?`, `Submitted ${formatAmount(value)} THDR.`, () => {
        setSendTo('')
        setSendAmount('')
        setView('home')
        setActiveTab('activity')
      })
    } catch (err) {
      setModal({ show: true, type: 'error', message: errorMessage(err) })
    }
  }

  const handleDepositPool = () => {
    try {
      if (!poolAddress) throw new Error('Staking pool is not yet available on this network.')
      const value = parseAmount(stakeAmount)
      void confirmAndSend({ kind: 'stake', to: poolAddress, value }, `Deposit ${formatAmount(value)} THDR into Thunder System Staking Pool?`, `Submitted a deposit of ${formatAmount(value)} THDR.`, () => {
        setStakeAmount('')
        setView('home')
      })
    } catch (err) {
      setModal({ show: true, type: 'error', message: errorMessage(err) })
    }
  }

  const handleRemoveAccount = () => {
    setModal({
      show: true,
      type: 'confirm',
      message: `Remove Account ${wallets.indexOf(wallet) + 1} from this device? You can only get it back with its recovery phrase.`,
      onConfirm: async () => {
        setModal({ show: false, type: 'confirm', message: '' })
        try {
          await disconnectAddress(wallet.address)
          const updated = await removeAccount(wallet.address)
          selectAccount(0)
          setView('home')
          onWalletsChange(updated)
        } catch (err) {
          setModal({ show: true, type: 'error', message: errorMessage(err) })
        }
      }
    })
  }

  const handleCopyAddress = () => {
    if (wallet) {
      navigator.clipboard.writeText(wallet.address)
      setCopied(true)
      setTimeout(() => setCopied(false), 2000)
    }
  }

  const renderHistory = () => (
    <>
      {transactions.map((tx: HistoryEntry, idx: number) => {
        const isSender = tx.from.toLowerCase() === wallet?.address.toLowerCase()
        const failed = tx.status === 'failed'
        const link = explorerTxUrl(network, tx.hash)
        const short = shortAddress(tx.hash)
        return (
          <div
            className="list-item clickable" key={`${tx.hash}-${idx}`}
            role="button" tabIndex={0} aria-label={`Details of ${isSender ? 'sent' : 'received'} ${tx.kind} ${short}`}
            onClick={() => { setOpenTx({ tx, from: view }); setView('tx_details') }}
            onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setOpenTx({ tx, from: view }); setView('tx_details') } }}
          >
            <div className="list-item-left">
              <div className={`list-item-icon ${failed ? 'failed' : isSender ? 'out' : 'in'}`}>
                {failed ? <X size={18} /> : isSender ? <ArrowUpRight size={18} /> : <ArrowDownLeft size={18} />}
              </div>
              <div style={{ minWidth: 0 }}>
                <div className="list-item-title">{isSender ? 'Send' : 'Receive'}</div>
                <div className="list-item-subtitle">
                  {tx.kind}
                  {failed && <span className="text-danger" title="It ran and was rolled back; the fee was still paid"> · Failed</span>}
                </div>
              </div>
            </div>
            <div className="list-item-right">
              {/* A failed transaction moved no coins. */}
              <div className={`list-item-title num ${failed ? 'amount-failed' : isSender ? '' : 'amount-in'}`}>
                {isSender ? '−' : '+'}{formatAmount(tx.value, 4)} THDR
              </div>
              <div className="list-item-subtitle mono">
                {link
                  ? <a href={link} target="_blank" rel="noreferrer" title="Open in ThunderScan" onClick={e => e.stopPropagation()}>{short}</a>
                  : short}
              </div>
            </div>
          </div>
        )
      })}
      {transactions.length >= historyLimit && historyLimit < MAX_HISTORY && (
        <button className="btn-ghost btn-sm btn-block" style={{ marginTop: 8 }} onClick={() => setHistoryLimit(Math.min(historyLimit * 2, MAX_HISTORY))}>
          Show more
        </button>
      )}
      {transactions.length >= MAX_HISTORY && (
        <p className="faint" style={{ textAlign: 'center', fontSize: 12, padding: '8px 0' }}>
          The node keeps the latest {MAX_HISTORY} here{network.explorerUrl ? '; ThunderScan shows the address in full.' : '.'}
        </p>
      )}
    </>
  )

  const renderActivity = (emptyTitle: string) => (
    <div className="activity-list">
      {isLoadingActivity && transactions.length === 0 ? (
        <><div className="skeleton" /><div className="skeleton" /><div className="skeleton" /></>
      ) : transactions.length > 0 ? (
        renderHistory()
      ) : (
        <Empty icon={<Activity size={20} />} title={emptyTitle}>Transactions you send or receive show up here.</Empty>
      )}
    </div>
  )

  const closeModal = () => setModal({ ...modal, show: false })

  const renderModal = () => {
    if (!modal.show) return null
    const kind = modal.type
    return (
      <div className="modal-overlay" onClick={closeModal}>
        <div className="modal-content" role="dialog" aria-modal="true" onClick={e => e.stopPropagation()}>
          <div className={`modal-icon-container ${kind}`}>
            {kind === 'success' ? <Check size={26} /> : kind === 'error' ? <X size={26} /> : <AlertTriangle size={24} />}
          </div>
          <h3 className="modal-title">{kind === 'success' ? 'Transaction Submitted' : kind === 'error' ? 'Something Went Wrong' : 'Please Confirm'}</h3>
          <p className="modal-message">{modal.message}</p>
          {kind === 'confirm' ? (
            <div className="row">
              <button className="btn-outline" onClick={closeModal}>Cancel</button>
              <button className="btn-primary" onClick={modal.onConfirm}>Confirm</button>
            </div>
          ) : (
            <button className="btn-outline btn-block" onClick={closeModal}>Close</button>
          )}
        </div>
      </div>
    )
  }

  if (view === 'send') {
    return (
      <div className="app-container">
        <PageHeader title="Send THDR" onBack={() => setView('home')} />
        <form className="main-content" onSubmit={handleSend}>
          <div className="stack grow">
            <div className="field">
              <label className="field-label" htmlFor="send-to">To</label>
              <input
                id="send-to" className="input-field mono" type="text" placeholder="0x… recipient address"
                value={sendTo} onChange={e => setSendTo(e.target.value)} spellCheck={false} autoComplete="off" autoFocus
              />
            </div>
            <div className="field">
              <label className="field-label" htmlFor="send-amount">Amount</label>
              <div className="input-affix">
                <input
                  id="send-amount" className="input-field input-lg num" type="text" inputMode="decimal" placeholder="0.0"
                  value={sendAmount} onChange={e => setSendAmount(e.target.value)} autoComplete="off"
                />
                <span className="affix">THDR</span>
              </div>
              <div className="field-hint"><span>Available</span><span className="num">{balance} THDR</span></div>
            </div>
          </div>
          <button className="btn-primary btn-block" type="submit" disabled={!sendTo.trim() || !sendAmount.trim()}>
            Review
          </button>
        </form>
        {renderModal()}
      </div>
    )
  }

  if (view === 'receive') {
    return (
      <div className="app-container">
        <PageHeader title="Receive THDR" onBack={() => setView('home')} />
        <main className="main-content" style={{ alignItems: 'center', gap: 16 }}>
          <div className="qr-frame">
            {wallet && <QrCode text={wallet.address} size={184} />}
          </div>
          <div style={{ textAlign: 'center' }}>
            <div style={{ fontWeight: 600 }}>Account {wallets.indexOf(wallet) + 1}</div>
            <div className="muted" style={{ fontSize: 12.5 }}>Only send THDR on {network.name} to this address.</div>
          </div>
          <div className="address-box">{wallet?.address}</div>
          <button className="btn-primary btn-block" onClick={handleCopyAddress} style={{ marginTop: 'auto' }}>
            {copied ? <Check size={18} /> : <Copy size={18} />}
            {copied ? 'Copied!' : 'Copy Address'}
          </button>
        </main>
        {renderModal()}
      </div>
    )
  }

  if (view === 'stake') {
    return (
      <div className="app-container">
        <PageHeader title="Staking Pool" onBack={() => setView('home')} />
        <main className="main-content">
          <div className="stack grow">
            <div className="callout info">
              <Info size={16} />
              <span>Stake THDR in the system staking pool to help secure the network.</span>
            </div>
            <div className="list-item boxed">
              <div className="list-item-left">
                <div className="list-item-icon" style={{ background: 'var(--cyan-soft)', color: 'var(--cyan)' }}><Coins size={18} /></div>
                <div style={{ minWidth: 0 }}>
                  <div className="list-item-title">{poolAddress ? 'Thunder System Staking Pool' : 'Detecting the staking pool…'}</div>
                  <div className="list-item-subtitle mono">{poolAddress ? shortAddress(poolAddress, 10, 8) : 'Asking the node'}</div>
                </div>
              </div>
            </div>
            {stakedBalance > 0n && (
              <div className="field-hint" style={{ padding: '0 4px' }}>
                <span>You have staked</span><span className="num" style={{ color: 'var(--cyan)' }}>{formatAmount(stakedBalance)} THDR</span>
              </div>
            )}
            <div className="field" style={{ marginTop: 4 }}>
              <label className="field-label" htmlFor="stake-amount">Amount to deposit</label>
              <div className="input-affix">
                <input
                  id="stake-amount" className="input-field input-lg num" type="text" inputMode="decimal" placeholder="0.0"
                  value={stakeAmount} onChange={e => setStakeAmount(e.target.value)} autoComplete="off"
                />
                <span className="affix">THDR</span>
              </div>
              <div className="field-hint"><span>Available</span><span className="num">{balance} THDR</span></div>
            </div>
          </div>
          <button className="btn-primary btn-block" onClick={handleDepositPool} disabled={!poolAddress || !stakeAmount.trim()}>
            Deposit to Pool
          </button>
        </main>
        {renderModal()}
      </div>
    )
  }

  if (isLoading) return <Loading text="Signing and sending…" />
  if (view === 'settings') {
    return (
      <>
        <Settings
          wallet={wallet}
          wallets={wallets}
          testnet={network}
          onTestnetChange={setNetwork}
          onRemoveAccount={handleRemoveAccount}
          onBack={() => setView('home')}
        />
        {renderModal()}
      </>
    )
  }
  if (view === 'onboarding') {
    return <Onboarding onComplete={handleOnboardingComplete} onCancel={() => setView('home')} />
  }

  if (view === 'tx_details' && openTx) {
    // The list refreshes every few seconds; show the latest copy of this one.
    const tx = transactions.find(t => t.hash === openTx.tx.hash) ?? openTx.tx
    return <TxDetails tx={tx} address={wallet.address} network={network} onBack={() => { setView(openTx.from); setOpenTx(null) }} />
  }

  if (view === 'token_details') {
    return (
      <div className="app-container">
        <PageHeader title="Thunder" onBack={() => setView('home')} />
        <main className="main-content">
          <div className="card" style={{ marginBottom: 16 }}>
            <div className="list-item-left" style={{ marginBottom: 16 }}>
              <div className="list-item-icon" style={{ width: 44, height: 44 }}><img src="/logo.png" alt="" /></div>
              <div>
                <div className="balance-amount" style={{ fontSize: 24 }}>{balance} <span className="symbol">THDR</span></div>
                {stakedBalance > 0n && <div className="balance-staked">Staked <strong className="num">{formatAmount(stakedBalance)} THDR</strong></div>}
              </div>
            </div>
            <div className="row">
              <button className="btn-primary btn-sm" onClick={() => setView('send')}><ArrowUpRight size={16} /> Send</button>
              <button className="btn-outline btn-sm" onClick={() => setView('receive')}><ArrowDownLeft size={16} /> Receive</button>
            </div>
          </div>
          <div className="settings-section" style={{ marginBottom: 0 }}>
            <h3>History</h3>
          </div>
          {renderActivity('No transactions yet')}
        </main>
        {renderModal()}
      </div>
    )
  }

  const accountNumber = wallets.indexOf(wallet) + 1

  return (
    <div className="app-container" onClick={() => { setShowNetworkDropdown(false); setShowAccountDropdown(false) }}>
      <header className="header">
        <div style={{ position: 'relative', justifySelf: 'start' }}>
          <button
            className="account-pill"
            aria-haspopup="menu"
            aria-expanded={showAccountDropdown}
            onClick={(e) => { e.stopPropagation(); setShowAccountDropdown(!showAccountDropdown); setShowNetworkDropdown(false) }}
          >
            <Avatar address={wallet.address} />
            Account {accountNumber}
            <ChevronDown size={14} className="chev" />
          </button>

          {showAccountDropdown && (
            <div className="network-dropdown" role="menu" onClick={e => e.stopPropagation()}>
              {wallets.map((w, idx) => (
                <div
                  key={w.address}
                  role="menuitem"
                  className={`network-item ${w.address === wallet.address ? 'selected' : ''}`}
                  onClick={() => handleSwitchAccount(idx)}
                >
                  <Avatar address={w.address} small />
                  <span>Account {idx + 1}</span>
                  <span className="end mono">{shortAddress(w.address, 4, 4)}</span>
                  {w.address === wallet.address && <Check size={14} style={{ color: 'var(--accent)' }} />}
                </div>
              ))}
              <div className="dropdown-sep" />
              <div className="network-item accent" role="menuitem" onClick={() => { void handleAddAccount() }}>
                <Plus size={16} /> Add Account
              </div>
            </div>
          )}
        </div>

        <div className="header-actions">
          <button className="icon-btn" onClick={onLock} title="Lock wallet" aria-label="Lock wallet">
            <Lock size={17} />
          </button>
          <button className="icon-btn" onClick={() => setView('settings')} title="Settings" aria-label="Settings">
            <SettingsIcon size={17} />
          </button>
        </div>
      </header>

      <main className="main-content">
        <div className="view-container">
          <section className="balance-section">
            <div className="balance-top">
              <div
                className="network-selector"
                role="button"
                aria-haspopup="menu"
                onClick={(e) => { e.stopPropagation(); setShowNetworkDropdown(!showNetworkDropdown); setShowAccountDropdown(false) }}
              >
                <span className="network-dot" />
                <span className="network-name">{network.name}</span>
                <ChevronDown size={13} />

                {showNetworkDropdown && (
                  <div className="network-dropdown" role="menu">
                    <div className="network-item selected" role="menuitem" onClick={() => setShowNetworkDropdown(false)}>
                      <span className="network-dot" />
                      {network.name}
                      <Check size={14} style={{ marginLeft: 'auto', color: 'var(--accent)' }} />
                    </div>
                    {/* Shown so people know it is coming; nothing can be sent there yet. */}
                    <div className="network-item" role="menuitem" aria-disabled="true" title="Mainnet is not live yet"
                      onClick={e => e.stopPropagation()}>
                      <span className="network-dot off" />
                      {MAINNET.name}
                      <span className="end">Coming soon</span>
                    </div>
                  </div>
                )}
              </div>
              <button className="chip mono" onClick={(e) => { e.stopPropagation(); handleCopyAddress() }} title="Copy address">
                {shortAddress(wallet.address)}
                {copied ? <Check size={12} /> : <Copy size={12} />}
              </button>
            </div>

            <div className="balance-label">Balance</div>
            <h1 className="balance-amount">{balance} <span className="symbol">{network.symbol}</span></h1>
            {stakedBalance > 0n && (
              <div className="balance-staked">
                Staked <strong className="num">{formatAmount(stakedBalance)} {network.symbol}</strong>
              </div>
            )}
          </section>

          <section className="action-buttons">
            <button className="action-btn" onClick={() => setView('send')}>
              <span className="action-icon"><ArrowUpRight size={18} /></span>
              Send
            </button>
            <button className="action-btn" onClick={() => setView('receive')}>
              <span className="action-icon"><ArrowDownLeft size={18} /></span>
              Receive
            </button>
            <button className="action-btn" onClick={() => setView('stake')}>
              <span className="action-icon"><Coins size={18} /></span>
              Stake
            </button>
          </section>

          <div className="tabs" role="tablist">
            {(['tokens', 'nfts', 'activity'] as const).map(tab => (
              <div
                key={tab}
                role="tab"
                aria-selected={activeTab === tab}
                className={`tab ${activeTab === tab ? 'active' : ''}`}
                onClick={() => setActiveTab(tab)}
              >
                {tab === 'tokens' ? 'Tokens' : tab === 'nfts' ? 'NFTs' : 'Activity'}
              </div>
            ))}
          </div>

          {activeTab === 'tokens' && (
            <div className="token-list">
              <div className="list-item clickable" onClick={() => setView('token_details')}>
                <div className="list-item-left">
                  <div className="list-item-icon"><img src="/logo.png" alt="" /></div>
                  <div>
                    <div className="list-item-title">Thunder</div>
                    <div className="list-item-subtitle">{network.name}</div>
                  </div>
                </div>
                <div className="list-item-right">
                  <div className="list-item-title num">{balance} THDR</div>
                  {stakedBalance > 0n && <div className="list-item-subtitle num">{formatAmount(stakedBalance, 4)} staked</div>}
                </div>
              </div>
            </div>
          )}

          {activeTab === 'nfts' && (
            <Empty icon={<LayoutGrid size={20} />} title="No NFTs yet">NFTs are not supported by this wallet yet.</Empty>
          )}

          {activeTab === 'activity' && renderActivity('No recent activity')}

        </div>
      </main>

      {renderModal()}
    </div>
  )
}

export default App
