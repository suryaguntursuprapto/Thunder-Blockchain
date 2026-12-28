import { useEffect, useState } from 'react'
import { Link, useLocation } from 'react-router-dom'
import { motion } from 'framer-motion'
import '../App.css'
import { api, ApiError, formatTHDR, isHex32 } from '../lib/api'

/* ══════════════════════════════════════════════════════════════════
   ThunderScan — Block Explorer v2.0 (Clean & Futuristic)
   ══════════════════════════════════════════════════════════════════ */

// Helper: Network Toggle
function ScanNetworkToggle() {
  const location = useLocation()
  const isTestnet = location.pathname.includes('testnet')
  return (
    <div className="scan-network-toggle">
      <Link to="/thunderscan/mainnet" className={`scan-network-btn ${!isTestnet ? 'active' : ''}`}>
        Mainnet
      </Link>
      <Link to="/thunderscan/testnet" className={`scan-network-btn ${isTestnet ? 'active' : ''}`}>
        Testnet
      </Link>
    </div>
  )
}

// Helper: format hex address
function fmtAddr(addr: string) {
  if (!addr) return '0x0000...0000';
  if (addr.length < 10) return addr;
  return addr.slice(0, 6) + '...' + addr.slice(-4)
}

// Helper: format hex hash
function fmtHash(hash: string) {
  if (!hash) return '0x00000000...0000';
  if (hash.length < 14) return hash;
  return hash.slice(0, 10) + '...' + hash.slice(-4)
}

// Reusable: Copy button
function CopyBtn({ text }: { text: string }) {
  const [copied, setCopied] = useState(false)
  return (
    <button
      onClick={(e) => { e.stopPropagation(); navigator.clipboard.writeText(text); setCopied(true); setTimeout(() => setCopied(false), 1500); }}
      style={{ background: 'transparent', border: 'none', cursor: 'pointer', color: copied ? 'var(--green)' : 'var(--text-tertiary)', padding: '4px', transition: 'color 0.2s' }}
      title="Copy"
    >
      {copied ? (
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2"><polyline points="20 6 9 17 4 12"></polyline></svg>
      ) : (
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2"><rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path></svg>
      )}
    </button>
  )
}

// Reusable: Detail Row
function DetailRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="scan-detail-row">
      <div className="scan-detail-label">{label}</div>
      <div className="scan-detail-value">{children}</div>
    </div>
  )
}

// Reusable: Transaction Row
function TxRow({ tx, onTxClick, onAddrClick, timestamp }: { tx: any; onTxClick: (hash: string) => void; onAddrClick: (addr: string) => void; timestamp?: number }) {
  const ts = timestamp || tx.timestamp;
  return (
    <div className="scan-row">
      <div className="scan-row-icon tx-icon">Tx</div>
      <div className="scan-row-main" style={{ flex: 1.5 }}>
        <div className="scan-row-title">
          <a href="#" onClick={(e) => { e.preventDefault(); onTxClick(tx.hash); }}>{fmtHash(tx.hash)}</a>
        </div>
        <div className="scan-row-sub">
          {ts ? timeAgoFn(ts) : 'Pending'}
          {tx.status === 'failed' && <span style={{ color: 'var(--red)', marginLeft: 6 }}>· Failed</span>}
        </div>
      </div>
      <div className="scan-row-main" style={{ flex: 2 }}>
        <div className="scan-row-sub">From <a href="#" onClick={(e) => { e.preventDefault(); onAddrClick(tx.from); }}>{fmtAddr(tx.from)}</a></div>
        <div className="scan-row-sub">
          {tx.kind === 'ContractDeploy' ? (
            <>Contract Created <a href="#" onClick={(e) => { e.preventDefault(); if (tx.contract_address) onAddrClick(tx.contract_address); }}>{tx.contract_address ? fmtAddr(tx.contract_address) : 'Unknown'}</a></>
          ) : (
            <>To <a href="#" onClick={(e) => { e.preventDefault(); onAddrClick(tx.to); }}>{tx.to?.startsWith('0x') ? fmtAddr(tx.to) : tx.to || 'Contract'}</a></>
          )}
        </div>
      </div>
      <div className="scan-row-meta">
        <span className={`scan-badge ${tx.kind === 'ContractDeploy' ? 'purple' : tx.kind === 'Stake' ? 'green' : ''}`} style={{ display: 'flex', alignItems: 'center' }}>
          {tx.kind === 'Transfer' ? (
            <>
              <img src="/logo.png" style={{ width: 13, height: 13, marginRight: 4 }} alt="THDR" />
              {`${formatTHDR(tx.value)} THDR`}
            </>
          ) : tx.kind}
        </span>
      </div>
    </div>
  )
}

// Standalone timeAgo (used in TxRow)
function timeAgoFn(ts: number): string {
  if (!ts) return 'Pending';
  const seconds = Math.floor(Date.now() / 1000 - ts);
  if (seconds < 60) return seconds + 's ago';
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return minutes + (minutes === 1 ? ' min ago' : ' mins ago');
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return hours + (hours === 1 ? ' hr ago' : ' hrs ago');
  const days = Math.floor(hours / 24);
  return days + (days === 1 ? ' day ago' : ' days ago');
}


interface Stats {
  blockHeight: number
  epoch: number
  round: number
  peers: number
  mempool: number
  committeeSize: number
  activeValidators: number
  slashedValidators: number
  /** nano-THDR */
  totalStaked: string
}

function errorText(err: unknown, notFound: string): string {
  if (err instanceof ApiError) {
    if (err.status === 404) return notFound
    if (err.status === 503) return 'The Thunder node is not responding. Try again shortly.'
    return err.message
  }
  return 'Something went wrong. Try again.'
}

function TxStatus({ tx }: { tx: any }) {
  const look: Record<string, [string, string]> = {
    success: ['green', 'Success'],
    failed: ['', 'Failed: the transaction ran and was rolled back; the fee was charged'],
    pending: ['amber', 'Pending: waiting to be included in a block'],
    unknown: ['', 'In a block; outcome not recorded by this node'],
  }
  const [color, text] = look[tx.status] ?? look.unknown
  return (
    <span className={`scan-badge ${color}`} style={tx.status === 'failed' ? { color: 'var(--red)', borderColor: 'rgba(239, 68, 68, 0.3)' } : undefined}>
      {text}
    </span>
  )
}

