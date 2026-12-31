import { describe, expect, it } from 'vitest'
import { Contract, ThunderProvider, Wallet } from '@thunder-sdk/index'
import { hexToBytes } from '@noble/hashes/utils'
import { TESTNET, fetchStaking, rpc, sendTx, type Network } from '../lib/chain'
import { accountFromMnemonic, accountFromPrivateKey, newMnemonic } from '../lib/keys'

// Needs a running node and a funded key:
//   THUNDER_E2E_SECRET=<hex> [THUNDER_E2E_RPC=http://127.0.0.1:8080] npm test
const secret = process.env.THUNDER_E2E_SECRET?.trim()
const network: Network = { ...TESTNET, rpcUrl: process.env.THUNDER_E2E_RPC ?? TESTNET.rpcUrl }

const SOURCE = `contract Counter {
    state count: u64;
    fn init() { self.count = 0; }
    fn increment() { self.count = self.count + 1; }
    fn getCount() { return self.count; }
}`

const until = async <T>(read: () => Promise<T>, done: (value: T) => boolean): Promise<T> => {
  for (let i = 0; i < 40; i++) {
    const value = await read()
    if (done(value)) return value
    await new Promise(resolve => setTimeout(resolve, 500))
  }
  throw new Error('Timed out waiting for the chain')
}

describe.skipIf(!secret)('against a live node', () => {
  const balance = async (address: string) =>
    BigInt((await rpc<{ balance?: string | number }>(network, 'thunder_getBalance', { address })).balance ?? 0)

  it('transfers and stakes with locally signed transactions', async () => {
    const funder = accountFromPrivateKey(secret!)
    const user = accountFromMnemonic(newMnemonic())
    await sendTx(network, funder, { kind: 'transfer', to: user.address, value: 5_000_000_000n })
    await until(() => balance(user.address), b => b === 5_000_000_000n)

    const { system_contracts } = await rpc<{ system_contracts: { StakingPool: string } }>(network, 'thunder_getSystemInfo')
    await sendTx(network, user, { kind: 'stake', to: system_contracts.StakingPool, value: 1_000_000_000n })
    const left = await until(() => balance(user.address), b => b < 5_000_000_000n)
    expect(left).toBeLessThan(4_000_000_000n)
    expect(left).toBeGreaterThan(3_999_000_000n)
  }, 60_000)

  // The funder must be a validator (the node's own key on a private network).
  it('delegates to a validator and undelegates', async () => {
    const funder = accountFromPrivateKey(secret!)
    const user = accountFromMnemonic(newMnemonic())
    await sendTx(network, funder, { kind: 'transfer', to: user.address, value: 5_000_000_000n })
    await until(() => balance(user.address), b => b === 5_000_000_000n)
    const before = await fetchStaking(network, funder.address)
    const validator = before.validators.find(v => v.address === funder.address)
    expect(validator, 'the funder must be a validator').toBeDefined()

    await sendTx(network, user, { kind: 'delegate', to: before.pool, value: 2_000_000_000n, validator: funder.address })
    const delegated = await until(() => fetchStaking(network, user.address), s => s.delegation !== null)
    expect(delegated.delegation!.validator).toBe(funder.address)
    expect(delegated.delegation!.amount).toBeGreaterThanOrEqual(2_000_000_000n)
    const theirs = delegated.validators.find(v => v.address === funder.address)!
    expect(theirs.delegated).toBeGreaterThanOrEqual(2_000_000_000n)
    expect(theirs.stake - theirs.delegated).toBe(validator!.stake - validator!.delegated)

    await sendTx(network, user, { kind: 'unstake', to: before.pool, value: 0n })
    const after = await until(() => fetchStaking(network, user.address), s => s.delegation === null)
    expect(after.unbonding).toHaveLength(1)
    expect(after.unbonding[0].amount).toBeGreaterThanOrEqual(2_000_000_000n)
    expect(after.unbonding[0].releaseEpoch).toBe(after.epoch + after.unbondingEpochs)
  }, 60_000)

  it('deploys and calls a contract through the SDK', async () => {
    const provider = new ThunderProvider(network.rpcUrl)
    const wallet = new Wallet(hexToBytes(secret!))
    const bytecode = await provider.compileContract(SOURCE)
    const hash = await Contract.deploy(provider, wallet, bytecode, undefined, 1n)
    const tx = await until(
      () => rpc<{ contract_address?: string; status?: string }>(network, 'thunder_getTransactionByHash', { hash }).catch(() => null),
      t => Boolean(t?.contract_address),
    )
    const counter = new Contract(tx!.contract_address!, provider, wallet)
    await until(() => counter.read('getCount').catch(() => null), r => r?.return_value === '0')
    await counter.send(Buffer.from('increment').toString('hex'), 0n, 200_000n, 1n)
    await until(() => counter.read('getCount'), r => r.return_value === '1')
  }, 60_000)
})
