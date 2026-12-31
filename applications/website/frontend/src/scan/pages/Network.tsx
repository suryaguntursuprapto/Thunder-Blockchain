import { Link } from 'react-router-dom'
import { Hourglass, Network as NetworkIcon, ShieldAlert, ShieldCheck, Zap } from 'lucide-react'
import { API_BASE, formatTHDR, toNano } from '../../lib/api'
import { count, errorText, NETWORK_BASE } from '../format'
import { useApi } from '../hooks'
import { useStats } from '../stats'
import type { Validators as ValidatorList } from '../types'
import { AddressLink, Avatar, Card, CopyButton, Empty, PageTitle, Problem, Row, Skeleton } from '../ui'

// ── Validators ──────────────────────────────────────────────────────────

export function Validators() {
  const res = useApi<ValidatorList>('/api/validators', 10000)
  const list = res.data?.validators ?? []
  const total = list.reduce((sum, v) => sum + toNano(v.stake), 0n)
  const inCommittee = list.filter(v => v.in_committee).length
  const sorted = [...list].sort((a, b) => (toNano(b.stake) > toNano(a.stake) ? 1 : toNano(b.stake) < toNano(a.stake) ? -1 : 0))

  return (
    <div className="ts-wrap">
      <PageTitle
        title="Validators"
        sub={res.data ? `Epoch ${count(res.data.epoch)} · ${inCommittee} in the committee of ${list.length} staking · ${formatTHDR(total, 0)} THDR staked` : '\u00a0'}
      />
      <Card flush>
        {res.error !== undefined && !res.data ? <Problem text={errorText(res.error)} onRetry={res.refresh} />
          : res.loading ? <Skeleton rows={4} />
            : sorted.length === 0 ? <Empty icon={<ShieldCheck size={20} />} title="No validators are staking" />
              : sorted.map((v, i) => {
                const share = total > 0n ? Number((toNano(v.stake) * 10000n) / total) / 100 : 0
                const delegated = toNano(v.delegated)
                return (
                  <div className="ts-item ts-validator" key={v.address}>
                    <span className="ts-rank">{i + 1}</span>
                    <Avatar address={v.address} size={34} />
                    <div className="ts-item-main">
                      <AddressLink address={v.address} />
                      <span className={`ts-badge ${v.in_committee ? 'status-success' : ''}`}>
                        {v.in_committee ? 'In the committee' : 'Staking, not in the committee this epoch'}
                      </span>
                    </div>
                    <div className="ts-share">
                      <div className="ts-share-text"><b>{formatTHDR(v.stake, 2)}</b> THDR <span className="ts-faint">· {share.toFixed(2)}%</span></div>
                      <div className="ts-gas-bar"><span style={{ width: `${Math.max(share, 1)}%` }} /></div>
                      {delegated > 0n && (
                        <div className="ts-share-text ts-faint">
                          {formatTHDR(toNano(v.stake) - delegated, 2)} own · {formatTHDR(delegated, 2)} delegated
                        </div>
                      )}
                    </div>
                  </div>
                )
              })}
      </Card>

      {(res.data?.unbonding?.length ?? 0) > 0 && (
        <Card title={`Unbonding · ${res.data!.unbonding.length}`} icon={<Hourglass size={16} />}>
          <p className="ts-note">Unstaked and undelegated coins wait here before they are paid out, and can still be slashed until then.</p>
          {res.data!.unbonding.map((u, i) => (
            <div key={`${u.address}-${i}`} className="ts-slashed-row ts-unbonding-row">
              <span className="ts-inline">
                <AddressLink address={u.address} />
                {u.delegated_to && <span className="ts-faint">undelegated from <AddressLink address={u.delegated_to} /></span>}
              </span>
              <span><b>{formatTHDR(u.amount, 2)}</b> THDR <span className="ts-faint">· paid out at the end of epoch {count(u.release_epoch)}</span></span>
            </div>
          ))}
        </Card>
      )}

      <NetworkRules />

      {(res.data?.slashed.length ?? 0) > 0 && (
        <Card title={`Slashed · ${res.data!.slashed.length}`} icon={<ShieldAlert size={16} />} className="ts-slashed">
          <p className="ts-note">Proven to have signed two conflicting events. Part of their stake was burned and they can never validate again.</p>
          {res.data!.slashed.map(a => <div key={a} className="ts-slashed-row"><AddressLink address={a} full copy /></div>)}
        </Card>
      )}
    </div>
  )
}