/* ── ThunderScan Testnet (Full Explorer) ───────────────────────── */
function ThunderScanTestnet() {
  const [search, setSearch] = useState('')
  const [viewTxHash, setViewTxHash] = useState<string | null>(null);
  const [viewBlockHeight, setViewBlockHeight] = useState<number | null>(null);
  const [viewAddress, setViewAddress] = useState<string | null>(null);
  const [viewAll, setViewAll] = useState<'blocks' | 'txns' | null>(null);

  const [viewTxDetails, setViewTxDetails] = useState<any>(null);
  const [viewBlockDetails, setViewBlockDetails] = useState<any>(null)
  const [viewAccountDetails, setViewAccountDetails] = useState<any>(null)

  const [blockHeight, setBlockHeight] = useState<number>(0)
  const [blocks, setBlocks] = useState<any[]>([])
  const [txns, setTxns] = useState<any[]>([])
  const [mempoolTxns, setMempoolTxns] = useState<any[]>([])
  const [validators, setValidators] = useState<any[]>([])

  const [stats, setStats] = useState<Stats | null>(null)
  const [slashed, setSlashed] = useState<string[]>([])
  const [nodeError, setNodeError] = useState<string | null>(null)
  const [contractCode, setContractCode] = useState<string | null>(null)
  const [searchError, setSearchError] = useState<string | null>(null)
  const [activeTab, setActiveTab] = useState<'overview' | 'validators' | 'api'>('overview')

  const [verifiedSource, setVerifiedSource] = useState<string | null>(null)
  const [verificationSourceCode, setVerificationSourceCode] = useState<string>('')
  const [verificationStatus, setVerificationStatus] = useState<'idle' | 'loading' | 'success' | 'error'>('idle')
  const [verificationError, setVerificationError] = useState<string | null>(null)

  const location = useLocation()

  useEffect(() => {
    const params = new URLSearchParams(location.search)
    const txParam = params.get('tx')
    if (txParam) {
      setViewTxHash(txParam)
      setViewAll(null)
      setViewAddress(null)
      setViewBlockHeight(null)
    }
  }, [location.search])

  // Mirrors thunder_rpc::server. Keep in step with the node.
  const rpcMethods = [
    { method: 'thunder_chainId', title: 'Get Chain ID', desc: 'The chain id that signed transactions must carry.' },
    { method: 'thunder_nodeStatus', title: 'Node Status', desc: 'Height, epoch, last decided round, mempool size, peers and committee size.' },
    { method: 'thunder_blockNumber', title: 'Get Block Number', desc: 'The height of the latest block.' },
    { method: 'thunder_getBlock', title: 'Get Block by Height', desc: 'A block with its transactions, their outcomes, gas used and size.' },
    { method: 'thunder_getTransactionByHash', title: 'Get Transaction', desc: 'A transaction from the chain or the mempool, with its status and fee.' },
    { method: 'thunder_getTransactionsByAddress', title: 'Address History', desc: 'The newest transactions from or to an address.' },
    { method: 'thunder_getAccount', title: 'Get Account', desc: 'Balance, nonce and whether the address holds a contract.' },
    { method: 'thunder_getCode', title: 'Get Contract Code', desc: 'The bytecode deployed at an address.' },
    { method: 'thunder_getNonce', title: 'Get Nonce', desc: 'The next nonce of an address, counting its pending transactions.' },
    { method: 'thunder_sendTransaction', title: 'Send Transaction', desc: 'Submit a transaction signed by the wallet. Keys never leave the wallet.' },
    { method: 'thunder_call', title: 'Call Contract (read-only)', desc: 'Run a contract function without a transaction.' },
    { method: 'thunder_getValidators', title: 'Get Validators', desc: 'Stakers, who is in the current committee, and slashed validators.' },
  ]

  // ── Data Fetching ──────────────────────────────────────────────
  // The API caches what it asks the node, so polling here is cheap for it.
  useEffect(() => {
    let active = true;
    const loadRealtimeData = async () => {
      try {
        const [statsRes, blockRes, valRes, mempoolRes] = await Promise.all([
          api<Stats>('/api/stats'),
          api<{ blocks: any[]; transactions: any[] }>('/api/blocks/latest?limit=50'),
          api<{ validators: any[]; slashed?: string[] }>('/api/validators'),
          api<any[]>('/api/mempool'),
        ]);
        if (!active) return;
        setStats(statsRes);
        setBlockHeight(statsRes.blockHeight || 0);
        setBlocks(blockRes.blocks || []);
        setTxns(blockRes.transactions || []);
        setValidators(valRes.validators || []);
        setSlashed(valRes.slashed || []);
        setMempoolTxns(mempoolRes || []);
        setNodeError(null);
      } catch (err) {
        if (active) setNodeError(err instanceof ApiError && err.status === 503
          ? 'The Thunder node is not responding. The data below may be out of date.'
          : 'ThunderScan cannot reach its API. The data below may be out of date.');
      }
    }
    loadRealtimeData()
    const interval = setInterval(loadRealtimeData, 3000)
    return () => { active = false; clearInterval(interval); }
  }, [])

  useEffect(() => {
    if (!viewTxHash) { setViewTxDetails(null); return }
    const loadTx = async () => {
      try {
        setViewTxDetails(await api(`/api/tx/${viewTxHash}`))
      } catch (err) { setViewTxDetails({ loadError: errorText(err, 'Transaction not found. It may not have been broadcast yet.') }) }
    }
    loadTx()
  }, [viewTxHash])

  useEffect(() => {
    if (viewBlockHeight === null) { setViewBlockDetails(null); return }
    const loadBlock = async () => {
      try {
        setViewBlockDetails(await api(`/api/block/${viewBlockHeight}`))
      } catch (err) { setViewBlockDetails({ loadError: errorText(err, 'Block not found on the testnet.') }) }
    }
    loadBlock()
  }, [viewBlockHeight])

  useEffect(() => {
    if (!viewAddress) { setViewAccountDetails(null); setVerifiedSource(null); setContractCode(null); return }
    let active = true;
    const loadAcc = async () => {
      try {
        const accDetails = await api<any>(`/api/account/${viewAddress}`)
        if (!active) return;
        setViewAccountDetails(accDetails)
        if (accDetails.isContract) {
          const [source, code] = await Promise.all([
            api<{ sourceCode: string }>(`/api/contract/source/${viewAddress}`).then(d => d.sourceCode, () => null),
            api<{ code: string }>(`/api/code/${viewAddress}`).then(d => d.code, () => null),
          ])
          if (!active) return;
          setVerifiedSource(source)
          setContractCode(code)
        }
      } catch (err) {
        if (!active) return;
        setSearchError(errorText(err, 'This address has never been used.'))
        setViewAddress(null)
      }
    }
    loadAcc()
    return () => { active = false }
  }, [viewAddress])

  // ── Formatters ─────────────────────────────────────────────────
  const fmtDate = (ts: number) => {
    if (!ts) return '';
    const d = new Date(ts * 1000);
    return d.toLocaleString('en-US', { timeZone: 'UTC', month: 'short', day: '2-digit', year: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit' }) + ' +UTC';
  }

  // Addresses and transaction hashes look the same (0x + 64 hex), so a
  // hash that is not a known transaction is looked up as an address.
  const handleSearch = async () => {
    const s = search.trim().toLowerCase();
    if (!s) return;
    if (isHex32(s)) {
      try {
        await api(`/api/tx/${s}`)
        goToTx(s)
      } catch (err) {
        if (err instanceof ApiError && err.status === 404) goToAddr(s)
        else setSearchError(errorText(err, 'Search failed.'))
      }
    } else if (/^\d+$/.test(s)) {
      goToBlock(Number(s))
    } else {
      setSearchError('Enter a block height, or an address or transaction hash (0x followed by 64 hex characters).')
    }
  }

  const handleVerifySubmit = async () => {
    if (!viewAddress || !verificationSourceCode.trim()) return;
    setVerificationStatus('loading');
    setVerificationError(null);
    try {
      await api('/api/contract/verify', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ address: viewAddress, sourceCode: verificationSourceCode })
      });
      setVerificationStatus('success');
      setVerifiedSource(verificationSourceCode);
    } catch (e) {
      setVerificationStatus('error');
      setVerificationError(errorText(e, 'Verification failed.'));
    }
  };

  const timeAgo = (ts: number): string => timeAgoFn(ts);

  // Measured over the loaded blocks, not assumed. The genesis block has a
  // fixed timestamp from before the network started, so it is left out; the
  // transactions of the oldest block counted happened before the span began.
  const activity = (() => {
    const counted = blocks.filter((b: any) => b.height > 0)
    const n = counted.length
    if (n < 2) return { blocks: n, tps: null, blockTime: null }
    const span = counted[0].timestamp - counted[n - 1].timestamp
    if (span <= 0) return { blocks: n, tps: null, blockTime: null }
    const userTxs = counted.slice(0, -1).reduce((sum: number, b: any) =>
      sum + (b.transactions || []).filter((t: any) => t.kind !== 'SystemReward').length, 0)
    return { blocks: n, tps: userTxs / span, blockTime: span / (n - 1) }
  })()

  // Navigation helpers
  const goToTx = (hash: string) => { setViewAddress(null); setViewBlockHeight(null); setViewAll(null); setViewTxHash(hash); }
  const goToAddr = (addr: string) => { setViewTxHash(null); setViewBlockHeight(null); setViewAll(null); setViewAddress(addr); }
  const goToBlock = (h: number) => { setViewTxHash(null); setViewAddress(null); setViewAll(null); setViewBlockHeight(h); }


  return (
    <div className="scan-page">
      <div className="container">

        {/* ── Header ─────────────────────────────────────────── */}
        <div className="scan-hero">

          <div className="scan-search-wrapper">
            <input
              type="text"
              className="scan-search-input"
              placeholder="Search by Address / Tx Hash / Block Height..."
              value={search}
              onChange={e => { setSearch(e.target.value); setSearchError(null); }}
              onKeyDown={(e) => { if (e.key === 'Enter') { e.preventDefault(); handleSearch(); } }}
            />
            <button className="scan-search-btn" onClick={handleSearch}>Search</button>
            {searchError && (
              <div style={{ position: 'absolute', top: '110%', left: 0, right: 0, color: 'var(--red)', fontSize: '0.85rem', background: 'rgba(239, 68, 68, 0.08)', padding: '8px 16px', borderRadius: 'var(--radius-sm)', border: '1px solid rgba(239, 68, 68, 0.15)' }}>
                ⚠ {searchError}
              </div>
            )}
          </div>
        </div>

        {nodeError && (
          <div role="alert" style={{ margin: '0 0 20px', padding: '10px 16px', borderRadius: 'var(--radius-sm)', color: 'var(--amber)', background: 'rgba(245, 158, 11, 0.08)', border: '1px solid rgba(245, 158, 11, 0.2)', fontSize: '0.88rem' }}>
            ⚠ {nodeError}
          </div>
        )}

        {/* ── Address View ───────────────────────────────────── */}
        {viewAddress ? (
          <motion.div className="scan-panel" initial={{ opacity: 0, y: 10 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.3 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 24 }}>
              <button className="scan-back-btn" onClick={() => setViewAddress(null)}>← Back</button>
              <h2 className="heading-md">
                {viewAccountDetails?.isContract ? '📜 Smart Contract' : '👤 Account Details'}
              </h2>
            </div>
            {!viewAccountDetails ? (
              <div className="scan-empty"><div className="scan-empty-icon">⏳</div>Loading address...</div>
            ) : (
              <>
                <DetailRow label="Address">
                  <span className="mono">{viewAccountDetails.address}</span>
                  <CopyBtn text={viewAccountDetails.address} />
                  <span className="scan-badge" style={{ marginLeft: 8 }}>{viewAccountDetails.isContract ? 'Smart Contract' : 'Wallet'}</span>
                </DetailRow>
                <DetailRow label="Balance">
                  <span style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <img src="/logo.png" style={{ width: 16, height: 16 }} alt="THDR" />
                    <span className="mono">{formatTHDR(viewAccountDetails.balance)} THDR</span>
                  </span>
                </DetailRow>

                {viewAccountDetails.isContract && (
                  <>
                    <DetailRow label="Creator">
                      {(() => {
                        const deployTx = viewAccountDetails.transactions?.find((t: any) => t.kind === 'ContractDeploy' && t.contract_address === viewAccountDetails.address);
                        if (deployTx) {
                          return (
                            <>
                              <a href="#" className="mono" style={{ color: 'var(--cyan)' }} onClick={(e) => { e.preventDefault(); setViewAddress(deployTx.from); }}>
                                {deployTx.from}
                              </a>
                              <CopyBtn text={deployTx.from} />
                              <span style={{ marginLeft: 8, fontSize: 13, color: 'var(--text-dim)' }}>
                                at txn <a href="#" style={{ color: 'var(--cyan)' }} onClick={(e) => { e.preventDefault(); setViewAddress(null); setViewTxHash(deployTx.hash); }}>{deployTx.hash.substring(0, 10)}...</a>
                              </span>
                            </>
                          );
                        }
                        return <span className="mono" style={{ color: 'var(--text-dim)' }}>Unknown (Genesis or System)</span>;
                      })()}
                    </DetailRow>
                    <DetailRow label="Code Size">
                      <span className="mono">{viewAccountDetails.codeLength || 0} bytes</span>
                    </DetailRow>

                    <div style={{ marginTop: 24 }}>
                      <div className="scan-section-header">
                        <div className="scan-section-title">Contract Source</div>
                        {verifiedSource ? (
                          <span className="scan-badge green">✅ Verified</span>
                        ) : (
                          <span className="scan-badge" style={{ background: 'rgba(255,180,0,0.1)', color: '#ffb400', border: '1px solid rgba(255,180,0,0.2)' }}>Unverified</span>
                        )}
                      </div>
                      
                      {verifiedSource ? (
                        <div style={{ background: 'var(--bg-card)', padding: 16, borderRadius: 8, border: '1px solid var(--border)' }}>
                          <pre className="mono" style={{ margin: 0, fontSize: 13, color: 'var(--text-primary)', overflowX: 'auto', whiteSpace: 'pre-wrap', maxHeight: 400, overflowY: 'auto' }}>
                            {verifiedSource}
                          </pre>
                        </div>
                      ) : (
                        <div style={{ background: 'var(--bg-card)', padding: 16, borderRadius: 8, border: '1px solid var(--border)', fontSize: 13, color: 'var(--text-dim)' }}>
                          <div style={{ marginBottom: 12, display: 'flex', justifyContent: 'space-between' }}>
                            <span><strong>Bytecode Size</strong></span>
                            <span>{viewAccountDetails.codeLength || 0} bytes</span>
                          </div>
                          
                          <div className="mono" style={{ wordBreak: 'break-all', maxHeight: 160, overflowY: 'auto', lineHeight: 1.5, opacity: 0.7, marginBottom: 16 }}>
                            {contractCode ?? 'Loading bytecode...'}
                          </div>
                          
                          <div style={{ borderTop: '1px solid var(--border)', paddingTop: 16 }}>
                            <p style={{ marginBottom: 8, color: 'var(--text-primary)' }}>Verify and Publish Contract Source Code</p>
                            <textarea 
                              className="scan-input mono" 
                              style={{ width: '100%', minHeight: 120, padding: 12, borderRadius: 6, background: 'rgba(0,0,0,0.2)', border: '1px solid var(--border)', color: 'var(--text-primary)', marginBottom: 12, resize: 'vertical' }}
                              placeholder="Paste ThunderScript (.ths) source code here..."
                              value={verificationSourceCode}
                              onChange={(e) => setVerificationSourceCode(e.target.value)}
                            />
                            {verificationError && (
                              <div style={{ color: 'var(--red)', marginBottom: 12, fontSize: 12 }}>
                                ❌ {verificationError}
                              </div>
                            )}
                            <button 
                              className="scan-btn" 
                              style={{ padding: '8px 16px', fontSize: 13, background: verificationStatus === 'loading' ? 'var(--text-dim)' : 'var(--cyan)', color: '#000', fontWeight: 600 }}
                              onClick={handleVerifySubmit}
                              disabled={verificationStatus === 'loading'}
                            >
                              {verificationStatus === 'loading' ? 'Verifying...' : 'Verify & Publish'}
                            </button>
                          </div>
                        </div>
                      )}
                    </div>
                  </>
                )}

                <div style={{ marginTop: 28 }}>
                  <div className="scan-section-header">
                    <div className="scan-section-title">Latest Transactions ({viewAccountDetails.transactions?.length || 0})</div>
                  </div>
                  {viewAccountDetails.transactions?.map((tx: any, idx: number) => (
                    <TxRow key={idx} tx={tx} onTxClick={(h) => { setViewAddress(null); setViewTxHash(h); }} onAddrClick={(a) => setViewAddress(a)} />
                  ))}
                  {viewAccountDetails.transactions?.length === 0 && (
                    <div className="scan-empty">No transactions found for this address.</div>
                  )}
                </div>
              </>
            )}
          </motion.div>

          /* ── Transaction View ─────────────────────────────────── */
        ) : viewTxHash ? (
          <motion.div className="scan-panel" initial={{ opacity: 0, y: 10 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.3 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 24 }}>
              <button className="scan-back-btn" onClick={() => setViewTxHash(null)}>← Back</button>
              <h2 className="heading-md">Transaction Details</h2>
            </div>
            {!viewTxDetails ? (
              <div className="scan-empty"><div className="scan-empty-icon">⏳</div>Loading transaction...</div>
            ) : viewTxDetails.loadError ? (
              <div className="scan-empty">
                <div className="scan-empty-icon">🔍</div>
                <p style={{ color: 'var(--text-secondary)' }}>{viewTxDetails.loadError}</p>
              </div>
            ) : (
              <>
                <DetailRow label="Tx Hash">
                  <span className="mono">{viewTxDetails.hash}</span>
                  <CopyBtn text={viewTxDetails.hash} />
                </DetailRow>
                <DetailRow label="Status">
                  <TxStatus tx={viewTxDetails} />
                </DetailRow>
                {viewTxDetails.error && (
                  <DetailRow label="Error">
                    <span className="mono" style={{ color: 'var(--red)' }}>{viewTxDetails.error}</span>
                  </DetailRow>
                )}
                <DetailRow label="Block">
                  {viewTxDetails.block_height === null || viewTxDetails.block_height === undefined ? (
                    <span>Not in a block yet</span>
                  ) : (
                    <>
                      <a href="#" onClick={(e) => { e.preventDefault(); setViewTxHash(null); goToBlock(viewTxDetails.block_height); }} style={{ color: 'var(--cyan)' }}>
                        #{viewTxDetails.block_height}
                      </a>
                      {/* aBFT: a block in the chain is final, there are no confirmations to wait for. */}
                      <span className="scan-badge" style={{ marginLeft: 10 }}>Final</span>
                    </>
                  )}
                </DetailRow>
                <DetailRow label="Timestamp">
                  {viewTxDetails.timestamp ? timeAgo(viewTxDetails.timestamp) : 'Pending'}
                  <span style={{ color: 'var(--text-secondary)', marginLeft: 8 }}>({fmtDate(viewTxDetails.timestamp)})</span>
                </DetailRow>
                <DetailRow label="From">
                  <a href="#" className="mono" style={{ color: 'var(--cyan)' }} onClick={(e) => { e.preventDefault(); setViewTxHash(null); goToAddr(viewTxDetails.from); }}>
                    {viewTxDetails.from}
                  </a>
                  <CopyBtn text={viewTxDetails.from} />
                </DetailRow>
                <DetailRow label="To">
                  {viewTxDetails.kind === 'ContractDeploy' ? (
                    <span style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                      <span>Contract Created</span>
                      {viewTxDetails.contract_address && (
                        <>
                          <a href="#" className="mono" style={{ color: 'var(--cyan)' }} onClick={(e) => { e.preventDefault(); setViewTxHash(null); goToAddr(viewTxDetails.contract_address); }}>
                            {viewTxDetails.contract_address}
                          </a>
                          <CopyBtn text={viewTxDetails.contract_address} />
                        </>
                      )}
                    </span>
                  ) : (
                    <>
                      <a href="#" className="mono" style={{ color: 'var(--cyan)' }} onClick={(e) => { e.preventDefault(); setViewTxHash(null); goToAddr(viewTxDetails.to); }}>
                        {viewTxDetails.to}
                      </a>
                      <CopyBtn text={viewTxDetails.to} />
                    </>
                  )}
                </DetailRow>
                <DetailRow label="Value">
                  <span style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <img src="/logo.png" style={{ width: 15, height: 15 }} alt="THDR" />
                    <span className="mono">{formatTHDR(viewTxDetails.value)} THDR</span>
                  </span>
                </DetailRow>
                {viewTxDetails.fee !== null && viewTxDetails.fee !== undefined ? (
                  <DetailRow label="Transaction Fee">
                    <span className="mono">{formatTHDR(viewTxDetails.fee)} THDR</span>
                    <span style={{ color: 'var(--text-secondary)', marginLeft: 8 }}>
                      ({Number(viewTxDetails.gas_used).toLocaleString()} of {Number(viewTxDetails.gas_limit).toLocaleString()} gas used)
                    </span>
                  </DetailRow>
                ) : viewTxDetails.kind !== 'SystemReward' && (
                  <DetailRow label="Max Fee">
                    <span className="mono">{formatTHDR(BigInt(viewTxDetails.gas_limit || 0) * BigInt(viewTxDetails.gas_price || 0))} THDR</span>
                    <span style={{ color: 'var(--text-secondary)', marginLeft: 8 }}>(gas limit × gas price; the fee paid is not known)</span>
                  </DetailRow>
                )}
                <DetailRow label="Gas Price">
                  <span className="mono">{viewTxDetails.gas_price} nano-THDR per gas</span>
                </DetailRow>
                <DetailRow label="Nonce">
                  <span className="mono">{viewTxDetails.nonce}</span>
                </DetailRow>
              </>
            )}
          </motion.div>

          /* ── Block View ───────────────────────────────────────── */
        ) : viewBlockHeight !== null ? (
          <motion.div className="scan-panel" initial={{ opacity: 0, y: 10 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.3 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 24 }}>
              <button className="scan-back-btn" onClick={() => setViewBlockHeight(null)}>← Back</button>
              <h2 className="heading-md">Block <span style={{ color: 'var(--cyan)' }}>#{viewBlockHeight}</span></h2>
            </div>
            {!viewBlockDetails ? (
              <div className="scan-empty"><div className="scan-empty-icon">⏳</div>Loading block...</div>
            ) : viewBlockDetails.loadError ? (
              <div className="scan-empty">
                <div className="scan-empty-icon">🔍</div>
                <p style={{ color: 'var(--text-secondary)' }}>{viewBlockDetails.loadError}</p>
              </div>
            ) : (
              <>
                <DetailRow label="Block Height">{viewBlockDetails.height}</DetailRow>
                <DetailRow label="Status">
                  <span className="scan-badge green" style={{ gap: 4 }}>
                    <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5"><polyline points="20 6 9 17 4 12"></polyline></svg>
                    Finalized
                  </span>
                </DetailRow>
                <DetailRow label="Timestamp">
                  {viewBlockDetails.timestamp ? timeAgo(viewBlockDetails.timestamp) : 'Genesis'}
                  {viewBlockDetails.timestamp ? <span style={{ color: 'var(--text-secondary)', marginLeft: 8 }}>({fmtDate(viewBlockDetails.timestamp)})</span> : null}
                </DetailRow>
                <DetailRow label="Proposed By">
                  <a href="#" className="mono" style={{ color: 'var(--cyan)' }} onClick={(e) => { e.preventDefault(); setViewBlockHeight(null); goToAddr(viewBlockDetails.validator); }}>
                    {viewBlockDetails.validator}
                  </a>
                </DetailRow>
                <DetailRow label="Block Hash">
                  <span className="mono">{viewBlockDetails.hash}</span>
                  <CopyBtn text={viewBlockDetails.hash} />
                </DetailRow>
                <DetailRow label="Parent Hash">
                  <span className="mono">{viewBlockDetails.prev_hash}</span>
                </DetailRow>
                <DetailRow label="Epoch / Round">{viewBlockDetails.epoch} / {viewBlockDetails.round}</DetailRow>
                <DetailRow label="Validator Signatures">{viewBlockDetails.signatures}</DetailRow>
                <DetailRow label="Size">{Number(viewBlockDetails.size || 0).toLocaleString()} bytes</DetailRow>
                <DetailRow label="Gas Used">
                  {viewBlockDetails.gas_used === null || viewBlockDetails.gas_used === undefined ? (
                    <span style={{ color: 'var(--text-secondary)' }}>Unknown (stored before nodes kept outcomes)</span>
                  ) : (
                    <>
                      {Number(viewBlockDetails.gas_used).toLocaleString()}
                      <span style={{ color: 'var(--text-secondary)', marginLeft: 6 }}>
                        ({(viewBlockDetails.gas_used / viewBlockDetails.gas_limit * 100).toFixed(2)}% of {Number(viewBlockDetails.gas_limit).toLocaleString()})
                      </span>
                    </>
                  )}
                </DetailRow>
                <DetailRow label="Minimum Gas Price">
                  <span className="mono">{viewBlockDetails.base_fee} nano-THDR per gas</span>
                </DetailRow>
                <DetailRow label="Proposer Reward">
                  <span style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <img src="/logo.png" style={{ width: 14, height: 14 }} alt="THDR" />
                    <span className="mono">{formatTHDR(viewBlockDetails.reward)} THDR</span>
                    <span style={{ color: 'var(--text-secondary)' }}>(half of fees plus subsidy; the other half is burned)</span>
                  </span>
                </DetailRow>

                {/* Transactions in Block */}
                <div style={{ marginTop: 28 }}>
                  <div className="scan-section-header">
                    <div className="scan-section-title">
                      Transactions ({viewBlockDetails.txn_count || (viewBlockDetails.transactions ? viewBlockDetails.transactions.length : 0)})
                    </div>
                  </div>
                  {viewBlockDetails.transactions?.map((tx: any, idx: number) => (
                    <TxRow
                      key={idx}
                      tx={tx}
                      timestamp={viewBlockDetails.timestamp}
                      onTxClick={(h) => { setViewBlockHeight(null); setViewTxHash(h); }}
                      onAddrClick={(a) => { setViewBlockHeight(null); goToAddr(a); }}
                    />
                  ))}
                  {(!viewBlockDetails.transactions || viewBlockDetails.transactions.length === 0) && (
                    <div className="scan-empty">No transactions in this block.</div>
                  )}
                </div>
              </>
            )}
          </motion.div>

          /* ── All Blocks View ──────────────────────────────────── */
        ) : viewAll === 'blocks' ? (
          <motion.div className="scan-panel" initial={{ opacity: 0, y: 10 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.3 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 24 }}>
              <button className="scan-back-btn" onClick={() => setViewAll(null)}>← Back</button>
              <h2 className="heading-md">All Blocks</h2>
            </div>
            {blocks.map(block => (
              <div className="scan-row" key={block.height}>
                <div className="scan-row-icon">Bk</div>
                <div className="scan-row-main">
                  <div className="scan-row-title"><a href="#" onClick={(e) => { e.preventDefault(); setViewAll(null); goToBlock(block.height); }}>{block.height}</a></div>
                  <div className="scan-row-sub">{timeAgo(block.timestamp)}</div>
                </div>
                <div className="scan-row-main">
                  <div className="scan-row-sub">Validator <a href="#" onClick={(e) => { e.preventDefault(); setViewAll(null); goToAddr(block.validator); }}>{fmtAddr(block.validator)}</a></div>
                  <div className="scan-row-sub">{block.txn_count || 0} txns</div>
                </div>
                <div className="scan-row-meta">
                  <span className="scan-badge" style={{ display: 'flex', alignItems: 'center' }}>
                    <img src="/logo.png" style={{ width: 13, height: 13, marginRight: 4 }} alt="THDR" />
                    {formatTHDR(block.reward, 6)} THDR
                  </span>
                </div>
              </div>
            ))}
          </motion.div>

          /* ── All Txns View ────────────────────────────────────── */
        ) : viewAll === 'txns' ? (
          <motion.div className="scan-panel" initial={{ opacity: 0, y: 10 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.3 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 24 }}>
              <button className="scan-back-btn" onClick={() => setViewAll(null)}>← Back</button>
              <h2 className="heading-md">All Transactions</h2>
            </div>
            {txns.map((tx, i) => (
              <TxRow key={i} tx={tx} onTxClick={(h) => { setViewAll(null); goToTx(h); }} onAddrClick={(a) => { setViewAll(null); goToAddr(a); }} />
            ))}
          </motion.div>

          /* ── Dashboard ────────────────────────────────────────── */
        ) : (
          <>
            {/* Stats Cards */}
            <motion.div className="scan-stats-grid" initial={{ opacity: 0, y: 16 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.4 }}>
              <div className="scan-stat-card">
                <div className="scan-stat-label">Block Height</div>
                <div className="scan-stat-value">{blockHeight.toLocaleString()}</div>
                <div className="scan-stat-badge">{stats ? `Epoch ${stats.epoch} · round ${stats.round}` : '—'}</div>
              </div>
              <div className="scan-stat-card">
                <div className="scan-stat-label">Throughput (last {activity.blocks} blocks)</div>
                <div className="scan-stat-value" style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  {activity.tps === null ? '—' : activity.tps.toFixed(2)}
                  <span style={{ fontSize: 16, color: 'var(--text-secondary)', fontWeight: 400 }}>Tx/s</span>
                </div>
                <div className="scan-stat-badge">
                  {activity.blockTime === null ? 'Not enough blocks yet' : `${activity.blockTime.toFixed(1)}s between blocks`}
                </div>
              </div>
              <div className="scan-stat-card">
                <div className="scan-stat-label">Validators</div>
                <div className="scan-stat-value">{stats ? `${stats.committeeSize} / ${stats.activeValidators}` : '—'}</div>
                <div className="scan-stat-badge">
                  {stats ? `in committee / staking · ${formatTHDR(stats.totalStaked, 0)} THDR staked` : '—'}
                </div>
              </div>
            </motion.div>

            {/* Tabs */}
            <div className="scan-tabs">
              <button className={`scan-tab ${activeTab === 'overview' ? 'active' : ''}`} onClick={() => setActiveTab('overview')}>Overview</button>
              <button className={`scan-tab ${activeTab === 'validators' ? 'active' : ''}`} onClick={() => setActiveTab('validators')}>Validators</button>
              <button className={`scan-tab ${activeTab === 'api' ? 'active' : ''}`} onClick={() => setActiveTab('api')}>RPC API</button>
            </div>

            {activeTab === 'overview' && (
              <motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 0.3 }}>
                {/* Mempool */}
                {mempoolTxns.length > 0 && (
                  <div className="scan-panel" style={{ marginBottom: 20, border: '1px solid rgba(245, 158, 11, 0.2)' }}>
                    <div className="scan-section-header">
                      <div className="scan-section-title" style={{ color: 'var(--amber)' }}>
                        ⏳ Pending Transactions
                      </div>
                      <span className="scan-badge amber">{mempoolTxns.length} pending</span>
                    </div>
                    {mempoolTxns.map((tx: any, i) => (
                      <div className="scan-row" key={'mem' + i} style={{ background: 'rgba(245, 158, 11, 0.03)' }}>
                        <div className="scan-row-icon" style={{ background: 'var(--amber-dim)', color: 'var(--amber)', borderColor: 'rgba(245, 158, 11, 0.15)' }}>⟳</div>
                        <div className="scan-row-main">
                          <div className="scan-row-title">
                            <a href="#" onClick={(e) => { e.preventDefault(); goToTx(tx.hash) }}>{fmtHash(tx.hash)}</a>
                          </div>
                          <div className="scan-row-sub" style={{ color: 'var(--amber)', display: 'flex', alignItems: 'center', gap: 5 }}>
                            <span style={{ width: 6, height: 6, borderRadius: '50%', background: 'var(--amber)', display: 'inline-block' }}></span>
                            Pending
                          </div>
                        </div>
                        <div className="scan-row-main" style={{ flex: 1.5 }}>
                          <div className="scan-row-sub">From <a href="#" onClick={(e) => { e.preventDefault(); goToAddr(tx.from); }}>{fmtAddr(tx.from)}</a></div>
                          <div className="scan-row-sub">
                            {tx.kind === 'ContractDeploy' ? (
                              <>Contract Created <a href="#" onClick={(e) => { e.preventDefault(); if (tx.contract_address) goToAddr(tx.contract_address); }}>{tx.contract_address ? fmtAddr(tx.contract_address) : 'Unknown'}</a></>
                            ) : (
                              <>To <a href="#" onClick={(e) => { e.preventDefault(); goToAddr(tx.to); }}>{tx.to?.startsWith('0x') ? fmtAddr(tx.to) : tx.to || 'Contract'}</a></>
                            )}
                          </div>
                        </div>
                        <div className="scan-row-meta">
                          <span className="scan-badge green" style={{ display: 'flex', alignItems: 'center' }}>
                            {tx.kind === 'Transfer' ? `${formatTHDR(tx.value)} THDR` : tx.kind}
                          </span>
                        </div>
                      </div>
                    ))}
                  </div>
                )}

                {/* Blocks + Transactions */}
                <div className="scan-content-grid">
                  <div className="scan-panel">
                    <div className="scan-section-header">
                      <div className="scan-section-title">📦 Latest Blocks</div>
                      <button className="scan-view-all" onClick={() => setViewAll('blocks')}>View all →</button>
                    </div>
                    {blocks.slice(0, 6).map(block => (
                      <div className="scan-row" key={block.height}>
                        <div className="scan-row-icon">Bk</div>
                        <div className="scan-row-main">
                          <div className="scan-row-title"><a href="#" onClick={(e) => { e.preventDefault(); goToBlock(block.height); }}>{block.height}</a></div>
                          <div className="scan-row-sub">{timeAgo(block.timestamp)}</div>
                        </div>
                        <div className="scan-row-main">
                          <div className="scan-row-sub">
                            <a href="#" onClick={(e) => { e.preventDefault(); goToAddr(block.validator); }}>{fmtAddr(block.validator)}</a>
                          </div>
                          <div className="scan-row-sub">{block.txn_count || 0} txns</div>
                        </div>
                        <div className="scan-row-meta">
                          <span className="scan-badge" style={{ display: 'flex', alignItems: 'center' }}>
                            <img src="/logo.png" style={{ width: 13, height: 13, marginRight: 4 }} alt="" />
                            {formatTHDR(block.reward, 6)} THDR
                          </span>
                        </div>
                      </div>
                    ))}
                    {blocks.length === 0 && <div className="scan-empty">No blocks yet.</div>}
                  </div>

                  <div className="scan-panel">
                    <div className="scan-section-header">
                      <div className="scan-section-title">⚡ Latest Transactions</div>
                      <button className="scan-view-all" onClick={() => setViewAll('txns')}>View all →</button>
                    </div>
                    {txns.slice(0, 6).map((tx, i) => (
                      <TxRow key={i} tx={tx} onTxClick={goToTx} onAddrClick={goToAddr} />
                    ))}
                    {txns.length === 0 && <div className="scan-empty">No transactions yet.</div>}
                  </div>
                </div>
              </motion.div>
            )}

            {activeTab === 'validators' && (
              <motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 0.3 }}>
                <div className="scan-panel">
                  <div className="scan-section-header" style={{ marginBottom: 16 }}>
                    <div className="scan-section-title">Active Validators</div>
                    <span className="scan-badge green">{validators.length} active</span>
                  </div>
                  {validators.map((v, i) => (
                    <div className="scan-validator-row" key={i}>
                      <div className="scan-validator-avatar">{v.address?.slice(2, 4).toUpperCase() || '#'}</div>
                      <div className="scan-validator-info">
                        <div className="scan-validator-name" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                          <span style={{ width: 8, height: 8, borderRadius: '50%', background: v.in_committee ? 'var(--green)' : 'var(--text-tertiary)', display: 'inline-block' }}></span>
                          {v.in_committee ? 'In the current committee' : 'Staking, not in the committee this epoch'}
                        </div>
                        <div className="scan-validator-addr" style={{ cursor: 'pointer' }} onClick={() => goToAddr(v.address)}>
                          {v.address}
                        </div>
                      </div>
                      <div className="scan-validator-stake">
                        <span style={{ fontFamily: "'JetBrains Mono', monospace" }}>{formatTHDR(v.stake, 2)}</span>
                        <span style={{ fontSize: '0.72rem', color: 'var(--text-secondary)', marginLeft: 6 }}>THDR</span>
                      </div>
                    </div>
                  ))}
                  {validators.length === 0 && <div className="scan-empty">No active validators discovered.</div>}
                </div>
                {slashed.length > 0 && (
                  <div className="scan-panel" style={{ marginTop: 20, border: '1px solid rgba(239, 68, 68, 0.2)' }}>
                    <div className="scan-section-header" style={{ marginBottom: 16 }}>
                      <div className="scan-section-title" style={{ color: 'var(--red)' }}>Slashed Validators</div>
                      <span className="scan-badge">{slashed.length}</span>
                    </div>
                    <p style={{ color: 'var(--text-secondary)', fontSize: '0.85rem', marginBottom: 12 }}>
                      Proven to have signed two conflicting events. Part of their stake was burned and they can never validate again.
                    </p>
                    {slashed.map(address => (
                      <div key={address} className="scan-validator-addr" style={{ cursor: 'pointer', marginBottom: 6 }} onClick={() => goToAddr(address)}>
                        {address}
                      </div>
                    ))}
                  </div>
                )}
              </motion.div>
            )}

            {activeTab === 'api' && (
              <motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 0.3 }}>
                <div className="scan-panel" style={{ marginBottom: 20 }}>
                  <div className="scan-section-header" style={{ marginBottom: 8 }}>
                    <div className="scan-section-title">Thunder RPC API</div>
                  </div>
                  <p style={{ color: 'var(--text-secondary)', fontSize: '0.88rem', marginBottom: 20 }}>
                    Connect your dApp to the Thunder Testnet using our JSON-RPC 2.0 interface.
                  </p>
                  <div className="scan-rpc-grid">
                    {rpcMethods.map((api, i) => (
                      <div className="scan-rpc-card" key={i}>
                        <div className="scan-rpc-method">{api.method}</div>
                        <div className="scan-rpc-title">{api.title}</div>
                        <div className="scan-rpc-desc">{api.desc}</div>
                      </div>
                    ))}
                  </div>
                </div>
              </motion.div>
            )}
          </>
        )}
      </div>
    </div>
  )
}


