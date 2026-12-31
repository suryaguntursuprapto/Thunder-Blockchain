import { beforeEach, describe, expect, it, vi } from 'vitest'
import { sha3_256 } from '@noble/hashes/sha3'
import { bytesToHex } from '@noble/hashes/utils'
import { Wallet } from '@thunder-sdk/wallet'
import { parseJsonExact } from '@thunder-sdk/json'
import { formatAmount, parseAmount } from '../lib/amount'
import {
  checkServiceUrl, CALL_GAS, partialUnstakeData, partialUnstakeProblem, exceedsShareCap, fetchPending, speedUp, speedUpPrice, explorerTxUrl, fetchHistory, fetchStaking, loadTestnet, shareAfter, permissionFor, resetTestnet, saveTestnet, signTx, parseAddress, TESTNET,
} from '../lib/chain'
import { connectSite, connectedAddress, connectedSites, disconnectAddress, disconnectSite, parseDappTx } from '../lib/dapp'
import { localKv, sessionKv } from '../lib/kv'
import { accountFromMnemonic, newMnemonic } from '../lib/keys'
import * as vault from '../lib/vault'

const M12 = 'abandon '.repeat(11) + 'about'
const M24 = 'abandon '.repeat(23) + 'art'
const TO = '0x' + 'ab'.repeat(32)

describe('key derivation', () => {
  // Vectors printed by `thunder-cli wallet derive-address`.
  it('matches the Rust implementation', () => {
    expect(accountFromMnemonic(M12)).toMatchObject({
      address: '0x6525efefa6f0d7f5de10bfecdef6db7fb157a344790824c2570a714a5708f04b',
      privateKey: '62b678e1c6b107b1640650ba1af2efaa2b6a2e46b8f27f8b08bdcd57bb61b877',
    })
    expect(accountFromMnemonic(M24, 3)).toMatchObject({
      address: '0x39e7bb94d4a561b7b1dc368b1c881a639b961a5995a887db1338fa6b13b79fa5',
      privateKey: '2d8d9ce211899ef63bb3ffc15f35b548533f6c5639880f41a790239f923d0b3a',
    })
  })

  it('generates 24 valid, different words and rejects a bad checksum', () => {
    const phrase = newMnemonic()
    expect(phrase.split(' ')).toHaveLength(24)
    expect(phrase).not.toBe(newMnemonic())
    expect(accountFromMnemonic(`  ${phrase.toUpperCase()}\n`).mnemonic).toBe(phrase)
    expect(() => accountFromMnemonic('abandon '.repeat(12))).toThrow(/Invalid recovery phrase/)
  })
})

describe('amounts', () => {
  it('parses exactly, without floats', () => {
    expect(parseAmount('1.1')).toBe(1_100_000_000n)
    expect(parseAmount('0.000000001')).toBe(1n)
    expect(parseAmount('1000000000.000000001')).toBe(1_000_000_000_000_000_001n)
  })
  it.each(['', '0', '-1', '1e9', '1,5', '.5', '1.0000000001', '99999999999999999999', 'NaN'])('rejects %j', text => {
    expect(() => parseAmount(text)).toThrow()
  })
  it('formats by truncating', () => {
    expect(formatAmount(1_999_999_999n, 4)).toBe('1.9999')
    expect(formatAmount(1_000_000_000_000_000_001n)).toBe('1,000,000,000.000000001')
  })
  it('reads large JSON integers exactly and leaves strings alone', () => {
    expect(parseJsonExact('{"balance":999999999999999999,"n":5,"s":"a:1234567890123456789,\\""}')).toEqual({
      balance: '999999999999999999', n: 5, s: 'a:1234567890123456789,"',
    })
  })
})

