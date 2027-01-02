import { useState } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'

import { CaptureCard } from './Settings'
import type { AppConfig, PlatformKind } from '@/types'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))
vi.mock('@/lib/tauri', () => ({ invoke: vi.fn(async () => []), HAS_TAURI: false }))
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

function Card() {
  const [value, setValue] = useState(draft)
  const change = (next: AppConfig) => {
    draft = next
    setValue(next)
  }
  return <CaptureCard draft={value} setDraft={change} />
}

const use = (kind: PlatformKind, mode: 'mitm' | 'chromium' = 'mitm') => {
  draft = {
    platform: { kind },
    proxy: {
      enabled: true,
      addr: '127.0.0.1:23410',
      ca_dir: './ca',
      block_telemetry: true,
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

describe('CaptureCard', () => {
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
})
