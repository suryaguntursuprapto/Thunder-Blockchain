import qrcode from 'qrcode-generator'

/** A real, scannable QR code for `text`, drawn as SVG squares (no HTML injection). */
export default function QrCode({ text, size = 200 }: { text: string; size?: number }) {
  const qr = qrcode(0, 'M')
  qr.addData(text)
  qr.make()
  const count = qr.getModuleCount()
  const quiet = 4
  const cells: string[] = []
  for (let row = 0; row < count; row++) {
    for (let col = 0; col < count; col++) {
      if (qr.isDark(row, col)) cells.push(`M${col + quiet} ${row + quiet}h1v1h-1z`)
    }
  }
  const span = count + quiet * 2
  return (
    <svg width={size} height={size} viewBox={`0 0 ${span} ${span}`} role="img" aria-label={`QR code for ${text}`} shapeRendering="crispEdges">
      <rect width={span} height={span} fill="#fff" />
      <path d={cells.join('')} fill="#000" />
    </svg>
  )
}
