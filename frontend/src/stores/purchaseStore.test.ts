import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { usePurchaseStore } from './purchaseStore'
import { NATIVE_3P, NATIVE_4P } from '@/lib/nativeBots'
import { useConfigStore } from '@/stores/configStore'
import type { Product } from '@/lib/products'
import type { AppConfig } from '@/types'

const invoke = vi.fn()
vi.mock('@/lib/tauri', () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => invoke(cmd, args),
}))
vi.mock('@/lib/external', () => ({ openExternal: vi.fn() }))

const product: Product = {
  id: 'max-30',
  kind: 'onetime',
  plan: 'max',
  termKey: 'bots.api.buy_term_30d',
  price: 'US$20',
  priceSuffixKey: 'bots.api.buy_onetime',
}
const opts = { baseUrl: 'https://mjapi.example.test', proxy: '', product, provider: 'creem' as const }

describe('purchaseStore — models after a purchase', () => {
  const sink = vi.fn()

  /** Script the Creem flow: create, one ready poll, then the redeem (if any). */
  function scriptServer(ready: Record<string, unknown>, redeemedPlan = 'max') {
    invoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'native_api_create_checkout':
          return { checkout_id: 'ch_1', checkout_url: 'https://pay.example.test', claim_secret: 'S' }
        case 'native_api_checkout_result':
          return ready
        case 'native_api_redeem':
          return { key_last4: 'KEY1', plan: redeemedPlan, expires_at: '2027-01-01', extended: true }
        default:
          return undefined
      }
    })
  }

  beforeEach(() => {
    vi.useFakeTimers()
    invoke.mockReset()
    sink.mockReset()
    usePurchaseStore.getState().dismiss()
    usePurchaseStore.getState().setUpgradeSink(sink)
  })
  afterEach(() => {
    usePurchaseStore.getState().setUpgradeSink(null)
    usePurchaseStore.getState().dismiss()
    vi.useRealTimers()
  })

  const renew = async (fromPlan: string | null) => {
    scriptServer({ status: 'ready', code: 'CODE', plan: 'max', days: 30 })
    usePurchaseStore.getState().start({ ...opts, renewKey: 'KEY1', fromPlan })
    await vi.advanceTimersByTimeAsync(5000)
    expect(usePurchaseStore.getState().phase).toBe('done')
  }

  it('resets the models on a known plan change', async () => {
    await renew('pro')
    expect(sink).toHaveBeenCalledWith('KEY1')
  })

  it('leaves the models on a same-plan renewal or an unknown previous plan', async () => {
    await renew('max')
    await renew(null)
    expect(sink).not.toHaveBeenCalled()
  })

  it('saves a key bought with no dialog open with its models cleared', async () => {
    usePurchaseStore.getState().setUpgradeSink(null)
    useConfigStore.getState().setConfig({
      bot: {
        active_4p: NATIVE_4P,
        active_3p: NATIVE_3P,
        api: {
          enabled: false,
          base_url: opts.baseUrl,
          key: 'OLDKEY',
          model_4p: '4p-ot2',
          model_3p: '3p-ot',
          proxy_enabled: false,
          proxy: '',
          react_timeout_ms: 3000,
        },
      },
    } as unknown as AppConfig)
    scriptServer({ status: 'ready', key: 'NEWKEY', plan: 'max', days: 30 })

    usePurchaseStore.getState().start(opts)
    await vi.advanceTimersByTimeAsync(5000)

    const api = useConfigStore.getState().config?.bot.api
    expect(api?.key).toBe('NEWKEY')
    expect([api?.model_4p, api?.model_3p]).toEqual(['', ''])
  })
})
