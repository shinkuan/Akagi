import { create } from 'zustand'
import i18n from 'i18next'
import { invoke } from '@/lib/tauri'
import { openExternal } from '@/lib/external'
import {
  announcePlanDefault,
  persistApiConfig,
  resetStoredModels,
  withPlanDefaultModels,
} from '@/lib/nativeApi'
import { toast } from '@/components/ui/sonner'
import { useConfigStore } from '@/stores/configStore'
import { useKeyRevisionStore } from '@/stores/keyRevisionStore'
import type { Product } from '@/lib/products'
import type {
  CreatedCheckout,
  CreatedOrder,
  CreatedSubscription,
  KeyStatus,
  OrderResult,
  RedeemResponse,
  SubscriptionResult,
} from '@/types'

// Drives the self-serve key purchase handshake (see the inference server's API documentation):
// create → open the provider's checkout page in the browser → poll *-result
// every few seconds → the key. Two providers share this machine: PayPal
// (order/subscription endpoints) and Creem (one checkout endpoint + one poll
// whose payload matches the order poll for both product kinds).
//
// How the key arrives depends on the purchase:
//  - subscription           → the poll carries it directly (Creem marks the
//                             recurring kind with `days: 0`).
//  - one-time, new key      → `create-order` is sent `redeem: true`, so the
//                             SERVER redeems the prepaid code and the poll
//                             carries the key. The buyer's backup email then
//                             holds the key too, not a one-time code the app
//                             already spent (which reads like a credential and
//                             is not one).
//  - one-time, renewal      → `redeem: false`, because stacking time onto an
//                             existing key needs the raw code: only
//                             `/v3/redeem` accepts a `renew_key` target. This
//                             is the one path that still redeems client-side.
//
// This lives in a store (not dialog state) so a purchase survives the dialog
// — or the whole Settings page — unmounting while the buyer is off approving
// in their browser. The claim_secret exists only here, in memory: if the app
// exits mid-purchase the code/key is recovered from the buyer's email (the
// server's durable backstop), and the UI says so.
//
// A paid key must never be lost. When the key arrives, it is delivered to the
// mounted purchase dialog (which routes it through the same onNewKey path as
// the redeem dialog); if no dialog is mounted at that moment it is persisted
// straight into `bot.api.key` on disk as a fallback. Either way the API is
// switched on (`enabled: true`) — buying a key implies wanting to use it.

const POLL_MS = 3000
/** Transient-error backoff cap. 404 (wrong claim) is terminal, never retried. */
const POLL_BACKOFF_MAX_MS = 30_000
/** Client-side cap ≈ the server's 1h retrieval window, plus slack. */
const POLL_DEADLINE_MS = 65 * 60_000

/**
 * Which payment provider carries the purchase. PayPal splits by product kind
 * (`create-order` / `create-subscription`, each with its own poll); Creem is
 * one `create-checkout` + one `/creem/result` poll for both kinds, and that
 * poll's payload matches the PayPal order poll (`OrderResult`) — so the Creem
 * path routes everything, subscriptions included, through the order handler.
 */
export type PaymentProvider = 'paypal' | 'creem'

export type PurchasePhase =
  | 'idle'
  | 'creating' // create-order / create-subscription / create-checkout in flight
  | 'approving' // buyer is on the provider's checkout page; polling *-result
  | 'redeeming' // client-side redeem in flight: code arrived, /v3/redeem running
  | 'redeem_failed' // /v3/redeem failed — code is safe and shown for retry
  | 'done' // key minted / key extended
  | 'delivered' // retrieval window passed — code/key was emailed
  | 'failed' // terminal: refunded / cancelled / timeout / request error

type StartOpts = {
  baseUrl: string
  /** Proxy URL for the inference server ('' = direct). */
  proxy: string
  product: Product
  provider: PaymentProvider
  /** One-time purchases: stack the bought time onto this existing key. */
  renewKey?: string
  /** `renewKey`'s plan before the purchase; null when unknown (expired or unverified). */
  fromPlan?: string | null
}

