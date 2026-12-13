import { beforeEach, describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'

import { PurchaseDialog } from './PurchaseDialog'
import { keyErrorKind } from '@/hooks/useKeyStatus'
import { usePurchaseStore } from '@/stores/purchaseStore'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
    i18n: { language: 'en', changeLanguage: vi.fn() },
  }),
  initReactI18next: { type: '3rdParty', init: () => {} },
}))

const invoke = vi.fn()
vi.mock('@/lib/tauri', () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invoke(cmd, args),
  HAS_TAURI: false,
  listen: () => Promise.resolve(() => {}),
}))

/** Fake key of the shape the server issues. */
const KEY = 'a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6'

const start = vi.fn()

function open(currentKey = KEY, term = 'bots.api.buy_term_30d') {
  render(
    <PurchaseDialog
      baseUrl="https://mjapi.example.test"
      proxy=""
      currentKey={currentKey}
      onClose={() => {}}
      onNewKey={() => {}}
      onUpgraded={() => {}}
    />,
  )
  // Pro is listed first, so the first card of each term is the Pro one.
  fireEvent.click(screen.getAllByText(term)[0])
}

const buyButton = () => screen.getByText('bots.api.buy_submit').closest('button')!

describe('PurchaseDialog — asking before paying', () => {
  beforeEach(() => {
    invoke.mockReset()
    start.mockReset()
    usePurchaseStore.setState({ phase: 'idle', start })
  })

  it('asks for a live key and mints a new one when told to', async () => {
    invoke.mockResolvedValue({ plan: 'pro', expires_at: '2027-01-01 00:00:00' })
    open()
    await waitFor(() => expect(buyButton().disabled).toBe(false))

    fireEvent.click(buyButton())
    expect(screen.getByText('bots.api.buy_confirm_title')).toBeTruthy()
    expect(start).not.toHaveBeenCalled()

    fireEvent.click(screen.getByText('bots.api.buy_confirm_new'))
    expect(start).toHaveBeenCalledWith(expect.objectContaining({ renewKey: undefined }))
  })

  it('asks for an expired key and renews it when told to', async () => {
    invoke.mockRejectedValue('key status failed: HTTP 401 — expired key')
    open()
    await waitFor(() => expect(buyButton().disabled).toBe(false))

    fireEvent.click(buyButton())
    expect(screen.getByText('bots.api.buy_confirm_expired')).toBeTruthy()

    fireEvent.click(screen.getByText('bots.api.buy_confirm_renew'))
    expect(start).toHaveBeenCalledWith(expect.objectContaining({ renewKey: KEY, fromPlan: null }))
  })

  it('asks when the key check could not reach the server', async () => {
    invoke.mockRejectedValue('key status failed: error sending request')
    open()
    await waitFor(() => expect(buyButton().disabled).toBe(false))

    fireEvent.click(buyButton())
    expect(screen.getByText('bots.api.buy_confirm_unverified')).toBeTruthy()
  })

  it('does not ask when the live key cannot take this plan', async () => {
    invoke.mockResolvedValue({ plan: 'basic', expires_at: '2027-01-01 00:00:00' })
    open()
    await waitFor(() => expect(buyButton().disabled).toBe(false))

    fireEvent.click(buyButton())
    expect(screen.queryByText('bots.api.buy_confirm_title')).toBeNull()
    expect(start).toHaveBeenCalledWith(expect.objectContaining({ renewKey: undefined }))
  })

  it('does not ask for an unknown key', async () => {
    invoke.mockRejectedValue('key status failed: HTTP 401 — invalid key')
    open()
    await waitFor(() => expect(buyButton().disabled).toBe(false))

    fireEvent.click(buyButton())
    expect(screen.queryByText('bots.api.buy_confirm_title')).toBeNull()
    expect(start).toHaveBeenCalledWith(expect.objectContaining({ renewKey: undefined }))
  })

  it('does not ask again once the renew switch was touched', async () => {
    invoke.mockResolvedValue({ plan: 'pro', expires_at: '2027-01-01 00:00:00' })
    open()
    await waitFor(() => expect(buyButton().disabled).toBe(false))

    fireEvent.click(screen.getByRole('switch'))
    fireEvent.click(buyButton())
    expect(screen.queryByText('bots.api.buy_confirm_title')).toBeNull()
    expect(start).toHaveBeenCalledWith(expect.objectContaining({ renewKey: undefined }))
  })

  it('warns a Max key holder before buying Pro, one-time or subscription', async () => {
    invoke.mockResolvedValue({ plan: 'max', expires_at: '2027-01-01 00:00:00' })
    open(KEY, 'bots.api.buy_term_monthly')
    await waitFor(() => expect(buyButton().disabled).toBe(false))

    fireEvent.click(buyButton())
    expect(screen.getByText('bots.api.buy_downgrade_title')).toBeTruthy()
    fireEvent.click(screen.getByText('common.cancel'))
    expect(start).not.toHaveBeenCalled()

    fireEvent.click(screen.getAllByText('bots.api.buy_term_30d')[0])
    fireEvent.click(buyButton())
    fireEvent.click(screen.getByText('bots.api.buy_downgrade_confirm'))
    expect(start).toHaveBeenCalledWith(expect.objectContaining({ renewKey: undefined }))
    expect(screen.queryByText('bots.api.buy_confirm_title')).toBeNull()
  })

  it('holds the buy button until the key check answers', () => {
    invoke.mockReturnValue(new Promise(() => {}))
    open()
    expect(buyButton().disabled).toBe(true)
  })
})

describe('keyErrorKind', () => {
  it('tells expiry, a rejected key and an unreachable server apart', () => {
    expect(keyErrorKind('key status failed: HTTP 401 — expired key')).toBe('expired')
    expect(keyErrorKind('key status failed: HTTP 401 — invalid key')).toBe('rejected')
    expect(keyErrorKind('key status failed: HTTP 503 — expired key cache')).toBe('unreachable')
    expect(keyErrorKind('key status failed: HTTP 429 — too many requests')).toBe('unreachable')
    expect(keyErrorKind('key status failed: HTTP 407 — proxy auth required')).toBe('unreachable')
    expect(keyErrorKind('GET /v3/key: error sending request')).toBe('unreachable')
  })
})