describe('transactions', () => {
  const account = accountFromMnemonic(M12)
  const KIND_OFFSET = 8 + 8 + 32 + 32 + 8 + 8 /* data length */ + 8 + 8

  it('signs with a hybrid signature that covers the sender', () => {
    const tx = signTx(account, 100n, 7n, { kind: 'transfer', to: TO, value: 5n })
    expect('0x' + bytesToHex(tx.from)).toBe(account.address)
    expect(tx.signature).toHaveLength(3373)
    const hash = () => sha3_256(tx.serializeForSignature())
    expect(Wallet.verify(tx.public_key, hash(), tx.signature)).toBe(true)
    tx.from = new Uint8Array(32)
    expect(Wallet.verify(tx.public_key, hash(), tx.signature)).toBe(false)
  })

  // The wire index differs from the signed kind id for contract calls.
  it.each([['transfer', 0, 0], ['call', 1, 4], ['stake', 3, 4]] as const)('encodes %s on the wire', (kind, index, dataLength) => {
    const tx = signTx(account, 100n, 0n, { kind, to: TO, value: 1n, functionName: 'ping' })
    expect(tx.serialize()[KIND_OFFSET + dataLength]).toBe(index)
  })

  it('names the validator in a delegation and carries no amount in an unstake', () => {
    const validator = '0x' + 'cd'.repeat(32)
    const delegation = signTx(account, 100n, 0n, { kind: 'delegate', to: TO, value: 9n, validator })
    expect(delegation.kind).toBe(3) // Stake
    expect('0x' + bytesToHex(delegation.data)).toBe(validator)
    expect(delegation.value).toBe(9n)
    // The node reads a 32-byte stake as a delegation: a bad address must not get there.
    expect(() => signTx(account, 100n, 0n, { kind: 'delegate', to: TO, value: 9n, validator: '0x12' })).toThrow()
    expect(() => signTx(account, 100n, 0n, { kind: 'delegate', to: TO, value: 9n })).toThrow()

    const unstake = signTx(account, 100n, 1n, { kind: 'unstake', to: TO, value: 0n })
    expect(unstake.kind).toBe(4) // Unstake
    expect(new TextDecoder().decode(unstake.data)).toBe('withdraw_all')
    expect(() => signTx(account, 100n, 1n, { kind: 'unstake', to: TO, value: 1n })).toThrow()
  })

  it('rejects malformed recipients instead of padding them', () => {
    for (const bad of ['', '0x', '0xabc', TO + '00', TO.slice(0, -2), '0x' + 'zz'.repeat(32), '0x' + '00'.repeat(32)]) {
      expect(() => parseAddress(bad)).toThrow()
    }
  })
})

describe('dApp transaction parameters', () => {
  it('accepts transfers and calls', () => {
    expect(parseDappTx([{ to: TO, value: '5' }])).toEqual({ to: TO, value: '5' })
    expect(parseDappTx({ to: TO, function: 'increment' })).toEqual({ to: TO, value: '0', functionName: 'increment' })
  })
  it.each([
    undefined, null, 'x', [], {}, { to: 5 }, { to: '0xabc', value: '1' }, { to: TO }, { to: TO, value: 5 },
    { to: TO, value: '-1' }, { to: TO, value: '18446744073709551616' }, { to: TO, value: '1', function: 'a b' },
    { to: TO, value: '1', function: '' }, { to: TO, value: '1', function: null },
  ])('rejects %j', params => {
    expect(() => parseDappTx(params)).toThrow()
  })
})

