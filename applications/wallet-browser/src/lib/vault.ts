import { scryptAsync } from '@noble/hashes/scrypt'
import { bytesToHex, hexToBytes, randomBytes } from '@noble/hashes/utils'
import { localKv, sessionKv } from './kv'
import { accountFromMnemonic, accountFromPrivateKey, type Account } from './keys'

const VAULT_KEY = 'thunder_vault'
export const SESSION_KEY = 'thunder_unlocked'
export const AUTO_LOCK_MS = 15 * 60 * 1000
export const MIN_PASSWORD_LENGTH = 8

const KDF = { N: 2 ** 17, r: 8, p: 1 }

interface StoredVault {
  version: 1
  kdf: { N: number; r: number; p: number; salt: string }
  iv: string
  ciphertext: string
}

interface Session {
  key: string
  expiresAt: number
}

export class WrongPasswordError extends Error {
  constructor() {
    super('Wrong password')
  }
}

export class LockedError extends Error {
  constructor() {
    super('Wallet is locked')
  }
}

const deriveKey = (password: string, kdf: StoredVault['kdf']) =>
  scryptAsync(password.normalize('NFKC'), hexToBytes(kdf.salt), { N: kdf.N, r: kdf.r, p: kdf.p, dkLen: 32 })

const importKey = (key: Uint8Array) =>
  crypto.subtle.importKey('raw', key, 'AES-GCM', false, ['encrypt', 'decrypt'])

async function encrypt(key: Uint8Array, kdf: StoredVault['kdf'], accounts: Account[]): Promise<StoredVault> {
  const iv = randomBytes(12)
  const plain = new TextEncoder().encode(JSON.stringify(accounts))
  const sealed = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, await importKey(key), plain)
  return { version: 1, kdf, iv: bytesToHex(iv), ciphertext: bytesToHex(new Uint8Array(sealed)) }
}

async function decrypt(key: Uint8Array, vault: StoredVault): Promise<Account[]> {
  let plain: ArrayBuffer
  try {
    plain = await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: hexToBytes(vault.iv) },
      await importKey(key),
      hexToBytes(vault.ciphertext),
    )
  } catch {
    throw new WrongPasswordError()
  }
  return JSON.parse(new TextDecoder().decode(plain))
}

const startSession = (key: string) =>
  sessionKv.set(SESSION_KEY, { key, expiresAt: Date.now() + AUTO_LOCK_MS } satisfies Session)

async function sessionKey(): Promise<Uint8Array | null> {
  const session = await sessionKv.get<Session>(SESSION_KEY)
  if (!session) return null
  if (Date.now() >= session.expiresAt) {
    await lock()
    return null
  }
  return hexToBytes(session.key)
}

export const vaultExists = async () => (await localKv.get(VAULT_KEY)) !== undefined

/** Whether the vault is open; also wipes an expired session key. */
export const isUnlocked = async () => (await sessionKey()) !== null

export const lock = () => sessionKv.remove(SESSION_KEY)

/** Push back the auto-lock deadline after user activity. */
export async function touch(): Promise<void> {
  const key = await sessionKey()
  if (key) await startSession(bytesToHex(key))
}

export async function createVault(password: string, accounts: Account[]): Promise<void> {
  if (password.length < MIN_PASSWORD_LENGTH) {
    throw new Error(`Password must be at least ${MIN_PASSWORD_LENGTH} characters`)
  }
  if (await vaultExists()) throw new Error('A wallet already exists')
  const kdf = { ...KDF, salt: bytesToHex(randomBytes(16)) }
  const key = await deriveKey(password, kdf)
  await localKv.set(VAULT_KEY, await encrypt(key, kdf, accounts))
  await startSession(bytesToHex(key))
}

export async function unlock(password: string): Promise<Account[]> {
  const vault = await localKv.get<StoredVault>(VAULT_KEY)
  if (!vault) throw new Error('No wallet found')
  const key = await deriveKey(password, vault.kdf)
  const accounts = await decrypt(key, vault)
  await startSession(bytesToHex(key))
  return accounts
}

/**
 * The accounts, decrypted with `password` rather than the session key: before
 * secrets are shown, the person at the keyboard proves they know it.
 * Throws WrongPasswordError.
 */
