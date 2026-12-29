const DECIMALS = 9
const UNIT = 10n ** BigInt(DECIMALS)
const U64_MAX = 2n ** 64n - 1n

/** Parse a THDR amount such as "1.25" into nano-THDR without using floats. */
export function parseAmount(text: string): bigint {
  const match = /^(\d+)(?:\.(\d+))?$/.exec(text.trim())
  if (!match) throw new Error('Enter a valid amount')
  const fraction = match[2] ?? ''
  if (fraction.length > DECIMALS) throw new Error(`THDR has at most ${DECIMALS} decimal places`)
  const nano = BigInt(match[1]) * UNIT + BigInt(fraction.padEnd(DECIMALS, '0'))
  if (nano <= 0n) throw new Error('Amount must be greater than zero')
  if (nano > U64_MAX) throw new Error('Amount is too large')
  return nano
}

/** Format nano-THDR, truncating (never rounding up) to `maxDecimals`. */
export function formatAmount(nano: bigint, maxDecimals = DECIMALS): string {
  const whole = (nano / UNIT).toLocaleString('en-US')
  const fraction = (nano % UNIT).toString().padStart(DECIMALS, '0').slice(0, maxDecimals).replace(/0+$/, '')
  return fraction ? `${whole}.${fraction}` : whole
}