type PurchaseStore = {
  phase: PurchasePhase
  product: Product | null
  provider: PaymentProvider
  baseUrl: string
  proxy: string
  approveUrl: string | null
  /** One-time: the prepaid redeem code once `ready` (also emailed). */
  code: string | null
  /** The final API key (minted or subscription). Shown once, then saved. */
  key: string | null
  /** Set when a renewal stacked time onto an existing key instead. */
  extendedLast4: string | null
  plan: string | null
  /** New expiry (one-time) or next billing date (subscription). */
  until: string | null
  /** Machine-readable failure: a server status (`refunded`, `cancelled`, …)
   *  or `create` / `renew_refused` / `claim` / `timeout` / `redeem` for
   *  client-side stops. */
  failCode: string | null
  /** Raw error detail to show under the failure message. */
  error: string | null
  /** True when the key was auto-saved to config because no dialog was open. */
  persistedFallback: boolean
  /** True once a mounted dialog has routed the key into its editor. */
  deliveredToUi: boolean
  renewKey: string | null
  fromPlan: string | null

  start: (opts: StartOpts) => void
  /** From `redeem_failed`: retry `/v3/redeem`, optionally dropping the
   *  renew target to mint a fresh key (a failed redeem consumes nothing). */
  retryRedeem: (renew: boolean) => void
  reopenApproveUrl: () => void
  /** Stop polling and clear the purchase. Only offered by the UI while
   *  approving (nothing paid yet) or from a terminal phase. */
  dismiss: () => void
  /** From `renew_refused`: start the same purchase again as a new key. */
  buyAsNewKey: () => void
  /** The mounted dialog's onNewKey sink; null when no dialog is open. */
  setClaimSink: (cb: ((key: string) => void) | null) => void
  /** The mounted dialog's onUpgraded sink; null when no dialog is open. */
  setUpgradeSink: (cb: ((key: string) => void) | null) => void
  markDeliveredToUi: () => void
}

/**
 * Whether a failed create call is the server refusing the `renew_key` (the
 * redeem's 400) rather than the product or the request.
 */
export function isRenewRefusal(msg: string): boolean {
  return msg.includes('HTTP 400') && !/unknown product|bad request/i.test(msg)
}

let pollTimer: ReturnType<typeof setTimeout> | null = null
let pollDelay = POLL_MS
let startedAt = 0
/** Guards stale async work after dismiss()/start() resets the machine. */
let generation = 0
let claimSink: ((key: string) => void) | null = null
let upgradeSink: ((key: string) => void) | null = null

function clearTimer() {
  if (pollTimer !== null) {
    clearTimeout(pollTimer)
    pollTimer = null
  }
}

const initial = {
  phase: 'idle' as PurchasePhase,
  product: null,
  // Creem is the app's primary provider; the dialog only reaches PayPal via
  // an explicit opt-in click. (Pre-start this value is cosmetic — `start()`
  // always stamps the caller's choice.)
  provider: 'creem' as PaymentProvider,
  baseUrl: '',
  proxy: '',
  approveUrl: null,
  code: null,
  key: null,
  extendedLast4: null,
  plan: null,
  until: null,
  failCode: null,
  error: null,
  persistedFallback: false,
  deliveredToUi: false,
  renewKey: null,
  fromPlan: null,
}

