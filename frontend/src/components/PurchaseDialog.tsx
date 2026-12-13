import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  AlertTriangle,
  CheckCircle2,
  Copy,
  ExternalLink,
  Info,
  Mail,
  RefreshCw,
  XCircle,
} from 'lucide-react'
import { useKeyState } from '@/hooks/useKeyStatus'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { MjotMark } from '@/components/MjotBrand'
import {
  PLANS,
  PRODUCTS,
  canStackOnto,
  isDowngrade,
  isUpgrade,
  planLabel,
  type Product,
} from '@/lib/products'
import { copyText } from '@/lib/clipboard'
import { usePurchaseStore, type PaymentProvider } from '@/stores/purchaseStore'

/**
 * Self-serve key purchase (Creem by default, PayPal behind an explicit
 * switch). Mirrors the RedeemDialog contract: the minted key is handed to
 * `onNewKey`, which routes it into the key field and (on the Bots page)
 * persists it immediately. The purchase itself runs in `purchaseStore`, so
 * closing this dialog mid-checkout does NOT abort it — the buyer can finish
 * on the provider's checkout page and reopen the dialog (or just wait; a key
 * that arrives with the dialog closed is auto-saved to the config).
 */
export function PurchaseDialog({
  baseUrl,
  proxy,
  currentKey,
  onClose,
  onNewKey,
  onUpgraded,
}: {
  baseUrl: string
  /** Proxy URL for the inference server ('' = direct). */
  proxy: string
  currentKey: string
  onClose: () => void
  onNewKey: (key: string) => void
  /** A renewal changed `key`'s plan. */
  onUpgraded: (key: string) => void
}) {
  const { t } = useTranslation()
  const p = usePurchaseStore()
  const [productId, setProductId] = useState<string | null>(null)
  // Creem (card / Google Pay / Apple Pay / Alipay) is the primary provider;
  // PayPal stays available but only behind an explicit "pay with PayPal
  // instead" click, never as the default.
  const [provider, setProvider] = useState<PaymentProvider>('creem')
  /** The buyer's explicit renew choice; `null` = not touched, use the default. */
  const [renewChoice, setRenewChoice] = useState<boolean | null>(null)
  const [err, setErr] = useState<string | null>(null)

  const selected: Product | null = PRODUCTS.find((x) => x.id === productId) ?? null
  const busy = p.phase === 'creating' || p.phase === 'approving' || p.phase === 'redeeming'
  // Brand name for interpolated strings ("opens {{provider}}") — a proper
  // noun, so it is NOT translated; the picker labels are (they may carry a
  // descriptive suffix like the supported payment methods).
  const providerName = provider === 'paypal' ? 'PayPal' : 'Creem'

  // Is the saved key still alive? Besides liveness, the status carries the
  // plan, which decides whether stacking time onto the key is even legal
  // (same plan, or an upgrade to a higher plan).
  const {
    status: keyStatus,
    expired: keyExpired,
    unverified: keyUnverified,
    checking: keyChecking,
  } = useKeyState(baseUrl, proxy, currentKey)

  // A buyer who already holds a live key the product can stack onto almost
  // always wants MORE TIME on it (or the upgrade), not a second credential —
  // so renewal defaults ON for that case (with a visible reminder below the
  // switch). An explicit toggle by the buyer always wins over the default.
  // A lower plan would be refused only after payment, so it can't be chosen.
  const downgrade =
    keyStatus !== null && selected !== null && isDowngrade(keyStatus.plan, selected.plan)
  const renew =
    !downgrade &&
    (renewChoice ??
      (keyStatus !== null && selected !== null && canStackOnto(keyStatus.plan, selected.plan)))
  const canUpgrade =
    keyStatus !== null && selected !== null && isUpgrade(keyStatus.plan, selected.plan)
  const upgrade = renew && canUpgrade

  // The renew switch sits below the fold, so a buyer holding a live or
  // expired key (or one the check couldn't reach) who never touched it is
  // asked once more before paying.
  const [confirmOpen, setConfirmOpen] = useState(false)
  const askRenew =
    renewChoice === null &&
    selected?.kind === 'onetime' &&
    currentKey.trim() !== '' &&
    (keyStatus !== null ? canStackOnto(keyStatus.plan, selected.plan) : keyExpired || keyUnverified)
  // A live key on a higher plan than the product (one-time or subscription):
  // the purchase can't join that key and its new key replaces it in the key
  // field, so the buyer confirms first.
  const [downgradeOpen, setDowngradeOpen] = useState(false)
  /** Outcome of the warning's "copy current key" button; null = not pressed. */
  const [keyCopied, setKeyCopied] = useState<boolean | null>(null)
  // Until the key's check answers, the dialog can't tell whether to ask.
  const waitForKey = selected !== null && currentKey.trim() !== '' && keyChecking

  // While mounted, a freshly-minted key flows through the same path as a
  // redeemed one (key field + caller-side persist).
  useEffect(() => {
    p.setClaimSink(onNewKey)
    p.setUpgradeSink(onUpgraded)
    return () => {
      p.setClaimSink(null)
      p.setUpgradeSink(null)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [onNewKey, onUpgraded])

  // Claim a key that arrived while no dialog was open (it was auto-saved to
  // the config already; this syncs the visible key field too).
  useEffect(() => {
    if (p.phase === 'done' && p.key && !p.deliveredToUi) {
      usePurchaseStore.getState().markDeliveredToUi()
      onNewKey(p.key)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [p.phase, p.key, p.deliveredToUi])

  const buy = () => {
    if (!selected) return
    if (baseUrl.trim() === '') {
      setErr(t('bots.api.need_url'))
      return
    }
    if (downgrade) {
      setKeyCopied(null)
      setDowngradeOpen(true)
      return
    }
    if (askRenew) {
      setConfirmOpen(true)
      return
    }
    startPurchase(renew)
  }

  const startPurchase = (withRenew: boolean) => {
    if (!selected) return
    setErr(null)
    usePurchaseStore.getState().start({
      baseUrl,
      proxy,
      product: selected,
      provider,
      renewKey: withRenew && selected.kind === 'onetime' ? currentKey : undefined,
      fromPlan: withRenew ? (keyStatus?.plan ?? null) : null,
    })
  }

  const confirmRenew = (withRenew: boolean) => {
    setRenewChoice(withRenew)
    setConfirmOpen(false)
    startPurchase(withRenew)
  }

  const closeTerminal = () => {
    usePurchaseStore.getState().dismiss()
    onClose()
  }

  const failMessage = (failCode: string | null): string => {
    switch (failCode) {
      case 'create':
        return t('bots.api.buy_fail_create')
      case 'renew_refused':
        return t('bots.api.buy_fail_renew_refused')
      case 'claim':
        return t('bots.api.buy_fail_claim')
      case 'timeout':
        return t('bots.api.buy_fail_timeout')
      case 'refunded':
        return t('bots.api.buy_fail_refunded')
      case 'cancelled':
        return t('bots.api.buy_fail_cancelled')
      case 'expired':
        return t('bots.api.buy_fail_expired')
      case 'suspended':
        return t('bots.api.buy_fail_suspended')
      default:
        return t('bots.api.buy_fail_generic', { status: failCode ?? '?' })
    }
  }

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      {/* The body row scrolls so two plans of cards fit a short window. */}
      <DialogContent className="max-h-[85vh] grid-rows-[auto_minmax(0,1fr)_auto]">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2.5">
            {/* Decorative — the title text right beside it names MJOT. */}
            <MjotMark className="h-7 w-auto shrink-0" />
            {t('bots.api.buy_title')}
          </DialogTitle>
        </DialogHeader>

        {p.phase === 'idle' && (
          <div className="-mx-1 grid min-w-0 gap-4 overflow-y-auto px-1 py-2">
            <p className="text-sm text-muted-foreground">{t('bots.api.buy_desc')}</p>
            {PLANS.map((plan) => (
              <div key={plan.id} className="grid gap-2">
                <div className="flex items-center gap-1.5">
                  <span className="text-sm font-semibold">{plan.label}</span>
                  {plan.infoKey && (
                    <TooltipProvider>
                      <Tooltip delayDuration={100}>
                        <TooltipTrigger asChild>
                          <Info className="h-3.5 w-3.5 cursor-help text-muted-foreground" />
                        </TooltipTrigger>
                        <TooltipContent side="right">{t(plan.infoKey)}</TooltipContent>
                      </Tooltip>
                    </TooltipProvider>
                  )}
                </div>
                <div className="grid gap-2 sm:grid-cols-2">
                  {PRODUCTS.filter((prod) => prod.plan === plan.id).map((prod) => (
                    <button
                      key={prod.id}
                      type="button"
                      onClick={() => setProductId(prod.id)}
                      // The dialog surface is `bg-popover`, which in the dark
                      // themes sits within a hair of `--border` — a border
                      // alone is invisible there. Give the cards a darker fill
                      // (`bg-background/50`) so they read as items on every
                      // theme, and double up the selected border with an inset
                      // ring (the body scrolls, which clips outset rings).
                      className={`rounded-md border p-3 text-left transition-colors ${
                        productId === prod.id
                          ? 'border-primary bg-primary/10 ring-1 ring-primary ring-inset'
                          : 'border-border bg-background/50 hover:bg-accent'
                      }`}
                    >
                      <div className="flex items-baseline justify-between gap-2">
                        <span className="font-medium">{t(prod.termKey)}</span>
                        <span className="font-mono text-sm">{prod.price}</span>
                      </div>
                      <span className="text-xs text-muted-foreground">
                        {t(prod.priceSuffixKey)}
                        {prod.kind === 'subscription' && ` · ${t('bots.api.buy_auto_renews')}`}
                      </span>
                    </button>
                  ))}
                </div>
              </div>
            ))}
            <span className="text-xs text-muted-foreground">{t('bots.api.buy_price_note')}</span>

            {/* Creem is the one visible payment method; PayPal exists only as
                the muted "pay with PayPal instead" escape hatch (and a way
                back). No two-card picker — the default should not look like
                an open question. */}
            <div className="grid gap-1">
              <Label>{t('bots.api.buy_provider')}</Label>
              <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
                <span className="text-sm">
                  {provider === 'creem'
                    ? t('bots.api.buy_provider_creem')
                    : t('bots.api.buy_provider_paypal')}
                </span>
                <button
                  type="button"
                  className="text-xs text-muted-foreground underline underline-offset-2 hover:text-foreground"
                  onClick={() => setProvider(provider === 'creem' ? 'paypal' : 'creem')}
                >
                  {provider === 'creem'
                    ? t('bots.api.buy_switch_paypal')
                    : t('bots.api.buy_switch_creem')}
                </button>
              </div>
            </div>

            {selected?.kind === 'onetime' && currentKey.trim() !== '' && (
              <>
                <div className="flex items-center justify-between gap-4">
                  <div className="flex flex-col">
                    <Label>{t('bots.api.buy_renew')}</Label>
                    <span className="text-xs text-muted-foreground">
                      {downgrade
                        ? t('bots.api.buy_renew_downgrade', {
                            from: planLabel(keyStatus?.plan ?? ''),
                            to: planLabel(selected.plan),
                          })
                        : t('bots.api.buy_renew_hint')}
                    </span>
                  </div>
                  <Switch
                    checked={renew}
                    onCheckedChange={setRenewChoice}
                    disabled={downgrade}
                  />
                </div>
                {renew && (
                  <div className="flex items-start gap-2 rounded-md border border-primary/40 bg-primary/5 p-2">
                    <Info className="mt-0.5 h-4 w-4 shrink-0 text-primary" />
                    <span className="text-xs">
                      {keyExpired
                        ? t('bots.api.buy_renew_active_expired', {
                            last4: currentKey.trim().slice(-4),
                          })
                        : upgrade
                          ? t('bots.api.buy_upgrade_active', {
                              last4: currentKey.trim().slice(-4),
                              from: planLabel(keyStatus?.plan ?? ''),
                              to: planLabel(selected.plan),
                            })
                          : keyStatus === null
                            ? t('bots.api.buy_renew_active_nodate', {
                                last4: currentKey.trim().slice(-4),
                              })
                            : t('bots.api.buy_renew_active', {
                                last4: currentKey.trim().slice(-4),
                                until: keyStatus.expires_at || '—',
                              })}
                    </span>
                  </div>
                )}
              </>
            )}
            {selected?.kind === 'subscription' && (
              <span className="text-xs text-muted-foreground">
                {t('bots.api.buy_sub_hint', { provider: providerName })}
              </span>
            )}
            {err && <span className="text-sm text-red-400 [overflow-wrap:anywhere]">{err}</span>}
          </div>
        )}

        {(p.phase === 'creating' || p.phase === 'approving' || p.phase === 'redeeming') && (
          <div className="grid min-w-0 gap-4 py-2">
            <div className="flex items-center gap-3">
              <RefreshCw className="h-5 w-5 shrink-0 animate-spin text-muted-foreground" />
              <span className="text-sm">
                {p.phase === 'creating' && t('bots.api.buy_creating')}
                {p.phase === 'approving' && t('bots.api.buy_waiting')}
                {p.phase === 'redeeming' && t('bots.api.buy_redeeming')}
              </span>
            </div>
            {p.phase === 'approving' && (
              <>
                <span className="text-xs text-muted-foreground">
                  {t('bots.api.buy_waiting_hint')}
                </span>
                <div className="flex flex-wrap gap-2">
                  <Button
                    variant="outline"
                    size="sm"
                    className="gap-1.5"
                    onClick={() => usePurchaseStore.getState().reopenApproveUrl()}
                  >
                    <ExternalLink className="h-4 w-4" />
                    {t('bots.api.buy_reopen')}
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    className="gap-1.5"
                    onClick={() => usePurchaseStore.getState().dismiss()}
                  >
                    <XCircle className="h-4 w-4" />
                    {t('bots.api.buy_cancel')}
                  </Button>
                </div>
              </>
            )}
          </div>
        )}

        {p.phase === 'redeem_failed' && (
          <div className="grid min-w-0 gap-3 overflow-y-auto py-2">
            <div className="flex items-start gap-2">
              <AlertTriangle className="mt-0.5 h-5 w-5 shrink-0 text-amber-400" />
              <span className="text-sm">{t('bots.api.buy_redeem_failed')}</span>
            </div>
            {p.error && (
              <span className="text-sm text-red-400 [overflow-wrap:anywhere]">{p.error}</span>
            )}
            <div className="grid gap-1.5">
              <Label className="text-xs text-muted-foreground">
                {t('bots.api.buy_code_label')}
              </Label>
              <div className="select-all rounded-md border border-border bg-background/50 p-2 font-mono text-sm [overflow-wrap:anywhere]">
                {p.code}
              </div>
            </div>
            <div className="flex flex-wrap gap-2">
              {p.renewKey ? (
                <>
                  <Button
                    size="sm"
                    className="gap-1.5"
                    onClick={() => usePurchaseStore.getState().retryRedeem(true)}
                  >
                    <RefreshCw className="h-4 w-4" />
                    {t('bots.api.buy_retry_extend')}
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => usePurchaseStore.getState().retryRedeem(false)}
                  >
                    {t('bots.api.buy_mint_instead')}
                  </Button>
                </>
              ) : (
                <Button
                  size="sm"
                  className="gap-1.5"
                  onClick={() => usePurchaseStore.getState().retryRedeem(false)}
                >
                  <RefreshCw className="h-4 w-4" />
                  {t('bots.api.buy_retry')}
                </Button>
              )}
            </div>
          </div>
        )}

        {p.phase === 'done' && (
          <div className="grid min-w-0 gap-3 py-2">
            <div className="flex items-start gap-2">
              <CheckCircle2 className="mt-0.5 h-5 w-5 shrink-0 text-emerald-400" />
              <span className="text-sm">
                {p.key
                  ? t('bots.api.buy_done_key', {
                      plan: planLabel(p.plan ?? ''),
                      last4: p.key.slice(-4),
                    })
                  : t('bots.api.buy_done_extended', {
                      last4: p.extendedLast4 ?? '????',
                      plan: planLabel(p.plan ?? ''),
                      until: p.until ?? '—',
                    })}
              </span>
            </div>
            {p.key && p.until && (
              <span className="text-sm text-muted-foreground">
                {p.product?.kind === 'subscription'
                  ? t('bots.api.buy_done_billing', { until: p.until })
                  : t('bots.api.buy_done_until', { until: p.until })}
              </span>
            )}
          </div>
        )}

        {p.phase === 'delivered' && (
          <div className="flex items-start gap-2 py-2">
            <Mail className="mt-0.5 h-5 w-5 shrink-0 text-muted-foreground" />
            <span className="text-sm">{t('bots.api.buy_delivered')}</span>
          </div>
        )}

        {p.phase === 'failed' && (
          <div className="grid min-w-0 gap-2 overflow-y-auto py-2">
            <div className="flex items-start gap-2">
              <XCircle className="mt-0.5 h-5 w-5 shrink-0 text-red-400" />
              <span className="text-sm">{failMessage(p.failCode)}</span>
            </div>
            {p.error && (
              <span className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
                {p.error}
              </span>
            )}
            {p.failCode === 'renew_refused' && (
              <div>
                <Button size="sm" onClick={() => usePurchaseStore.getState().buyAsNewKey()}>
                  {t('bots.api.buy_as_new_key', {
                    // The store's provider: it is what buyAsNewKey reopens.
                    provider: p.provider === 'paypal' ? 'PayPal' : 'Creem',
                  })}
                </Button>
              </div>
            )}
          </div>
        )}

        <DialogFooter>
          {p.phase === 'idle' && (
            <>
              <Button variant="outline" onClick={onClose}>
                {t('common.close')}
              </Button>
              <Button onClick={buy} disabled={!selected || waitForKey}>
                {t('bots.api.buy_submit', { provider: providerName })}
              </Button>
            </>
          )}
          {busy && (
            <Button variant="outline" onClick={onClose}>
              {t('common.close')}
            </Button>
          )}
          {p.phase === 'redeem_failed' && (
            <Button variant="outline" onClick={onClose}>
              {t('common.close')}
            </Button>
          )}
          {(p.phase === 'done' || p.phase === 'delivered' || p.phase === 'failed') && (
            <Button onClick={closeTerminal}>{t('common.close')}</Button>
          )}
        </DialogFooter>

        {downgradeOpen && selected && keyStatus !== null && (
          <Dialog open onOpenChange={(open) => !open && setDowngradeOpen(false)}>
            {/* Wider than the default: the confirm label carries the provider. */}
            <DialogContent className="sm:max-w-md">
              <DialogHeader>
                <DialogTitle className="flex items-center gap-2">
                  <AlertTriangle className="h-5 w-5 shrink-0 text-amber-400" />
                  {t('bots.api.buy_downgrade_title')}
                </DialogTitle>
              </DialogHeader>
              <div className="grid min-w-0 gap-3 py-2">
                <p className="text-sm">
                  {t('bots.api.buy_downgrade_body', {
                    last4: currentKey.trim().slice(-4),
                    from: planLabel(keyStatus.plan),
                    to: planLabel(selected.plan),
                    until: keyStatus.expires_at || '—',
                  })}
                </p>
                {/* The new key replaces this one in the app, which keeps no
                    other copy of it. */}
                <Button
                  variant="outline"
                  size="sm"
                  className="justify-self-start gap-1.5"
                  onClick={async () => setKeyCopied(await copyText(currentKey.trim()))}
                >
                  <Copy className="h-4 w-4" />
                  {keyCopied === true
                    ? t('bots.api.buy_downgrade_copied')
                    : keyCopied === false
                      ? t('bots.api.buy_downgrade_copy_failed')
                      : t('bots.api.buy_downgrade_copy')}
                </Button>
              </div>
              <DialogFooter className="sm:flex-wrap">
                <Button variant="outline" onClick={() => setDowngradeOpen(false)}>
                  {t('common.cancel')}
                </Button>
                <Button
                  onClick={() => {
                    setDowngradeOpen(false)
                    startPurchase(false)
                  }}
                >
                  {t('bots.api.buy_downgrade_confirm', {
                    to: planLabel(selected.plan),
                    provider: providerName,
                  })}
                </Button>
              </DialogFooter>
            </DialogContent>
          </Dialog>
        )}

        {confirmOpen && selected && (
          <Dialog open onOpenChange={(open) => !open && setConfirmOpen(false)}>
            <DialogContent>
              <DialogHeader>
                <DialogTitle>{t('bots.api.buy_confirm_title')}</DialogTitle>
              </DialogHeader>
              <div className="grid min-w-0 gap-3 py-2">
                <p className="text-sm text-muted-foreground">
                  {keyStatus !== null
                    ? t('bots.api.buy_confirm_live', {
                        plan: planLabel(keyStatus.plan),
                        last4: currentKey.trim().slice(-4),
                        until: keyStatus.expires_at || '—',
                      })
                    : t(
                        keyExpired
                          ? 'bots.api.buy_confirm_expired'
                          : 'bots.api.buy_confirm_unverified',
                        { last4: currentKey.trim().slice(-4) },
                      )}
                </p>
                {[true, false].map((choice) => (
                  <button
                    key={String(choice)}
                    type="button"
                    onClick={() => confirmRenew(choice)}
                    // Highlight the switch's default only when the key's plan
                    // is known; otherwise neither choice is the safe one.
                    className={`rounded-md border p-3 text-left transition-colors hover:bg-accent ${
                      keyStatus !== null && choice === renew
                        ? 'border-primary bg-primary/10'
                        : 'border-border bg-background/50'
                    }`}
                  >
                    <div className="font-medium">
                      {choice ? t('bots.api.buy_confirm_renew') : t('bots.api.buy_confirm_new')}
                    </div>
                    <div className="text-xs text-muted-foreground">
                      {t(
                        !choice
                          ? 'bots.api.buy_confirm_new_desc'
                          : canUpgrade
                            ? 'bots.api.buy_confirm_upgrade_desc'
                            : keyExpired
                              ? 'bots.api.buy_confirm_expired_desc'
                              : 'bots.api.buy_confirm_renew_desc',
                        { last4: currentKey.trim().slice(-4), to: planLabel(selected.plan) },
                      )}
                    </div>
                  </button>
                ))}
                <span className="text-xs text-muted-foreground">
                  {t('bots.api.buy_confirm_hint', { provider: providerName })}
                </span>
              </div>
              <DialogFooter>
                <Button variant="outline" onClick={() => setConfirmOpen(false)}>
                  {t('common.cancel')}
                </Button>
              </DialogFooter>
            </DialogContent>
          </Dialog>
        )}
      </DialogContent>
    </Dialog>
  )
}