describe('vault', () => {
  const a = accountFromMnemonic(M12)
  const b = accountFromMnemonic(M24)

  beforeEach(async () => {
    localStorage.clear()
    await vault.lock()
    vi.useRealTimers()
  })

  it('keeps no secret readable on disk', async () => {
    await vault.createVault('correct horse', [a])
    const disk = JSON.stringify(await localKv.get('thunder_vault'))
    expect(disk).not.toContain(a.privateKey)
    expect(disk).not.toContain('abandon')
    expect(disk).not.toContain(a.address.slice(2))
  })

  it('opens only with the right password and detects tampering', async () => {
    await vault.createVault('correct horse', [a])
    await vault.lock()
    await expect(vault.loadAccounts()).rejects.toThrow('locked')
    await expect(vault.unlock('wrong horse')).rejects.toThrow('Wrong password')
    expect(await vault.isUnlocked()).toBe(false)
    expect(await vault.unlock('correct horse')).toEqual([a])

    const stored = (await localKv.get<{ ciphertext: string }>('thunder_vault'))!
    const flipped = (stored.ciphertext[0] === '0' ? '1' : '0') + stored.ciphertext.slice(1)
    await localKv.set('thunder_vault', { ...stored, ciphertext: flipped })
    await expect(vault.unlock('correct horse')).rejects.toThrow()
  })

  it('refuses short passwords and never overwrites a wallet', async () => {
    await expect(vault.createVault('short', [a])).rejects.toThrow('at least')
    await vault.createVault('correct horse', [a])
    await expect(vault.createVault('another one', [b])).rejects.toThrow('already exists')
  })

  it('locks itself after the idle deadline', async () => {
    await vault.createVault('correct horse', [a])
    vi.useFakeTimers({ now: Date.now() + vault.AUTO_LOCK_MS - 1000, toFake: ['Date'] })
    expect(await vault.isUnlocked()).toBe(true)
    vi.setSystemTime(Date.now() + 2000)
    expect(await vault.isUnlocked()).toBe(false)
    expect(await sessionKv.get(vault.SESSION_KEY)).toBeUndefined()
  })

  it('adds without duplicates and deletes the vault with the last account', async () => {
    await vault.createVault('correct horse', [a])
    expect(await vault.addAccount(b)).toHaveLength(2)
    expect(await vault.addAccount(b)).toHaveLength(2)
    expect(await vault.removeAccount(a.address)).toEqual([b])
    expect(await vault.removeAccount(b.address)).toEqual([])
    expect(await vault.vaultExists()).toBe(false)
  })

  it('migrates plaintext wallets and erases the plaintext', async () => {
    localStorage.setItem('thunder_wallets', JSON.stringify([
      { privateKey: a.privateKey, address: a.address }, { privateKey: '0x' + b.privateKey, address: b.address },
    ]))
    localStorage.setItem('thunder_mnemonic', M12)
    const legacy = await vault.readLegacyAccounts()
    await vault.createVault('correct horse', legacy)
    const stored = await vault.absorbLegacy()
    expect(stored.map(x => x.address)).toEqual([a.address, b.address])
    expect(stored[0].mnemonic).toBe(M12)
    expect(localStorage.getItem('thunder_wallets')).toBeNull()
    expect(localStorage.getItem('thunder_mnemonic')).toBeNull()
  })

  it('keeps the plaintext if a legacy key cannot be read', async () => {
    localStorage.setItem('thunder_wallets', JSON.stringify([{ privateKey: 'garbage', address: '0x' }]))
    await vault.createVault('correct horse', [a])
    await expect(vault.absorbLegacy()).rejects.toThrow()
    expect(localStorage.getItem('thunder_wallets')).not.toBeNull()
  })
})

describe('history', () => {
  it('reads the node history with exact amounts', async () => {
    const body = '{"jsonrpc":"2.0","id":1,"result":{"transactions":[' +
      '{"hash":"0xab","from":"0x01","to":"0x02","value":18446744073709551615,"kind":"ContractCall","block_height":7,"timestamp":3,"status":"failed",' +
      '"nonce":4,"gas_limit":200000,"gas_price":1,"gas_used":21000,"fee":"21000","error":"target is not a contract","contract_address":null},' +
      '{"hash":"0xcd","from":"0x01","to":"0x02","value":"5","kind":"Transfer","block_height":6,"timestamp":2}]}}'
    const fetchMock = vi.fn(async () => new Response(body))
    vi.stubGlobal('fetch', fetchMock)
    try {
      const history = await fetchHistory(TESTNET, '0x01')
      expect(history).toHaveLength(2)
      expect(history[0].value).toBe(18446744073709551615n)
      expect(history[0].status).toBe('failed')
      // Amounts as strings (newer nodes) read the same; no status means unknown.
      expect(history[1].value).toBe(5n)
      expect(history[1].status).toBe('unknown')
      // What the details screen shows: the cost, and why it failed.
      expect(history[0]).toMatchObject({ nonce: 4, gas_limit: 200000n, gas_used: 21000n, fee: 21000n, error: 'target is not a contract', contract_address: null })
      // Older nodes left these out: unknown, not zero.
      expect(history[1]).toMatchObject({ nonce: null, gas_used: null, fee: null, error: null })
      expect(formatAmount(history[0].value, 4)).toBe('18,446,744,073.7095')
      const sent = JSON.parse((fetchMock.mock.calls[0] as unknown as [string, RequestInit])[1].body as string)
      expect(sent.method).toBe('thunder_getTransactionsByAddress')
      expect(sent.params).toEqual({ address: '0x01', limit: 50 })
    } finally {
      vi.unstubAllGlobals()
    }
  })
})