/* ── ThunderScan Mainnet (Coming Soon) ─────────────────────────── */
function ThunderScanMainnet() {
  return (
    <div className="scan-page">
      <div className="container">
        <div className="scan-hero"></div>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'center', minHeight: '50vh' }}>
          <motion.div
            className="glass-card scan-coming-soon-card"
            initial={{ opacity: 0, scale: 0.95 }}
            animate={{ opacity: 1, scale: 1 }}
            transition={{ type: 'spring', damping: 20 }}
          >
            <span className="scan-coming-soon-icon">⚡</span>
            <h2 className="heading-lg">Mainnet <span className="text-gradient">Coming Soon</span></h2>
            <p className="text-body" style={{ margin: '16px 0' }}>
              The Thunder Mainnet is currently under development. Explore the{' '}
              <Link to="/thunderscan/testnet" className="text-gradient" style={{ fontWeight: 600 }}>Testnet Explorer</Link> to interact with live data.
            </p>
            <Link to="/thunderscan/testnet" className="btn btn-primary btn-sm" style={{ marginTop: 12 }}>🧪 Explore Testnet</Link>
          </motion.div>
        </div>
      </div>
    </div>
  )
}


/* ── Layout Components ─────────────────────────────────────────── */
function ScanNavbar() {
  const [scrolled, setScrolled] = useState(false)
  useEffect(() => {
    const onScroll = () => setScrolled(window.scrollY > 20)
    window.addEventListener('scroll', onScroll)
    return () => window.removeEventListener('scroll', onScroll)
  }, [])

  return (
    <nav className={`scan-navbar ${scrolled ? 'scrolled' : ''}`}>
      <div className="scan-navbar-inner">
        {/* Left (Logo) */}
        <div style={{ flex: 1, display: 'flex', alignItems: 'center' }}>
          <Link to="/thunderscan/testnet" className="nav-logo">
            <img src="/logo.png" alt="ThunderScan" />
            <span>Thunder<span className="text-gradient">Scan</span></span>
          </Link>
        </div>

        {/* Center (Network Toggle) */}
        <div style={{ flex: 1, display: 'flex', justifyContent: 'center' }}>
          <ScanNetworkToggle />
        </div>

        {/* Right (Back Button) */}
        <div style={{ flex: 1, display: 'flex', justifyContent: 'flex-end' }}>
          <Link to="/" className="btn btn-outline btn-sm scan-navbar-btn">← Back to Website</Link>
        </div>
      </div>
    </nav>
  )
}

function ScanFooter() {
  return (
    <footer className="footer" style={{ padding: '32px 0 20px' }}>
      <div className="container" style={{ textAlign: 'center', color: 'var(--text-tertiary)', fontSize: '0.82rem' }}>
        © 2026 ThunderScan Explorer — Powered by Thunder Core-Engine
      </div>
    </footer>
  )
}

export { ThunderScanTestnet, ThunderScanMainnet, ScanNavbar, ScanFooter };
