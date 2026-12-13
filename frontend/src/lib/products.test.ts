import { describe, expect, it } from 'vitest'

import en from '@/i18n/resources/en.json'
import { PLANS, PRODUCTS, canStackOnto, isDowngrade, isUpgrade, planLabel } from './products'

function lookup(key: string): unknown {
  return key.split('.').reduce<unknown>((o, k) => (o as Record<string, unknown>)?.[k], en)
}

describe('products', () => {
  it('lists every product under a known plan with a unique id', () => {
    const ids = PRODUCTS.map((p) => p.id)
    expect(new Set(ids).size).toBe(ids.length)
    for (const p of PRODUCTS) expect(PLANS.map((x) => x.id)).toContain(p.plan)
  })

  it('points every product and plan at an existing string', () => {
    for (const p of PRODUCTS) {
      expect(lookup(p.termKey), p.termKey).toBeTypeOf('string')
      expect(lookup(p.priceSuffixKey), p.priceSuffixKey).toBeTypeOf('string')
    }
    for (const p of PLANS) if (p.infoKey) expect(lookup(p.infoKey), p.infoKey).toBeTypeOf('string')
  })
})

describe('canStackOnto', () => {
  it('allows the same plan and upgrades, never downgrades', () => {
    expect(canStackOnto('pro', 'pro')).toBe(true)
    expect(canStackOnto('max', 'max')).toBe(true)
    expect(canStackOnto('pro', 'max')).toBe(true)
    expect(canStackOnto('max', 'pro')).toBe(false)
  })

  it('treats a plan without a price as same-plan only', () => {
    expect(canStackOnto('basic', 'basic')).toBe(true)
    expect(canStackOnto('basic', 'pro')).toBe(false)
    expect(canStackOnto('basic', 'max')).toBe(false)
    expect(canStackOnto('', 'pro')).toBe(false)
  })
})

describe('isUpgrade', () => {
  it('is true only for a higher plan onto a priced key', () => {
    expect(isUpgrade('pro', 'max')).toBe(true)
    expect(isUpgrade('pro', 'pro')).toBe(false)
    expect(isUpgrade('max', 'pro')).toBe(false)
    expect(isUpgrade('basic', 'max')).toBe(false)
  })
})

describe('isDowngrade', () => {
  it('flags a lower sold plan, not unknown or equal ones', () => {
    expect(isDowngrade('max', 'pro')).toBe(true)
    expect(isDowngrade('pro', 'max')).toBe(false)
    expect(isDowngrade('pro', 'pro')).toBe(false)
    expect(isDowngrade('basic', 'pro')).toBe(false)
    expect(isDowngrade('max', 'basic')).toBe(false)
  })
})

describe('planLabel', () => {
  it('names known plans and passes unknown ones through', () => {
    expect(planLabel('pro')).toBe('Pro')
    expect(planLabel('max')).toBe('Max')
    expect(planLabel('basic')).toBe('basic')
    expect(planLabel('')).toBe('—')
  })
})