describe('partial unstake', () => {
  it('names the amount after "withdraw", as the node reads it', () => {
    const account = accountFromMnemonic(M12)
    const tx = signTx(account, 100n, 2n, { kind: 'unstake', to: TO, value: 0n, amount: 258n })
    expect(new TextDecoder().decode(tx.data.slice(0, 8))).toBe('withdraw')
    expect([...tx.data.slice(8)]).toEqual([2, 1, 0, 0, 0, 0, 0, 0])
    expect(tx.value).toBe(0n)
    expect(() => partialUnstakeData(0n)).toThrow()
    expect(() => partialUnstakeData(1n << 64n)).toThrow()
    // Without an amount: everything, as before.
    const all = signTx(account, 100n, 2n, { kind: 'unstake', to: TO, value: 0n })
    expect(new TextDecoder().decode(all.data)).toBe('withdraw_all')
  })

  it('refuses what the node would', () => {
    const own = { delegation: null, ownStake: 5_000n, minStake: 1_000n }
    expect(partialUnstakeProblem(own, 1_500n)).toBeNull()
    expect(partialUnstakeProblem(own, 5_000n)).toBeNull()
    expect(partialUnstakeProblem(own, 4_500n)).toContain('minimum')
    expect(partialUnstakeProblem(own, 5_001n)).toContain('more than')
    expect(partialUnstakeProblem(own, 0n)).not.toBeNull()
    const delegated = { delegation: { validator: TO, amount: 300n }, ownStake: 0n, minStake: 1_000n }
    expect(partialUnstakeProblem(delegated, 299n)).toBeNull()
    expect(partialUnstakeProblem(delegated, 301n)).toContain('delegation')
  })
})

describe('speed up', () => {
  it('asks for 10% more, at least 1 more, and no less than the node asks', () => {
    expect(speedUpPrice(100n, 1n)).toBe(110n)
    expect(speedUpPrice(5n, 1n)).toBe(6n)
    expect(speedUpPrice(1n, 1n)).toBe(2n)
    expect(speedUpPrice(100n, 500n)).toBe(500n)
  })

  it('signs the same transaction again at the new price', async () => {
    const account = accountFromMnemonic(M12)
    const network = { ...TESTNET, chainId: 100n }
    const pending = '{"jsonrpc":"2.0","id":1,"result":{"transactions":[' +
      `{"hash":"0x01","from":"${account.address}","to":"${TO}","value":18446744073709551615,"nonce":3,"kind":"ContractCall",` +
      `"gas_limit":${CALL_GAS},"gas_price":5,"data":"0x70696e67","status":"pending"}],"replace_bump_percent":10}}`
    const fetchMock = vi.fn(async (_url: string, init: RequestInit) => {
      const { method } = JSON.parse(init.body as string)
      return new Response(method === 'thunder_sendTransaction'
        ? '{"jsonrpc":"2.0","id":1,"result":{"tx_hash":"0x02"}}'
        : pending)
    })
    vi.stubGlobal('fetch', fetchMock)
    try {
      const [tx] = await fetchPending(network, account.address)
      expect(tx).toMatchObject({ nonce: 3n, gasPrice: 5n, value: 18446744073709551615n, kind: 'ContractCall' })
      expect(await speedUp(network, account, tx, speedUpPrice(tx.gasPrice, 1n))).toBe('0x02')
      const sent = JSON.parse((fetchMock.mock.calls[1] as unknown as [string, RequestInit])[1].body as string)
      expect(sent.method).toBe('thunder_sendTransaction')
      // Byte for byte what the wallet signs for that call, at 6 instead of 5.
      const expected = signTx(account, 100n, 3n, { kind: 'call', to: TO, value: 18446744073709551615n, functionName: 'ping' }, 6n)
      expect(sent.params.data).toBe(bytesToHex(expected.serialize()))
      await expect(speedUp(network, account, { ...tx, kind: 'Mystery' }, 6n)).rejects.toThrow('cannot be sped up')
    } finally {
      vi.unstubAllGlobals()
    }
  })
})