export const usePurchaseStore = create<PurchaseStore>((set, get) => {
  const fail = (failCode: string, error: string | null) => {
    clearTimer()
    set({ phase: 'failed', failCode, error })
  }

  /** A key exists now — hand it to the open dialog, or save it directly. */
  const deliverKey = (key: string, plan: string | null, until: string | null) => {
    clearTimer()
    set({ phase: 'done', key, plan, until })
    // Toast from the store, not the dialog: it fires exactly once per
    // purchase, even when the buyer closed the dialog during checkout.
    toast.success(i18n.t('bots.api.buy_ok'))
    if (claimSink) {
      claimSink(key)
      set({ deliveredToUi: true })
    } else {
      const cfg = useConfigStore.getState().config
      if (cfg) {
        // `enabled: true` matches the dialog path (adoptNewKey): a bought key
        // should start serving inference without a manual toggle.
        // A new key also leaves the models to its plan's defaults.
        const enabled = { ...cfg.bot.api, key, enabled: true }
        const next = withPlanDefaultModels(enabled) ?? enabled
        void persistApiConfig(next).then(
          () => {
            set({ persistedFallback: true })
            if (next !== enabled) announcePlanDefault()
          },
          () => {
            /* key stays visible in the store; email is the backstop */
          },
        )
      }
    }
  }

  const redeemCode = async (gen: number) => {
    const s = get()
    const code = s.code
    if (!code) return
    set({ phase: 'redeeming', error: null })
    try {
      // No `email`: the server already emails the purchase to the PayPal
      // payer's address, so there is no separate account email to link here.
      const resp = await invoke<RedeemResponse>('native_api_redeem', {
        baseUrl: s.baseUrl,
        proxy: s.proxy,
        code,
        renewKey: s.renewKey ?? undefined,
      })
      if (gen !== generation) return
      if (resp.key) {
        deliverKey(resp.key, resp.plan || s.plan, resp.expires_at || null)
      } else {
        // Time stacked onto the existing key — nothing new to save.
        clearTimer()
        const plan = resp.plan || s.plan
        set({
          phase: 'done',
          extendedLast4: resp.key_last4 || null,
          plan,
          until: resp.expires_at || null,
        })
        toast.success(i18n.t('bots.api.buy_ok'))
        useKeyRevisionStore.getState().bump()
        // A known plan change leaves the models to the new plan's defaults;
        // with the previous plan unknown (expired key), they stay.
        if (s.renewKey && s.fromPlan !== null && s.fromPlan !== plan) {
          if (upgradeSink) upgradeSink(s.renewKey)
          else void resetStoredModels(s.renewKey).catch(() => {})
        }
      }
    } catch (e) {
      if (gen !== generation) return
      // The code was NOT consumed (redeem errors never burn a code) and is
      // still shown in the dialog + emailed; the user can retry from here.
      set({ phase: 'redeem_failed', error: String(e) })
    }
  }

  /** `redeem: true` orders resolve server-side, so the poll has no expiry to
   *  report (unlike `/v3/redeem`, which returns `expires_at`). Ask the server
   *  for it after the fact. Strictly cosmetic: the key is already delivered
   *  and saved by the time this runs, so a failure costs only the date line. */
  const fillExpiry = async (gen: number, key: string) => {
    try {
      const st = await invoke<KeyStatus>('native_api_key_status', {
        baseUrl: get().baseUrl,
        proxy: get().proxy,
        key,
      })
      if (gen !== generation) return
      if (st.expires_at) set({ until: st.expires_at })
    } catch {
      /* the key is in hand; the "valid until" line is optional */
    }
  }

  const handleOrderResult = (gen: number, r: OrderResult) => {
    switch (r.status) {
      case 'pending':
        return schedulePoll(gen)
      case 'ready': {
        set({ plan: r.plan ?? get().plan })
        // A key means the server already redeemed the code (`redeem: true`).
        // Take it and stop: that code is spent, and handing it to /v3/redeem
        // would fail as already-used. Checked before `code` so a server that
        // ever returned both can't make us burn a key we already hold.
        if (r.key) {
          const key = r.key
          deliverKey(key, r.plan ?? get().plan, null)
          void fillExpiry(gen, key)
          return
        }
        // Otherwise the classic flow: a renewal (we asked for the code so we
        // can aim /v3/redeem at `renewKey`), or an older server that ignored
        // the `redeem` flag — both redeem client-side from here.
        if (r.code) {
          set({ code: r.code })
          return void redeemCode(gen)
        }
        return fail('claim', 'server returned ready without a key or code')
      }
      case 'delivered':
        clearTimer()
        return set({ phase: 'delivered' })
      default:
        // refunded — or an unknown future status; both stop the purchase.
        return fail(r.status, null)
    }
  }

  const handleSubscriptionResult = (gen: number, r: SubscriptionResult) => {
    switch (r.status) {
      case 'pending':
        return schedulePoll(gen)
      case 'ready':
        if (!r.key) return fail('claim', 'server returned ready without a key')
        return deliverKey(r.key, r.plan ?? null, r.next_billing ?? null)
      case 'delivered':
        clearTimer()
        return set({ phase: 'delivered' })
      default:
        // cancelled / expired / suspended — or an unknown future status.
        return fail(r.status, null)
    }
  }

  const poll = async (
    gen: number,
    ids: { orderId?: string; subscriptionId?: string; checkoutId?: string; claim: string },
  ) => {
    if (gen !== generation || get().phase !== 'approving') return
    if (Date.now() - startedAt > POLL_DEADLINE_MS) {
      // Not paid within the retrieval window. If the buyer DID pay at the
      // last minute, the code/key still reaches them by email.
      return fail('timeout', null)
    }
    try {
      if (ids.checkoutId) {
        // Creem: one poll for both product kinds, shaped like the order poll —
        // a subscription simply arrives as `key` (+ `days: 0`), which the
        // order handler already delivers key-first.
        const r = await invoke<OrderResult>('native_api_checkout_result', {
          baseUrl: get().baseUrl,
          proxy: get().proxy,
          checkoutId: ids.checkoutId,
          claim: ids.claim,
        })
        if (gen !== generation) return
        pollDelay = POLL_MS
        handleOrderResult(gen, r)
      } else if (ids.orderId) {
        const r = await invoke<OrderResult>('native_api_order_result', {
          baseUrl: get().baseUrl,
          proxy: get().proxy,
          orderId: ids.orderId,
          claim: ids.claim,
        })
        if (gen !== generation) return
        pollDelay = POLL_MS
        handleOrderResult(gen, r)
      } else {
        const r = await invoke<SubscriptionResult>('native_api_subscription_result', {
          baseUrl: get().baseUrl,
          proxy: get().proxy,
          subscriptionId: ids.subscriptionId,
          claim: ids.claim,
        })
        if (gen !== generation) return
        pollDelay = POLL_MS
        handleSubscriptionResult(gen, r)
      }
    } catch (e) {
      if (gen !== generation) return
      const msg = String(e)
      // Wrong/expired claim is 404 and counts toward the server's per-IP
      // failure guard — retrying with the same claim would only trip it.
      if (msg.includes('HTTP 404')) return fail('claim', msg)
      // Anything else (network blip, 429, 503) is transient: poll slower.
      pollDelay = Math.min(pollDelay * 2, POLL_BACKOFF_MAX_MS)
      schedulePoll(gen)
    }
  }

  let activeIds: {
    orderId?: string
    subscriptionId?: string
    checkoutId?: string
    claim: string
  } | null = null

  const schedulePoll = (gen: number) => {
    clearTimer()
    pollTimer = setTimeout(() => {
      pollTimer = null
      if (activeIds) void poll(gen, activeIds)
    }, pollDelay)
  }

  return {
    ...initial,

    start: (opts) => {
      const { phase } = get()
      if (phase === 'creating' || phase === 'approving' || phase === 'redeeming') return
      clearTimer()
      generation += 1
      const gen = generation
      pollDelay = POLL_MS
      startedAt = Date.now()
      activeIds = null
      const renewKey = opts.product.kind === 'onetime' ? (opts.renewKey?.trim() || null) : null
      set({
        ...initial,
        phase: 'creating',
        product: opts.product,
        provider: opts.provider,
        baseUrl: opts.baseUrl,
        proxy: opts.proxy,
        renewKey,
        fromPlan: renewKey !== null ? (opts.fromPlan ?? null) : null,
      })
      void (async () => {
        try {
          if (opts.provider === 'creem') {
            const o = await invoke<CreatedCheckout>('native_api_create_checkout', {
              baseUrl: opts.baseUrl,
              proxy: opts.proxy,
              product: opts.product.id,
              // Same rule as the PayPal order: server-side redeem unless the
              // code itself is needed to renew an existing key. Subscriptions
              // ignore the flag (they always deliver the key), so `false`
              // there is correct and simply omitted from the wire.
              redeem: opts.product.kind === 'onetime' && renewKey === null,
              renewKey: renewKey ?? undefined,
            })
            if (gen !== generation) return
            activeIds = { checkoutId: o.checkout_id, claim: o.claim_secret }
            set({ phase: 'approving', approveUrl: o.checkout_url })
            openExternal(o.checkout_url)
          } else if (opts.product.kind === 'onetime') {
            const o = await invoke<CreatedOrder>('native_api_create_order', {
              baseUrl: opts.baseUrl,
              proxy: opts.proxy,
              product: opts.product.id,
              // Let the server redeem, unless we need the code itself to aim
              // /v3/redeem at an existing key. Server-side redeem is what puts
              // the KEY in the buyer's backup email instead of a spent code.
              redeem: renewKey === null,
              // The server refuses a key that can't take the product here,
              // before any payment, with the redeem's own 400.
              renewKey: renewKey ?? undefined,
            })
            if (gen !== generation) return
            activeIds = { orderId: o.order_id, claim: o.claim_secret }
            set({ phase: 'approving', approveUrl: o.approve_url })
            openExternal(o.approve_url)
          } else {
            const o = await invoke<CreatedSubscription>('native_api_create_subscription', {
              baseUrl: opts.baseUrl,
              proxy: opts.proxy,
              product: opts.product.id,
            })
            if (gen !== generation) return
            activeIds = { subscriptionId: o.subscription_id, claim: o.claim_secret }
            set({ phase: 'approving', approveUrl: o.approve_url })
            openExternal(o.approve_url)
          }
          schedulePoll(gen)
        } catch (e) {
          if (gen !== generation) return
          const msg = String(e)
          fail(renewKey !== null && isRenewRefusal(msg) ? 'renew_refused' : 'create', msg)
        }
      })()
    },

    retryRedeem: (renew) => {
      if (get().phase !== 'redeem_failed') return
      if (!renew) set({ renewKey: null })
      void redeemCode(generation)
    },

    reopenApproveUrl: () => {
      const url = get().approveUrl
      if (url) openExternal(url)
    },

    buyAsNewKey: () => {
      const s = get()
      if (s.phase !== 'failed' || s.failCode !== 'renew_refused' || !s.product) return
      get().start({ baseUrl: s.baseUrl, proxy: s.proxy, product: s.product, provider: s.provider })
    },

    dismiss: () => {
      clearTimer()
      generation += 1
      activeIds = null
      set({ ...initial })
    },

    setClaimSink: (cb) => {
      claimSink = cb
    },

    setUpgradeSink: (cb) => {
      upgradeSink = cb
    },

    markDeliveredToUi: () => set({ deliveredToUi: true }),
  }
})
