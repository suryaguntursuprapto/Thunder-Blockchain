import { generateMnemonic, mnemonicToSeedSync, validateMnemonic } from '@scure/bip39'
import { wordlist } from '@scure/bip39/wordlists/english'
import { hkdf } from '@noble/hashes/hkdf'
import { sha512 } from '@noble/hashes/sha2'
import { bytesToHex, hexToBytes } from '@noble/hashes/utils'
import { Wallet } from '@thunder-sdk/wallet'

export interface Account {
  /** 32-byte master secret, hex without 0x. */
  privateKey: string
  /** 0x-prefixed 32-byte address. */
  address: string
  mnemonic?: string
}

export const normalizeMnemonic = (phrase: string) => phrase.trim().toLowerCase().split(/\s+/).join(' ')

/** A new 24-word (256-bit) recovery phrase, generated on this device. */
export const newMnemonic = () => generateMnemonic(wordlist, 256)

/** Same derivation as `derive_keypair_from_seed` in thunder-core. */
export function accountFromMnemonic(phrase: string, index = 0): Account {
  const mnemonic = normalizeMnemonic(phrase)
  if (!validateMnemonic(mnemonic, wordlist)) {
    throw new Error('Invalid recovery phrase: check the words and their order')
  }
  const seed = mnemonicToSeedSync(mnemonic)
  const secret = hkdf(sha512, seed, undefined, `thunder-pq-account-${index}`, 32)
  return { ...accountFromPrivateKey(bytesToHex(secret)), mnemonic }
}

export function accountFromPrivateKey(hex: string): Account {
  const privateKey = hex.trim().replace(/^0x/i, '').toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(privateKey)) throw new Error('Invalid private key')
  return { privateKey, address: '0x' + new Wallet(hexToBytes(privateKey)).getAddressHex() }
}
