import { beforeEach, describe, expect, it, vi } from 'vitest'
import { sha3_256 } from '@noble/hashes/sha3'
import { bytesToHex } from '@noble/hashes/utils'
import { Wallet } from '@thunder-sdk/wallet'
import { parseJsonExact } from '@thunder-sdk/json'
import { formatAmount, parseAmount } from '../lib/amount'
import { fetchHistory, signTx, parseAddress, TESTNET } from '../lib/chain'
import { parseDappTx } from '../lib/dapp'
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
      '{"hash":"0xab","from":"0x01","to":"0x02","value":18446744073709551615,"kind":"Transfer","block_height":7,"timestamp":3}]}}'
    const fetchMock = vi.fn(async () => new Response(body))
    vi.stubGlobal('fetch', fetchMock)
    try {
      const history = await fetchHistory(TESTNET, '0x01')
      expect(history).toHaveLength(1)
      expect(history[0].value).toBe(18446744073709551615n)
      expect(formatAmount(history[0].value, 4)).toBe('18,446,744,073.7095')
      const sent = JSON.parse((fetchMock.mock.calls[0] as unknown as [string, RequestInit])[1].body as string)
      expect(sent.method).toBe('thunder_getTransactionsByAddress')
      expect(sent.params).toEqual({ address: '0x01', limit: 50 })
    } finally {
      vi.unstubAllGlobals()
    }
  })
})