describe('staking', () => {
  it('reads own stake, delegation and unbonding coins from the node', async () => {
    const me = '0x' + '01'.repeat(32)
    const validator = '0x' + '02'.repeat(32)
    const results: Record<string, unknown> = {
      thunder_getValidators: {
        epoch: 7,
        validators: [
          { address: me.toUpperCase().replace('0X', '0x'), stake: '5000', delegated: '1000', in_committee: true },
          { address: validator, stake: 18446744073709551615n.toString(), delegated: '3', in_committee: false },
        ],
        unbonding: [
          { address: me, amount: '40', release_epoch: 9 },
          { address: validator, amount: '50', release_epoch: 9 },
        ],
      },
      thunder_getSystemInfo: {
        params: { min_stake: '1000', slash_percent: 10, unbonding_epochs: 2, delegation_commission_percent: 10 },
        system_contracts: { StakingPool: '0x' + '0f'.repeat(32) },
        validator_share_cap: { percent: 33, min_validators: 4, applies: false },
      },
      thunder_getDelegation: { delegation: { validator, amount: '700' }, commission_percent: 12 },
    }
    const fetchMock = vi.fn(async (_url: string, init: RequestInit) => {
      const { method } = JSON.parse(init.body as string)
      return new Response(JSON.stringify({ jsonrpc: '2.0', id: 1, result: results[method] }))
    })
    vi.stubGlobal('fetch', fetchMock)
    try {
      const info = await fetchStaking(TESTNET, me)
      expect(info.ownStake).toBe(4000n) // its vote less what is delegated to it
      expect(info.delegation).toEqual({ validator, amount: 700n })
      expect(info.unbonding).toEqual([{ amount: 40n, releaseEpoch: 9 }])
      expect(info.validators[1].stake).toBe(18446744073709551615n)
      expect(info).toMatchObject({ epoch: 7, commissionPercent: 12, slashPercent: 10, unbondingEpochs: 2, minStake: 1000n, pool: '0x' + '0f'.repeat(32) })
      // The node says the cap does not apply yet (too few validators).
      expect(info.shareCapPercent).toBeNull()
      const asked = fetchMock.mock.calls.map(c => JSON.parse((c[1] as RequestInit).body as string))
      expect(asked.find(r => r.method === 'thunder_getDelegation').params).toEqual({ address: me })
    } finally {
      vi.unstubAllGlobals()
    }
  })
})

describe('validator share cap', () => {
  const v = (address: string, stake: bigint) => ({ address, stake, delegated: 0n, inCommittee: true })
  // Four equal validators of 1000.
  const validators = ['a', 'b', 'c', 'd'].map(c => v('0x' + c.repeat(64), 1000n))
  const first = validators[0].address

  it('works out shares as the node does', () => {
    expect(shareAfter(validators, first)).toBe(25)
    expect(shareAfter(validators, first, 1000n)).toBe(40)
    expect(shareAfter(validators, '0x' + 'e'.repeat(64))).toBe(0)
  })

  it('refuses what the node would refuse, only when the cap applies', () => {
    const capped = { validators, shareCapPercent: 33 }
    // (1000 + d)·100 > (4000 + d)·33 once d > 477.6
    expect(exceedsShareCap(capped, first, 477n)).toBe(false)
    expect(exceedsShareCap(capped, first, 478n)).toBe(true)
    expect(exceedsShareCap({ validators, shareCapPercent: null }, first, 10_000n)).toBe(false)
  })
})

