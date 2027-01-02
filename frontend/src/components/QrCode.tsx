import { QRCodeSVG } from 'qrcode.react'

/** Always on white, as cameras may not read it in the dark themes' colours. */
export function QrCode({ value, title }: { value: string; title: string }) {
  return (
    <div className="size-40 shrink-0 overflow-hidden rounded-md bg-white">
      <QRCodeSVG value={value} title={title} className="size-full" marginSize={4} />
    </div>
  )
}
