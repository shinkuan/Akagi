import { act } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'

import { PhoneLinkDialog } from './PhoneLinkDialog'
import { invoke } from '@/lib/tauri'
import type { PhoneLinkInfo, PlatformKind } from '@/types'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, values?: { error?: string; game?: string }) =>
      [key, values?.error ?? values?.game].filter(Boolean).join(' '),
  }),
}))
vi.mock('@/lib/tauri', () => ({ invoke: vi.fn(), HAS_TAURI: false }))
vi.mock('qrcode.react', () => ({
  QRCodeSVG: ({ value, title }: { value: string; title: string }) => <img alt={title} src={value} />,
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

/** What the backend answers; the configuration names the address and the key. */
let backend: PhoneLinkInfo & { key: number }

function answer(cmd: string, args?: Record<string, unknown>): unknown {
  if (cmd === 'phone_link_reset_keys') {
    backend.key += 1
    return
  }
  if (cmd !== 'phone_link_info') throw new Error(`unknown command ${cmd}`)
  const { key, ...info } = backend
  const ip = args?.ip ?? info.addresses[0]?.ip
  return { ...info, phone_config: info.error ? null : `${ip} key ${key}` }
}

const qr = () => screen.queryByAltText('settings.phone.config_qr')?.getAttribute('src')
/** Holds back the answers to `cmd`, worked out when it was called, until `release`. */
function hold(cmd: string) {
  let release = () => {}
  const gate = new Promise<void>((done) => (release = done))
  const before = vi.mocked(invoke).getMockImplementation()!
  vi.mocked(invoke).mockImplementation(async (c, args) => {
    const result = before(c, args)
    if (c === cmd) await gate
    return result as never
  })
  return () => release()
}
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms))
const onClose = vi.fn()
const open = async (platform: PlatformKind = 'Majsoul') => {
  render(<PhoneLinkDialog platform={platform} port={23411} onClose={onClose} />)
  await pass(0)
}
const reset = () => {
  fireEvent.click(screen.getByText('settings.phone.reset'))
  fireEvent.click(screen.getByText('settings.phone.reset'))
}

describe('PhoneLinkDialog', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    onClose.mockClear()
    vi.mocked(invoke).mockImplementation(async (cmd, args) => answer(cmd, args) as never)
    backend = {
      key: 1,
      phone_config: null,
      error: null,
      certificate_url: 'http://10.66.66.1/',
      addresses: [
        { ip: '192.168.1.5', interface: 'wifi' },
        { ip: '172.17.0.1', interface: 'docker0' },
      ],
      running: true,
      start_error: null,
      last_seen_secs: null,
      dns_problem: null,
    }
  })
  afterEach(() => {
    cleanup()
    vi.useRealTimers()
  })

  it('shows one code at a time, first the one with the likeliest address', async () => {
    await open()
    expect(screen.getAllByRole('img')).toHaveLength(1)
    expect(qr()).toBe('192.168.1.5 key 1')
    fireEvent.mouseDown(screen.getByText('settings.phone.certificate_title'))
    const code = screen.getByRole('img')
    expect(code.getAttribute('src')).toBe('http://10.66.66.1/')
  })

  it('goes on to the certificate once the phone is connected', async () => {
    await open()
    const shown = (key: string) => screen.queryByText(`settings.phone.${key}`) !== null
    await pass(4000)
    expect(qr()).toBeDefined()
    expect(shown('play')).toBe(false)
    expect(shown('play_off')).toBe(false)

    // Too long ago.
    backend.last_seen_secs = 61
    await pass(2000)
    expect(qr()).toBeDefined()

    backend.last_seen_secs = 0
    await pass(2000)
    expect(screen.getByRole('img').getAttribute('src')).toBe('http://10.66.66.1/')
    expect(shown('certificate_trust_ios')).toBe(true)
    expect(shown('play')).toBe(true)
    expect(shown('play_off')).toBe(true)

    // The user may go back while the phone stays connected.
    fireEvent.mouseDown(screen.getByText('settings.phone.connect_title'))
    await pass(4000)
    expect(qr()).toBeDefined()

    backend.last_seen_secs = 61
    await pass(2000)
    expect(qr()).toBeDefined()
    backend.last_seen_secs = 0
    await pass(2000)
    expect(qr()).toBeUndefined()
  })

  it('has its own steps for Android, where only a browser can be read', async () => {
    const steps = () => screen.getAllByRole('listitem').map((li) => li.textContent)
    const certificate = () => fireEvent.mouseDown(screen.getByText('settings.phone.certificate_title'))
    await open()
    fireEvent.mouseDown(screen.getByText('Android'))
    expect(steps()).toEqual([
      'settings.phone.connect_install_android',
      'settings.phone.connect_scan_android',
      'settings.phone.connect_on',
    ])
    certificate()
    expect(steps()).toEqual([
      'settings.phone.certificate_download_android',
      'settings.phone.certificate_install_android',
    ])
    screen.getByText('settings.phone.play_android_web platform.majsoul')
    expect(screen.queryByText(/play_android_app/)).toBeNull()
    expect(screen.queryByText('settings.phone.play')).toBeNull()
    cleanup()

    await open('RiichiCity')
    expect(screen.queryByText(/play_android_app/)).toBeNull()
    fireEvent.mouseDown(screen.getByText('Android'))
    // Before the user sets anything up.
    screen.getByText('settings.phone.play_android_app platform.riichi_city')
    certificate()
    screen.getByText('settings.phone.play_android_app platform.riichi_city')
    expect(screen.queryByText('settings.phone.play')).toBeNull()
  })

  it('leaves out the certificate for a game that is not encrypted', async () => {
    await open('HoloMahjong')
    fireEvent.mouseDown(screen.getByText('Android'))
    expect(screen.queryByText(/certificate|play_android/)).toBeNull()
    backend.last_seen_secs = 0
    await pass(2000)
    screen.getByText('settings.phone.play_now platform.holo_mahjong')
    screen.getByText('settings.phone.play_off')
    expect(screen.queryByRole('img')).toBeNull()
    expect(screen.queryByText(/certificate|play_android/)).toBeNull()
  })

  it('puts the chosen address into the code until this PC loses it', async () => {
    await open()
    fireEvent.change(screen.getByRole('combobox'), { target: { value: '172.17.0.1' } })
    await pass(0)
    expect(qr()).toBe('172.17.0.1 key 1')
    await pass(4000)
    expect(qr()).toBe('172.17.0.1 key 1')

    backend.addresses = [{ ip: '192.168.1.6', interface: 'wifi' }]
    await pass(2000)
    expect(qr()).toBe('192.168.1.6 key 1')
  })

  it('shows no code while it does not match the chosen address', async () => {
    await open()
    const release = hold('phone_link_info')
    fireEvent.change(screen.getByRole('combobox'), { target: { value: '172.17.0.1' } })
    await pass(0)
    expect(qr()).toBeUndefined()
    release()
    await pass(0)
    expect(qr()).toBe('172.17.0.1 key 1')
  })

  it('shows no code when the backend does not answer', async () => {
    await open()
    vi.mocked(invoke).mockRejectedValue('no answer')
    await pass(2000)
    expect(qr()).toBeUndefined()
    screen.getByText('no answer')
  })

  it('waits for an answer before it asks again', async () => {
    hold('phone_link_info')
    await open()
    vi.mocked(invoke).mockClear()
    await pass(10_000)
    expect(invoke).not.toHaveBeenCalled()
  })

  it('follows the state of the connection', async () => {
    await open()
    const status = () => screen.getByRole('status').textContent
    expect(status()).toBe('settings.phone.status_waiting')
    backend.last_seen_secs = 3
    await pass(2000)
    expect(status()).toBe('settings.phone.status_connected')
    backend.last_seen_secs = 61
    await pass(2000)
    expect(status()).toBe('settings.phone.status_waiting')
    backend.dns_problem = 'fake_addresses'
    await pass(2000)
    expect(status()).toBe('settings.phone.status_waitingsettings.phone.dns_fake_addresses')
  })

  it('gives the link time to start before it says that it is not running', async () => {
    backend.running = false
    await open()
    const status = () => screen.getByRole('status').textContent
    await pass(2000)
    expect(status()).toBe('settings.phone.status_starting')
    await pass(2000)
    expect(status()).toBe('settings.phone.status_stopped')
    backend.running = true
    await pass(2000)
    expect(status()).toBe('settings.phone.status_waiting')
  })

  it('says at once why the link did not start', async () => {
    backend.running = false
    backend.start_error = 'the port is taken'
    await open()
    const status = () => screen.getByRole('status').textContent
    expect(status()).toBe('settings.phone.status_stoppedthe port is taken')
    // The same reason keeps the code from being made, and is shown once.
    backend.error = backend.start_error
    await pass(2000)
    expect(status()).toBe('settings.phone.status_stopped')
    screen.getByText('the port is taken')
  })

  it('shows why there is no code, and recovers', async () => {
    backend.error = 'the keys are damaged'
    await open()
    expect(qr()).toBeUndefined()
    screen.getByText('the keys are damaged')
    backend.error = null
    await pass(2000)
    expect(qr()).toBe('192.168.1.5 key 1')
    expect(screen.queryByText('the keys are damaged')).toBeNull()
  })

  it('makes a new code only after confirmation, and hides the old one meanwhile', async () => {
    await open()
    fireEvent.click(screen.getByText('settings.phone.reset'))
    expect(invoke).not.toHaveBeenCalledWith('phone_link_reset_keys')

    const finish = hold('phone_link_reset_keys')
    fireEvent.click(screen.getByText('settings.phone.reset'))
    await pass(4000)
    expect(qr()).toBeUndefined()
    finish()
    await pass(0)
    expect(qr()).toBe('192.168.1.5 key 2')
  })

  it('never shows the old code again after a reset', async () => {
    await open()
    const answerOld = hold('phone_link_info')
    await pass(2000)
    const finish = hold('phone_link_reset_keys')
    reset()
    answerOld()
    await pass(0)
    const answerNew = hold('phone_link_info')
    finish()
    await pass(0)
    expect(qr()).toBeUndefined()
    answerNew()
    await pass(0)
    expect(qr()).toBe('192.168.1.5 key 2')
  })

  it('goes back to the first step after a reset, until the phone is connected again', async () => {
    backend.last_seen_secs = 3
    await open()
    expect(qr()).toBeUndefined()
    reset()
    backend.last_seen_secs = null
    await pass(0)
    expect(qr()).toBe('192.168.1.5 key 2')
    backend.last_seen_secs = 0
    await pass(2000)
    expect(qr()).toBeUndefined()
  })

  it('keeps saying that a reset failed', async () => {
    await open()
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'phone_link_reset_keys') throw 'the disk is full'
      return answer(cmd, args) as never
    })
    reset()
    await pass(4000)
    const message = 'settings.phone.reset_failed the disk is full'
    screen.getByText(message)
    expect(qr()).toBe('192.168.1.5 key 1')
    fireEvent.click(screen.getByText('common.cancel'))
    expect(screen.queryByText(message)).toBeNull()
  })

  it('closes', async () => {
    await open()
    fireEvent.click(screen.getByText('common.close'))
    expect(onClose).toHaveBeenCalledOnce()
  })

  it('stops asking once closed', async () => {
    await open()
    cleanup()
    vi.mocked(invoke).mockClear()
    await pass(10_000)
    expect(invoke).not.toHaveBeenCalled()
  })
})
