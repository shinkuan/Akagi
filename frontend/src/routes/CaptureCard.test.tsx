import { useState } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'

import { CaptureCard } from './Settings'
import type { AppConfig, PlatformKind } from '@/types'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))
vi.mock('@/lib/tauri', () => ({ invoke: vi.fn(async () => []), HAS_TAURI: false }))
vi.mock('@/components/PhoneLinkDialog', () => ({
  PhoneLinkDialog: (p: { platform: string; port: number }) => <p>{`${p.platform} ${p.port}`}</p>,
}))
// The real one needs layout that jsdom does not have.
vi.mock('@/components/ui/select', () => ({
  Select: (p: { value: string; onValueChange: (v: string) => void; children: React.ReactNode }) => (
    <select value={p.value} onChange={(e) => p.onValueChange(e.target.value)}>
      {p.children}
    </select>
  ),
  SelectTrigger: () => null,
  SelectValue: () => null,
  SelectContent: (p: { children: React.ReactNode }) => p.children,
  SelectItem: (p: { value: string; children: React.ReactNode }) => (
    <option value={p.value}>{p.children}</option>
  ),
}))

const HTTP = { record_all: true, bodies: false, max_body_bytes: 1, static_assets: true }

let draft: AppConfig

function Card({ dirty = false }: { dirty?: boolean }) {
  const [value, setValue] = useState(draft)
  const change = (next: AppConfig) => {
    draft = next
    setValue(next)
  }
  return <CaptureCard draft={value} setDraft={change} dirty={dirty} />
}

const use = (kind: PlatformKind, mode: 'mitm' | 'chromium' = 'mitm') => {
  draft = {
    platform: { kind },
    proxy: {
      enabled: true,
      addr: '127.0.0.1:23410',
      ca_dir: './ca',
      block_telemetry: true,
      phone: { enabled: true, port: 5000 },
    },
    capture: {
      mode,
      chromium: {
        executable: '',
        user_data_dir: '',
        start_url: '',
        cft_channel: 'stable',
        force_cft: false,
        extra_args: [],
        block_telemetry: true,
      },
      http: HTTP,
    },
  } as unknown as AppConfig
}
const port = () => screen.getByDisplayValue('5000')

describe('CaptureCard', () => {
  beforeEach(() => use('Majsoul'))
  afterEach(cleanup)

  it('keeps the HTTP settings when the mode or a browser setting changes', () => {
    use('Majsoul', 'chromium')
    render(<Card />)
    fireEvent.change(screen.getByPlaceholderText('/usr/bin/google-chrome'), {
      target: { value: '/opt/chrome' },
    })
    expect(draft.capture.chromium.executable).toBe('/opt/chrome')
    expect(draft.capture.http).toEqual(HTTP)
    fireEvent.change(screen.getAllByRole('combobox')[0], { target: { value: 'mitm' } })
    expect(draft.capture.mode).toBe('mitm')
    expect(draft.capture.http).toEqual(HTTP)
  })

  it('offers the phone link for every game, in MITM mode', () => {
    for (const kind of ['Majsoul', 'RiichiCity', 'Tenhou', 'HoloMahjong'] as const) {
      use(kind)
      render(<Card />)
      expect(screen.queryByText('settings.phone.enabled'), kind).not.toBeNull()
      expect(screen.queryByText('settings.phone.needs_mitm')).toBeNull()
      cleanup()
    }
    use('Majsoul', 'chromium')
    render(<Card />)
    expect(screen.queryByText('settings.phone.enabled')).toBeNull()
    screen.getByText('settings.phone.needs_mitm')
  })

  it('sets a phone up only with saved settings', () => {
    const { rerender } = render(<Card dirty />)
    const button = () => screen.getByText<HTMLButtonElement>('settings.phone.set_up')
    expect(button().disabled).toBe(true)
    screen.getByText('settings.phone.save_first')
    rerender(<Card />)
    fireEvent.click(button())
    screen.getByText('Majsoul 5000')
  })

  it('only takes a port that can be used', () => {
    render(<Card />)
    const input = port()
    fireEvent.change(input, { target: { value: '70000' } })
    expect(draft.proxy.phone.port).toBe(65535)
    fireEvent.change(input, { target: { value: '' } })
    fireEvent.blur(input)
    expect(draft.proxy.phone.port).toBe(23411)
  })
})
