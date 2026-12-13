// Purchasable API-key products. Per the inference server's API documentation,
// there is no list-products endpoint — product ids are operator-defined
// constants shipped with the app, and the prices here are DISPLAY-ONLY (the
// server owns the real amount and re-verifies what PayPal captured; only the
// id crosses the wire). Update this table when the operator's catalog changes.

export type PurchaseKind = 'onetime' | 'subscription'

export type Plan = {
  /** Matches `GET /v3/key`'s `plan` and `Product.plan`. */
  id: string
  /** Display name — a product name, not translated. */
  label: string
  /** i18n key for the info tooltip beside the plan heading. */
  infoKey?: string
}

/** Purchasable plans, lowest first. The dialog lists them in this order. */
export const PLANS: Plan[] = [
  { id: 'pro', label: 'Pro' },
  { id: 'max', label: 'Max', infoKey: 'bots.api.buy_max_info' },
]

export type Product = {
  /** Operator-defined id sent to `create-order` / `create-subscription`. */
  id: string
  kind: PurchaseKind
  /** Plan the product grants — matches `GET /v3/key`'s `plan`. */
  plan: string
  /** i18n key for the term (`30 days`, `monthly`, …); the plan is its heading. */
  termKey: string
  /** Display-only price tag, currency included, e.g. `US$10`. */
  price: string
  /** i18n key for the billing suffix (`per month`, `one-time`, …). */
  priceSuffixKey: string
}

export const PRODUCTS: Product[] = [
  {
    id: 'pro-30',
    kind: 'onetime',
    plan: 'pro',
    termKey: 'bots.api.buy_term_30d',
    price: 'US$10',
    priceSuffixKey: 'bots.api.buy_onetime',
  },
  {
    id: 'pro-90',
    kind: 'onetime',
    plan: 'pro',
    termKey: 'bots.api.buy_term_90d',
    price: 'US$27',
    priceSuffixKey: 'bots.api.buy_onetime',
  },
  {
    id: 'pro-monthly',
    kind: 'subscription',
    plan: 'pro',
    termKey: 'bots.api.buy_term_monthly',
    price: 'US$10',
    priceSuffixKey: 'bots.api.buy_per_month',
  },
  {
    id: 'pro-yearly',
    kind: 'subscription',
    plan: 'pro',
    termKey: 'bots.api.buy_term_yearly',
    price: 'US$100',
    priceSuffixKey: 'bots.api.buy_per_year',
  },
  {
    id: 'max-30',
    kind: 'onetime',
    plan: 'max',
    termKey: 'bots.api.buy_term_30d',
    price: 'US$20',
    priceSuffixKey: 'bots.api.buy_onetime',
  },
  {
    id: 'max-90',
    kind: 'onetime',
    plan: 'max',
    termKey: 'bots.api.buy_term_90d',
    price: 'US$54',
    priceSuffixKey: 'bots.api.buy_onetime',
  },
  {
    id: 'max-monthly',
    kind: 'subscription',
    plan: 'max',
    termKey: 'bots.api.buy_term_monthly',
    price: 'US$20',
    priceSuffixKey: 'bots.api.buy_per_month',
  },
  {
    id: 'max-yearly',
    kind: 'subscription',
    plan: 'max',
    termKey: 'bots.api.buy_term_yearly',
    price: 'US$200',
    priceSuffixKey: 'bots.api.buy_per_year',
  },
]

/**
 * Whether a one-time code of `productPlan` can be redeemed onto a key of
 * `keyPlan`. The server accepts the same plan, or a higher priced plan, which
 * upgrades the key. A plan outside `PLANS` has no price here, so the only
 * stack it gets is onto its own plan.
 */
export function canStackOnto(keyPlan: string, productPlan: string): boolean {
  if (keyPlan === productPlan) return true
  const from = PLANS.findIndex((p) => p.id === keyPlan)
  const to = PLANS.findIndex((p) => p.id === productPlan)
  return from !== -1 && to > from
}

/** Display name for a server plan id; an unknown id shows as-is. */
export function planLabel(id: string): string {
  return PLANS.find((p) => p.id === id)?.label ?? (id || '—')
}

/** Whether stacking `productPlan` onto a `keyPlan` key changes its plan. */
export function isUpgrade(keyPlan: string, productPlan: string): boolean {
  return keyPlan !== productPlan && canStackOnto(keyPlan, productPlan)
}

/** Whether `productPlan` is a lower plan than `keyPlan`; the server refuses that renewal. */
export function isDowngrade(keyPlan: string, productPlan: string): boolean {
  const from = PLANS.findIndex((p) => p.id === keyPlan)
  const to = PLANS.findIndex((p) => p.id === productPlan)
  return to !== -1 && to < from
}
