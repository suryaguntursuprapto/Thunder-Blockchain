import type { CSSProperties } from 'react'

/** A colour pair taken from the address, so accounts are told apart at a glance. */
export function avatarStyle(address: string): CSSProperties {
  const hex = address.replace(/^0x/, '')
  const a = parseInt(hex.slice(0, 4) || '0', 16) % 360
  const b = (a + 40 + (parseInt(hex.slice(4, 6) || '0', 16) % 80)) % 360
  return { background: `linear-gradient(135deg, hsl(${a} 75% 62%), hsl(${b} 70% 48%))` }
}

export const shortAddress = (address: string, head = 6, tail = 4) =>
  address.length > head + tail + 3 ? `${address.slice(0, head)}…${address.slice(-tail)}` : address