/** Which network this is and what it takes to validate it, from its genesis. */
function NetworkRules() {
  const stats = useStats().data
  if (!stats?.params) return null
  const p = stats.params
  return (
    <Card title="This network" icon={<NetworkIcon size={16} />}>
      <dl className="ts-rows">
        <Row label="Network id" hint="Hash of block 0. Nodes start with --genesis-hash to be sure they have this network's genesis.">
          <span className="ts-inline whole ts-mono">{stats.networkId}<CopyButton text={stats.networkId} label="Copy network id" /></span>
        </Row>
        <Row label="Chain id" hint="Every transaction is signed for it.">{stats.chainId}</Row>
        <Row label="Minimum stake">{formatTHDR(p.minStake)} THDR</Row>
        <Row label="Epoch">{count(p.epochRounds)} rounds · a new stake votes from the next epoch</Row>
        <Row label="Block subsidy">
          {formatTHDR(p.blockSubsidy)} THDR · with the tips, half to the proposer and its delegators, half {p.treasury ? 'to the treasury' : 'burned'}; the base fee is burned
        </Row>
        {p.treasury !== undefined && (
          <Row label="Treasury">{p.treasury ? <AddressLink address={p.treasury} full copy /> : <span className="ts-faint">None: its half is burned</span>}</Row>
        )}
        {typeof p.developerSharePercent === 'number' && (
          <Row label="Developer share" hint="Paid out of the base fee, which is otherwise burned">{p.developerSharePercent}% of the base fee of each successful contract call goes to the contract's creator</Row>
        )}
        {stats.validatorShareCap && (
          <Row label="Validator cap" hint="No validator may hold enough stake to halt the chain alone">
            Delegations cannot lift a validator above {stats.validatorShareCap.percent}% of all stake
            {stats.validatorShareCap.applies
              ? ''
              : <span className="ts-faint"> · from {stats.validatorShareCap.min_validators} validators on</span>}
          </Row>
        )}
        {typeof p.delegationCommissionPercent === 'number' && (
          <Row label="Delegation">Any holder can delegate to a validator; the validator keeps {p.delegationCommissionPercent}% of its delegators' rewards, and slashing cuts both</Row>
        )}
        <Row label="Slashing">{p.slashPercent}% of the stake for signing conflicting events, and out for good</Row>
        <Row label="Unstaking">Paid out at the end of the {p.unbondingEpochs === 2 ? 'second' : `${count(p.unbondingEpochs)}th`} epoch after the unstake; slashable until then</Row>
      </dl>
      <p className="ts-note ts-block">
        To validate: run a node with this network's genesis file, then stake at least {formatTHDR(p.minStake)} THDR
        with <code>thunder-cli tx stake</code>, signed by the key the node runs with.
        To earn without a node, delegate with <code>thunder-cli tx delegate</code> or from the Thunder wallet.
      </p>
    </Card>
  )
}

// ── Developers ──────────────────────────────────────────────────────────