describe('backup and password change', () => {
  const a = accountFromMnemonic(M12)
  beforeEach(async () => {
    localStorage.clear()
    await vault.lock()
  })

  it('shows secrets only for the right password', async () => {
    await vault.createVault('correct horse', [a])
    await expect(vault.revealAccounts('wrong horse')).rejects.toThrow('Wrong password')
    const [shown] = await vault.revealAccounts('correct horse')
    expect(shown.privateKey).toBe(a.privateKey)
    expect(shown.mnemonic).toBe(M12)
  })

  it('re-encrypts under the new password and keeps the accounts', async () => {
    await vault.createVault('correct horse', [a])
    const before = (await localKv.get<{ kdf: { salt: string } }>('thunder_vault'))!
    await expect(vault.changePassword('wrong horse', 'battery staple')).rejects.toThrow('Wrong password')
    await expect(vault.changePassword('correct horse', 'short')).rejects.toThrow('at least')
    await vault.changePassword('correct horse', 'battery staple')
    // Still unlocked, with the new key.
    expect(await vault.loadAccounts()).toEqual([a])
    const after = (await localKv.get<{ kdf: { salt: string } }>('thunder_vault'))!
    expect(after.kdf.salt).not.toBe(before.kdf.salt)
    await vault.lock()
    await expect(vault.unlock('correct horse')).rejects.toThrow('Wrong password')
    expect(await vault.unlock('battery staple')).toEqual([a])
  })
})

describe('connected sites', () => {
  beforeEach(() => localStorage.clear())

  it('lists sites and disconnects one without touching the others', async () => {
    await connectSite('https://b.example', '0x02')
    await connectSite('https://a.example', '0x01')
    await connectSite('https://c.example', '0x01')
    expect(await connectedSites()).toEqual([
      { origin: 'https://a.example', address: '0x01' },
      { origin: 'https://b.example', address: '0x02' },
      { origin: 'https://c.example', address: '0x01' },
    ])
    await disconnectSite('https://a.example')
    expect(await connectedAddress('https://a.example')).toBeUndefined()
    expect(await connectedAddress('https://c.example')).toBe('0x01')
    await disconnectAddress('0x01')
    expect(await connectedSites()).toEqual([{ origin: 'https://b.example', address: '0x02' }])
  })
})

describe('testnet settings', () => {
  beforeEach(() => localStorage.clear())

  it('accepts https anywhere and http only on this computer', () => {
    expect(checkServiceUrl(' https://rpc.example.org/ ', 'node')).toBe('https://rpc.example.org')
    expect(checkServiceUrl('https://example.org/rpc/', 'node')).toBe('https://example.org/rpc')
    expect(checkServiceUrl('http://127.0.0.1:8080', 'node')).toBe('http://127.0.0.1:8080')
    expect(checkServiceUrl('http://localhost:5173', 'explorer')).toBe('http://localhost:5173')
    for (const bad of ['http://rpc.example.org', 'ftp://x.org', 'javascript:alert(1)', 'rpc.example.org',
      'https://user:pw@x.org', 'https://x.org/?a=1', 'http://127.0.0.1.evil.org']) {
      expect(() => checkServiceUrl(bad, 'node')).toThrow()
    }
  })

  it('asks for a host permission only for other computers', () => {
    expect(permissionFor('http://127.0.0.1:8080')).toBeUndefined()
    expect(permissionFor('https://rpc.example.org:8443/x')).toBe('https://rpc.example.org/*')
  })

  it('saves, loads and resets, keeping the chain id pinned', async () => {
    expect(await loadTestnet()).toEqual(TESTNET)
    const saved = await saveTestnet({ rpcUrl: 'https://rpc.example.org/', explorerUrl: 'https://scan.example.org' })
    expect(saved.chainId).toBe(TESTNET.chainId)
    expect(await loadTestnet()).toEqual(saved)
    expect(explorerTxUrl(saved, '0xab')).toBe('https://scan.example.org/thunderscan/testnet?tx=0xab')
    await expect(saveTestnet({ rpcUrl: 'http://evil.org', explorerUrl: 'https://scan.example.org' })).rejects.toThrow()
    expect((await loadTestnet()).rpcUrl).toBe('https://rpc.example.org')
    // Something stored that today's rules refuse is not used.
    await localKv.set('thunder_testnet_settings', { rpcUrl: 'http://evil.org', explorerUrl: 'x' })
    expect(await loadTestnet()).toEqual(TESTNET)
    await resetTestnet()
    expect(await loadTestnet()).toEqual(TESTNET)
  })
})