export async function revealAccounts(password: string): Promise<Account[]> {
  const vault = await localKv.get<StoredVault>(VAULT_KEY)
  if (!vault) throw new Error('No wallet found')
  return decrypt(await deriveKey(password, vault.kdf), vault)
}

/** Re-encrypt the vault under a new password, with a new salt. */
export async function changePassword(current: string, next: string): Promise<void> {
  if (next.length < MIN_PASSWORD_LENGTH) {
    throw new Error(`Password must be at least ${MIN_PASSWORD_LENGTH} characters`)
  }
  const accounts = await revealAccounts(current)
  const kdf = { ...KDF, salt: bytesToHex(randomBytes(16)) }
  const key = await deriveKey(next, kdf)
  await localKv.set(VAULT_KEY, await encrypt(key, kdf, accounts))
  await startSession(bytesToHex(key))
}

/** Decrypt the accounts with the session key. Throws LockedError when locked. */
export async function loadAccounts(): Promise<Account[]> {
  const key = await sessionKey()
  const vault = await localKv.get<StoredVault>(VAULT_KEY)
  if (!key || !vault) throw new LockedError()
  return decrypt(key, vault)
}

async function saveAccounts(accounts: Account[]): Promise<void> {
  const key = await sessionKey()
  const vault = await localKv.get<StoredVault>(VAULT_KEY)
  if (!key || !vault) throw new LockedError()
  await localKv.set(VAULT_KEY, await encrypt(key, vault.kdf, accounts))
}

/** Add an account (no-op if already present) and return the updated list. */
export async function addAccount(account: Account): Promise<Account[]> {
  const accounts = await loadAccounts()
  if (accounts.some(a => a.address === account.address)) return accounts
  const updated = [...accounts, account]
  await saveAccounts(updated)
  return updated
}

/** Remove an account. Removing the last one deletes the vault. */
export async function removeAccount(address: string): Promise<Account[]> {
  const updated = (await loadAccounts()).filter(a => a.address !== address)
  if (updated.length === 0) {
    await localKv.remove(VAULT_KEY)
    await lock()
  } else {
    await saveAccounts(updated)
  }
  return updated
}

// ── Migration from versions that stored keys unencrypted ────────────────────

const LEGACY_KEYS = ['thunder_wallets', 'thunder_private_key', 'thunder_address', 'thunder_mnemonic']

/** Accounts left in plaintext by older versions, or [] if there are none. */
export async function readLegacyAccounts(): Promise<Account[]> {
  const keys: string[] = []
  const stored = localStorage.getItem('thunder_wallets')
  if (stored) keys.push(...(JSON.parse(stored) as { privateKey: string }[]).map(w => w.privateKey))
  const single = localStorage.getItem('thunder_private_key')
  if (single) keys.push(single)
  if (typeof chrome !== 'undefined' && chrome.storage) {
    const old = await localKv.get<string>('thunder_private_key')
    if (old) keys.push(old)
  }

  const accounts = new Map<string, Account>()
  for (const key of keys) {
    const account = accountFromPrivateKey(key)
    accounts.set(account.address, account)
  }

  const mnemonic = localStorage.getItem('thunder_mnemonic')
  if (mnemonic) {
    let owner: Account | undefined
    try {
      owner = accountFromMnemonic(mnemonic)
    } catch {
      // Not a phrase this wallet can use; the private keys above still migrate.
    }
    if (owner) accounts.set(owner.address, owner)
  }
  return [...accounts.values()]
}

/**
 * Move legacy plaintext accounts into the unlocked vault, check they read
 * back, and only then erase the plaintext. Safe to repeat if interrupted.
 */
export async function absorbLegacy(): Promise<Account[]> {
  const legacy = await readLegacyAccounts()
  for (const account of legacy) await addAccount(account)
  const stored = await loadAccounts()
  if (!legacy.every(l => stored.some(a => a.privateKey === l.privateKey))) {
    throw new Error('Could not verify the encrypted wallet')
  }
  for (const key of LEGACY_KEYS) localStorage.removeItem(key)
  if (typeof chrome !== 'undefined' && chrome.storage) await localKv.remove('thunder_private_key')
  return stored
}