// Mirrors thunder_rpc::server; keep in step with the node.
const RPC = [
  ['thunder_chainId', 'The chain id signed transactions must carry.'],
  ['thunder_nodeStatus', 'Chain id, network id, height, epoch, last decided round, mempool size, peers and committee size.'],
  ['thunder_blockNumber', 'The height of the newest block.'],
  ['thunder_getBlock', 'A block with its transactions, their outcomes, gas used and size.'],
  ['thunder_getTransactionByHash', 'A transaction from the chain or the mempool, with its status and fee.'],
  ['thunder_getTransactionsByAddress', 'The newest transactions from or to an address.'],
  ['thunder_getAccount', 'Balance, nonce and whether the address holds a contract.'],
  ['thunder_getBalance', 'The balance of an address, in nano-THDR.'],
  ['thunder_getNonce', 'The next nonce of an address, counting its pending transactions.'],
  ['thunder_getCode', 'The bytecode deployed at an address.'],
  ['thunder_call', 'Run a contract function without a transaction (read-only).'],
  ['thunder_sendTransaction', 'Submit a transaction signed by a wallet. Keys never leave the wallet.'],
  ['thunder_getMempool', 'Transactions waiting for the next block.'],
  ['thunder_getValidators', 'Stakers with what was delegated to them, who is in the current committee, unbonding and slashed validators.'],
  ['thunder_getDelegation', 'The validator an address delegates to and what that is worth, or what was delegated to a validator and its commission.'],
  ['thunder_getLogs', 'Contract events, filtered by address, topics and a block range of at most 1000.'],
  ['thunder_gasPrice', 'The gas price the node currently accepts.'],
  ['thunder_getSystemInfo', 'Chain id, network id, the rules from the genesis (minimum stake, epoch length, block subsidy, slashing, treasury, developer share, delegation commission) and the system contract addresses.'],
  ['thunder_compileContract', 'Compile ThunderScript source to bytecode.'],
  ['thunder_verifyContract', 'Whether source compiles to the code deployed at an address.'],
  ['thunder_faucetInfo', 'What the node\'s faucet pays and how often, if it has one.'],
  ['thunder_requestFaucet', 'Ask the faucet for test coins (only on nodes started with --faucet).'],
] as const

const REST = [
  ['GET', '/api/stats', 'Height, epoch, committee and stake totals.'],
  ['GET', '/api/blocks/latest?limit=25&before=H', 'Up to 50 blocks below height H (newest without it), with their transactions.'],
  ['GET', '/api/block/:height', 'One block.'],
  ['GET', '/api/tx/:hash', 'One transaction, in a block or pending.'],
  ['GET', '/api/account/:address', 'Balance, nonce, contract flag, stake and delegation, and recent transactions.'],
  ['GET', '/api/validators', 'Validators with their delegations, unbonding coins and slashed addresses.'],
  ['GET', '/api/mempool', 'Pending transactions.'],
  ['GET', '/api/contract/source/:address', 'Verified ThunderScript source, if any.'],
  ['POST', '/api/contract/verify', 'Publish source after the node confirms it compiles to the deployed code.'],
  ['GET', '/api/faucet', 'The faucet\'s limits; POST to request coins.'],
] as const

export function Developers() {
  const example = `curl -s ${API_BASE}/api/stats`
  return (
    <div className="ts-wrap">
      <PageTitle title="Developers" sub="Everything on ThunderScan comes from these two APIs. Amounts are nano-THDR (10⁻⁹ THDR) as decimal strings, so they stay exact." />
      <Card title="ThunderScan API" action={<span className="ts-inline ts-mono ts-faint">{API_BASE}<CopyButton text={API_BASE} label="Copy API address" /></span>}>
        <pre className="ts-code small">{example}</pre>
        <div className="ts-endpoints">
          {REST.map(([method, path, text]) => (
            <div key={path} className="ts-endpoint">
              <span className={`ts-method ${method.toLowerCase()}`}>{method}</span>
              <code>{path}</code>
              <span className="ts-faint">{text}</span>
            </div>
          ))}
        </div>
      </Card>
      <Card title="Node JSON-RPC 2.0" icon={<Zap size={16} />}>
        <p className="ts-note ts-block">Wallets and apps talk to a node directly: POST <code>{'{"jsonrpc":"2.0","id":1,"method":…,"params":{…}}'}</code> to its RPC port (8080 by default).</p>
        <div className="ts-rpc">
          {RPC.map(([method, text]) => (
            <div key={method} className="ts-rpc-item">
              <code>{method}</code>
              <span className="ts-faint">{text}</span>
            </div>
          ))}
        </div>
      </Card>
    </div>
  )
}

// ── Mainnet ─────────────────────────────────────────────────────────────

export function Mainnet() {
  return (
    <div className="ts-wrap">
      <div className="ts-soon">
        <img src="/logo.png" alt="" />
        <h1>Mainnet is not live yet</h1>
        <p>Thunder runs as a testnet for now. Its explorer shows real blocks from a running node; the testnet coins have no value.</p>
        <div className="ts-inline" style={{ justifyContent: 'center', gap: 10 }}>
          <Link className="ts-btn primary" to={NETWORK_BASE}>Explore the testnet</Link>
          <Link className="ts-btn" to="/faucet">Get test THDR</Link>
        </div>
      </div>
    </div>
  )
}
