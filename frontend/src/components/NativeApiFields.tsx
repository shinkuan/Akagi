import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  CheckCircle2,
  RefreshCw,
  Eye,
  EyeOff,
  Ticket,
  Activity,
  ShoppingCart,
  AlertTriangle,
  XCircle,
  Lock,
  Info,
  Network,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from '@/components/ui/tooltip'
import { invoke } from '@/lib/tauri'
import { toast } from '@/components/ui/sonner'
import { PurchaseDialog } from '@/components/PurchaseDialog'
import { useConfigStore } from '@/stores/configStore'
import { usePurchaseStore, type PurchasePhase } from '@/stores/purchaseStore'
import { effectiveProxy, isValidProxyUrl } from '@/lib/proxy'
import { announcePlanDefault, resetStoredModels, withPlanDefaultModels } from '@/lib/nativeApi'
import { useKeyRevisionStore } from '@/stores/keyRevisionStore'
import { planLabel } from '@/lib/products'
import { useKeyStatus } from '@/hooks/useKeyStatus'
import type { ApiHealth, KeyStatus, ModelInfo, NativeApiConfig, RedeemResponse } from '@/types'

/** Shape of a key the server issues: 32 letters and digits, nothing else. */
const KEY_PATTERN = /^[A-Za-z0-9]{32}$/

/**
 * Controlled editor for the built-in bot's cloud-inference settings
 * (`bot.api`). Fully controlled via `value` / `onChange` so it can bind to the
 * config store (Bots page) or to a wizard draft (Setup) alike. Persistence of
 * the whole config is the caller's job (a Save button, or the wizard's Finish);
 * the only things this component persists on its own are a freshly-minted key
 * and the model reset that follows it or an upgrade (stored models only).
 *
 * Enabling the API queries the available models once to check the key. The
 * model slots are not filled from that list: an empty slot is served with the
 * key's plan default (Max: Mushin), and a new key or a plan change clears
 * both slots back to it.
 */
export function NativeApiFields({
  value,
  onChange,
  onKeyMinted,
}: {
  value: NativeApiConfig
  onChange: (api: NativeApiConfig) => void
  /**
   * Called with the full api config after a redeem mints a **new** key, so the
   * caller can persist it immediately (single-use code, key shown once). The
   * Bots page passes `persistApiConfig`; the Setup wizard omits this and lets
   * its Finish step persist — persisting mid-wizard would fight the wizard's
   * draft↔store re-sync.
   */
  onKeyMinted?: (api: NativeApiConfig) => void | Promise<void>
}) {
  const { t } = useTranslation()
  const [showKey, setShowKey] = useState(false)
  const [checking, setChecking] = useState(false)
  const [enabling, setEnabling] = useState(false)
  const [checkingHealth, setCheckingHealth] = useState(false)
  const [testingProxy, setTestingProxy] = useState(false)
  const [loadingModels, setLoadingModels] = useState(false)
  const [status, setStatus] = useState<KeyStatus | null>(null)
  const [models, setModels] = useState<ModelInfo[] | null>(null)
  const [redeemOpen, setRedeemOpen] = useState(false)
  const [buyOpen, setBuyOpen] = useState(false)
  const purchasePhase = usePurchaseStore((s) => s.phase)
  const [err, setErr] = useState<string | null>(null)

  const set = (patch: Partial<NativeApiConfig>) => onChange({ ...value, ...patch })
  const hasUrlKey = value.base_url.trim() !== '' && value.key.trim() !== ''

  // The server URL is a developer-only field: pointing a novice at a rogue
  // server is the obvious scam vector, so the input stays locked unless
  // developer mode (Settings → General) is on. Read from the *saved* config,
  // not the edited draft — flipping the toggle must be deliberate and saved,
  // never part of the same unsaved edit that changes the URL.
  const devMode = useConfigStore((s) => s.config?.general.developer_mode ?? false)

  /** Key we have already adopted, so re-renders don't re-query the server. */
  const adoptedKeyRef = useRef<string | null>(null)

  // Latest `value` as of the last committed render. Async handlers (`adoptKey`,
  // `resetModels`) resolve against this instead of the snapshot captured when
  // the request started, so a slow request never clobbers what the user typed
  // while it was in flight.
  const valueRef = useRef(value)
  useEffect(() => {
    valueRef.current = value
  }, [value])

  const queryModels = async (v: NativeApiConfig): Promise<ModelInfo[]> => {
    const list = await invoke<ModelInfo[]>('native_api_models', {
      baseUrl: v.base_url,
      proxy: effectiveProxy(v),
      key: v.key,
    })
    setModels(list)
    return list
  }

  /**
   * A complete key was typed or pasted. Take it from there: ask the server what
   * models it grants, switch cloud inference on, and — for a key other than the
   * saved one — clear the model slots so its plan's defaults apply.
   *
   * Entering a key is the user saying they want the cloud model — making them
   * then find a toggle (which sits above the field they just filled) and a model
   * dropdown only invites the state where a key is set and nothing uses it.
   *
   * A key the server rejects enables nothing: the error surfaces and the bot
   * stays local, which beats a config that claims cloud inference it cannot do.
   */
  const adoptKey = async (key: string) => {
    const next = { ...valueRef.current, key }
    if (!KEY_PATTERN.test(key) || !next.base_url.trim() || adoptedKeyRef.current === key) {
      onChange(next)
      return
    }
    adoptedKeyRef.current = key
    onChange(next)
    setEnabling(true)
    setErr(null)
    try {
      // Checks the key and lists what it may use.
      await queryModels(next)
      const cur = valueRef.current
      // Replaced while the models were in flight — that key adopts itself.
      if (cur.key !== key) return
      const enabled = { ...cur, enabled: true }
      // Retyping the saved key is not a new key. A slot edited during the
      // fetch is the user's fresh choice and stays.
      const savedKey = useConfigStore.getState().config?.bot.api.key.trim() ?? ''
      const reset = key === savedKey ? null : withPlanDefaultModels(enabled)
      if (reset !== null) {
        if (cur.model_4p !== next.model_4p) reset.model_4p = cur.model_4p
        if (cur.model_3p !== next.model_3p) reset.model_3p = cur.model_3p
      }
      const changed =
        reset !== null &&
        (reset.model_4p !== enabled.model_4p || reset.model_3p !== enabled.model_3p)
      onChange(changed ? reset : enabled)
      if (changed) announcePlanDefault()
    } catch (e) {
      // Let the next edit try again — a rejected key is often a half-pasted one.
      adoptedKeyRef.current = null
      setErr(String(e))
    } finally {
      setEnabling(false)
    }
  }

  // Turning the API on: flip immediately for a responsive switch, then query
  // the models once, which checks the key and shows what it may use.
  const toggleEnabled = async (on: boolean) => {
    const next = { ...value, enabled: on }
    if (!on || !(next.base_url.trim() && next.key.trim())) {
      onChange(next)
      return
    }
    onChange(next)
    setEnabling(true)
    setErr(null)
    try {
      await queryModels(next)
    } catch (e) {
      setErr(String(e))
    } finally {
      setEnabling(false)
    }
  }

  const checkKey = async () => {
    if (!hasUrlKey) {
      setErr(t('bots.api.need_url_key'))
      return
    }
    setChecking(true)
    setErr(null)
    setStatus(null)
    try {
      setStatus(
        await invoke<KeyStatus>('native_api_key_status', {
          baseUrl: value.base_url,
          proxy: effectiveProxy(value),
          key: value.key,
        }),
      )
    } catch (e) {
      setErr(String(e))
    } finally {
      setChecking(false)
    }
  }

  const fetchModels = async () => {
    if (!hasUrlKey) {
      setErr(t('bots.api.need_url_key'))
      return
    }
    setLoadingModels(true)
    setErr(null)
    try {
      await queryModels(value)
    } catch (e) {
      setErr(String(e))
    } finally {
      setLoadingModels(false)
    }
  }

  // Shared sink for a freshly-minted key (redeemed code or purchase): the
  // code/key is single-use and shown once, so reflect it in the edited value
  // immediately and let the caller persist it (Bots page) before it can be
  // lost. The Setup wizard omits `onKeyMinted` and persists on Finish.
  // Also flips `enabled` on: whoever just paid for (or redeemed) a key wants
  // it used — empty model slots are fine, the server picks its defaults.
  const adoptNewKey = async (key: string) => {
    // A new key also leaves the models to its plan's defaults.
    const enabled = { ...value, key, enabled: true }
    const nextApi = withPlanDefaultModels(enabled) ?? enabled
    onChange(nextApi)
    if (onKeyMinted) {
      try {
        await onKeyMinted(nextApi)
      } catch (e) {
        toast.error(t('bots.api.save_failed'), { description: String(e) })
        return
      }
    }
    if (nextApi !== enabled) announcePlanDefault()
  }

  // `key`'s plan changed in place: clear the models so the server serves the
  // new plan's defaults. With a persisting caller (Bots page) only the stored
  // config changes and the page folds it into its draft, so other unsaved
  // edits stay unsaved.
  const resetModels = (key: string) => {
    if (onKeyMinted) return void resetStoredModels(key).catch(() => {})
    const cur = valueRef.current
    if (cur.key.trim() !== key.trim()) return
    const next = withPlanDefaultModels(cur)
    if (next === null) return
    onChange(next)
    announcePlanDefault()
  }

  // A renewal or upgrade changed the key's plan/expiry in place: refetch the
  // status and model list if they are on screen.
  const keyRevision = useKeyRevisionStore((s) => s.revision)
  useEffect(() => {
    if (keyRevision === 0) return
    const v = valueRef.current
    if (v.base_url.trim() === '' || v.key.trim() === '') return
    const args = { baseUrl: v.base_url, proxy: effectiveProxy(v), key: v.key }
    let cancelled = false
    const live = () => !cancelled && valueRef.current.key === v.key
    if (status !== null) {
      invoke<KeyStatus>('native_api_key_status', args).then(
        (st) => live() && setStatus(st),
        () => {},
      )
    }
    if (models !== null) {
      invoke<ModelInfo[]>('native_api_models', args).then(
        (list) => live() && setModels(list),
        () => {},
      )
    }
    return () => {
      cancelled = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [keyRevision])

  const health = async () => {
    if (value.base_url.trim() === '') {
      setErr(t('bots.api.need_url'))
      return
    }
    setCheckingHealth(true)
    setErr(null)
    try {
      const h = await invoke<ApiHealth>('native_api_health', {
        baseUrl: value.base_url,
        proxy: effectiveProxy(value),
      })
      // `degraded` (a worker down) still answers 200 — surface it as a
      // warning rather than the all-clear toast.
      const msg = t('bots.api.health_ok', { status: h.status })
      const opts = { description: t('bots.api.health_queue', { n: h.queue_depth }) }
      if (h.status === 'ok') toast.success(msg, opts)
      else toast.warning(msg, opts)
    } catch (e) {
      setErr(String(e))
    } finally {
      setCheckingHealth(false)
    }
  }

  // Verify the proxy actually carries traffic: a health check forced through
  // the typed proxy. The button is only reachable with a valid, enabled proxy,
  // so reaching the server proves the tunnel works end to end.
  const testProxy = async () => {
    if (value.base_url.trim() === '') {
      setErr(t('bots.api.need_url'))
      return
    }
    setTestingProxy(true)
    setErr(null)
    try {
      const h = await invoke<ApiHealth>('native_api_health', {
        baseUrl: value.base_url,
        proxy: value.proxy.trim(),
      })
      toast.success(t('bots.api.proxy_ok', { status: h.status }))
    } catch (e) {
      setErr(String(e))
    } finally {
      setTestingProxy(false)
    }
  }

  return (
    <div className="grid gap-4">
      <p className="text-sm text-muted-foreground">{t('bots.api.desc')}</p>
      <p className="text-xs text-muted-foreground -mt-2">{t('bots.api.apply_immediately')}</p>

      <div className="flex items-center justify-between gap-4">
        <div className="flex flex-col">
          <Label>{t('bots.api.enable')}</Label>
          <span className="text-xs text-muted-foreground">{t('bots.api.enable_hint')}</span>
        </div>
        <div className="flex items-center gap-2">
          {enabling && <RefreshCw className="h-4 w-4 animate-spin text-muted-foreground" />}
          <Switch checked={value.enabled} onCheckedChange={(v) => void toggleEnabled(v)} />
        </div>
      </div>

      {/* Everything below the enable switch collapses while MJOT is off — a
          disabled integration shouldn't cost a wall of fields. The purchase
          chip and the dialogs stay OUTSIDE the collapse: a purchase started
          earlier keeps running (and stays reachable) regardless of the
          switch, and completion auto-enables anyway. */}
      {value.enabled && (
        <>
        {/* The locked explanation is a hover tooltip on the wrapper (not text
            under the field) — the disabled input itself swallows pointer events,
            so the title has to live on an enabled ancestor. */}
        <div className="grid gap-1.5" title={devMode ? undefined : t('bots.api.base_url_locked')}>
          <Label className="flex items-center gap-1.5">
            {t('bots.api.base_url')}
            {!devMode && <Lock className="h-3 w-3 text-muted-foreground" />}
          </Label>
          <Input
            value={value.base_url}
            onChange={(e) => set({ base_url: e.target.value })}
            placeholder="https://mjapi.shinkuan.me"
            autoComplete="off"
            spellCheck={false}
            disabled={!devMode}
          />
        </div>

        <div className="grid gap-1.5">
          <div className="flex items-center justify-between gap-4">
            <Label className="flex items-center gap-1.5">
              {t('bots.api.proxy')}
              <TooltipProvider>
                <Tooltip delayDuration={100}>
                  <TooltipTrigger asChild>
                    <Info className="h-3.5 w-3.5 cursor-help text-muted-foreground" />
                  </TooltipTrigger>
                  <TooltipContent side="right">{t('bots.api.proxy_hint')}</TooltipContent>
                </Tooltip>
              </TooltipProvider>
            </Label>
            <Switch
              checked={value.proxy_enabled}
              onCheckedChange={(on) => set({ proxy_enabled: on })}
            />
          </div>
          <div className="flex gap-2">
            <Input
              value={value.proxy}
              onChange={(e) => set({ proxy: e.target.value })}
              placeholder="socks5://127.0.0.1:1080"
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
              disabled={!value.proxy_enabled}
            />
            <Button
              variant="outline"
              size="icon"
              className="shrink-0"
              onClick={testProxy}
              disabled={testingProxy || !value.proxy_enabled || !isValidProxyUrl(value.proxy)}
              title={t('bots.api.test_proxy')}
            >
              {testingProxy ? (
                <RefreshCw className="h-4 w-4 animate-spin" />
              ) : (
                <Network className="h-4 w-4" />
              )}
            </Button>
          </div>
          {value.proxy_enabled && !isValidProxyUrl(value.proxy) && (
            <span className="text-xs text-red-400">{t('bots.api.proxy_invalid')}</span>
          )}
        </div>

        <div className="grid gap-1.5">
          <Label>{t('bots.api.react_timeout')}</Label>
          <div className="flex items-center gap-2">
            <Input
              type="number"
              inputMode="numeric"
              min={500}
              max={10000}
              step={500}
              className="max-w-[10rem]"
              value={value.react_timeout_ms}
              onChange={(e) => set({ react_timeout_ms: Number(e.target.value || 0) })}
            />
            <span className="text-sm text-muted-foreground">{t('bots.api.react_timeout_unit')}</span>
          </div>
          <span className="text-xs text-muted-foreground">{t('bots.api.react_timeout_hint')}</span>
        </div>

        <div className="grid gap-1.5">
          <Label>{t('bots.api.key')}</Label>
          <div className="flex gap-2">
            <Input
              type={showKey ? 'text' : 'password'}
              value={value.key}
              onChange={(e) => void adoptKey(e.target.value.trim())}
              placeholder="••••••••••••••••••••••••••••••••"
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
            <Button
              variant="outline"
              size="icon"
              className="shrink-0"
              onClick={() => setShowKey((s) => !s)}
              title={showKey ? t('bots.api.hide_key') : t('bots.api.show_key')}
            >
              {showKey ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
            </Button>
          </div>
        </div>

        <div className="grid gap-4 sm:grid-cols-2">
          <div className="grid gap-1.5">
            <Label>{t('bots.api.model_4p')}</Label>
            <Input
              value={value.model_4p}
              onChange={(e) => set({ model_4p: e.target.value })}
              placeholder={t('bots.api.model_plan_default')}
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
          </div>
          <div className="grid gap-1.5">
            <Label>{t('bots.api.model_3p')}</Label>
            <Input
              value={value.model_3p}
              onChange={(e) => set({ model_3p: e.target.value })}
              placeholder={t('bots.api.model_plan_default')}
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
          </div>
        </div>
        <span className="text-xs text-muted-foreground -mt-2">{t('bots.api.model_hint')}</span>

        {models && (
          <div className="grid gap-1.5">
            <Label className="text-xs text-muted-foreground">{t('bots.api.models_title')}</Label>
            <div className="flex flex-wrap gap-1.5">
              {models.length === 0 && (
                <span className="text-xs text-muted-foreground">{t('bots.api.models_empty')}</span>
              )}
              {models.map((m) => (
                <Button
                  key={m.id}
                  size="sm"
                  variant="secondary"
                  className="h-7 font-mono text-xs"
                  title={m.desc}
                  onClick={() => set(m.game === '3p' ? { model_3p: m.id } : { model_4p: m.id })}
                >
                  {m.id}
                </Button>
              ))}
            </div>
          </div>
        )}

        {status && (
          <div className="grid grid-cols-2 gap-x-6 gap-y-1 rounded-md border border-border p-3 text-sm sm:grid-cols-3">
            <Kv label={t('bots.api.plan')} value={planLabel(status.plan)} />
            <Kv label={t('bots.api.expires')} value={status.expires_at || '—'} />
            <Kv label={t('bots.api.usage')} value={`${status.usage_today} / ${status.rpd}`} />
            <Kv label={t('bots.api.rpm')} value={String(status.rpm)} />
            <Kv label={t('bots.api.topk')} value={String(status.topk)} />
          </div>
        )}

        {err && <span className="text-sm text-red-400 [overflow-wrap:anywhere]">{err}</span>}

        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" onClick={checkKey} disabled={checking} className="gap-1.5">
            <CheckCircle2 className="h-4 w-4" />
            {checking ? t('bots.api.checking') : t('bots.api.check_key')}
          </Button>
          <Button
            variant="outline"
            size="sm"
            onClick={fetchModels}
            disabled={loadingModels}
            className="gap-1.5"
          >
            <RefreshCw className={`h-4 w-4 ${loadingModels ? 'animate-spin' : ''}`} />
            {t('bots.api.fetch_models')}
          </Button>
          <Button
            variant="outline"
            size="sm"
            onClick={health}
            disabled={checkingHealth}
            className="gap-1.5"
          >
            <Activity className={`h-4 w-4 ${checkingHealth ? 'animate-spin' : ''}`} />
            {t('bots.api.health')}
          </Button>
          <Button variant="outline" size="sm" onClick={() => setRedeemOpen(true)} className="gap-1.5">
            <Ticket className="h-4 w-4" />
            {t('bots.api.redeem')}
          </Button>
          <Button variant="outline" size="sm" onClick={() => setBuyOpen(true)} className="gap-1.5">
            <ShoppingCart className="h-4 w-4" />
            {t('bots.api.buy')}
          </Button>
        </div>
        </>
      )}

      {purchasePhase !== 'idle' && !buyOpen && (
        <PurchaseChip phase={purchasePhase} onOpen={() => setBuyOpen(true)} />
      )}

      {redeemOpen && (
        <RedeemDialog
          baseUrl={value.base_url}
          proxy={effectiveProxy(value)}
          currentKey={value.key}
          onClose={() => setRedeemOpen(false)}
          onNewKey={(key) => void adoptNewKey(key)}
          onUpgraded={() => resetModels(valueRef.current.key)}
        />
      )}

      {buyOpen && (
        <PurchaseDialog
          baseUrl={value.base_url}
          proxy={effectiveProxy(value)}
          currentKey={value.key}
          onClose={() => setBuyOpen(false)}
          onNewKey={(key) => void adoptNewKey(key)}
          onUpgraded={(key) => resetModels(key)}
        />
      )}
    </div>
  )
}

/** Compact status row for a purchase running with its dialog closed, so the
 *  buyer can find their way back to it (or see that it completed). */
function PurchaseChip({ phase, onOpen }: { phase: PurchasePhase; onOpen: () => void }) {
  const { t } = useTranslation()
  const [label, icon] =
    phase === 'redeem_failed'
      ? [t('bots.api.buy_chip_action'), <AlertTriangle key="i" className="h-4 w-4 text-amber-400" />]
      : phase === 'done'
        ? [t('bots.api.buy_chip_done'), <CheckCircle2 key="i" className="h-4 w-4 text-emerald-400" />]
        : phase === 'delivered'
          ? [t('bots.api.buy_chip_delivered'), <CheckCircle2 key="i" className="h-4 w-4 text-emerald-400" />]
          : phase === 'failed'
            ? [t('bots.api.buy_chip_failed'), <XCircle key="i" className="h-4 w-4 text-red-400" />]
            : [
                t('bots.api.buy_chip_pending'),
                <RefreshCw key="i" className="h-4 w-4 animate-spin text-muted-foreground" />,
              ]
  return (
    <button
      type="button"
      onClick={onOpen}
      className="flex w-fit items-center gap-2 rounded-md border border-border px-3 py-1.5 text-sm transition-colors hover:bg-accent"
    >
      {icon}
      {label}
    </button>
  )
}

function Kv({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex flex-col">
      <span className="text-xs text-muted-foreground">{label}</span>
      <span className="font-mono [overflow-wrap:anywhere]">{value}</span>
    </div>
  )
}

function RedeemDialog({
  baseUrl,
  proxy,
  currentKey,
  onClose,
  onNewKey,
  onUpgraded,
}: {
  baseUrl: string
  proxy: string
  currentKey: string
  onClose: () => void
  onNewKey: (key: string) => void
  /** The renewal changed the key's plan. */
  onUpgraded: () => void
}) {
  const { t } = useTranslation()
  const [code, setCode] = useState('')
  const [email, setEmail] = useState('')
  /** The user's explicit renew choice; `null` = not touched, use the default. */
  const [renewChoice, setRenewChoice] = useState<boolean | null>(null)
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const [done, setDone] = useState<string | null>(null)

  // Same default as the purchase dialog: whoever redeems a code while already
  // holding a LIVE key almost always wants more time on it, not a second
  // credential — so renewal defaults ON when the key checks out (with the
  // reminder banner below). A code's plan isn't knowable up front: a
  // higher-plan code upgrades the key (the banner says so), and any other
  // cross-plan renew is rejected with a 400 *without consuming the code*, so
  // the default is safe even then; an explicit toggle always wins.
  const keyStatus = useKeyStatus(baseUrl, proxy, currentKey)
  const renew = renewChoice ?? (keyStatus !== null)

  const submit = async () => {
    if (baseUrl.trim() === '') {
      setErr(t('bots.api.need_url'))
      return
    }
    if (renew && currentKey.trim() === '') {
      setErr(t('bots.api.redeem_renew_hint'))
      return
    }
    setBusy(true)
    setErr(null)
    setDone(null)
    try {
      const resp = await invoke<RedeemResponse>('native_api_redeem', {
        baseUrl,
        proxy,
        code: code.trim(),
        email: email.trim() || undefined,
        renewKey: renew ? currentKey : undefined,
      })
      if (resp.key) {
        onNewKey(resp.key)
        setDone(t('bots.api.redeem_new_key', { last4: resp.key_last4, plan: planLabel(resp.plan) }))
        toast.success(t('bots.api.redeem_ok'))
      } else {
        setDone(
          t('bots.api.redeemed_extended', {
            last4: resp.key_last4,
            plan: planLabel(resp.plan),
            expires: resp.expires_at,
          }),
        )
        toast.success(t('bots.api.redeem_ok'))
        useKeyRevisionStore.getState().bump()
        if (keyStatus !== null && resp.plan && resp.plan !== keyStatus.plan) onUpgraded()
      }
    } catch (e) {
      setErr(String(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t('bots.api.redeem_title')}</DialogTitle>
        </DialogHeader>
        <div className="grid min-w-0 gap-4 py-2">
          <div className="grid gap-1.5">
            <Label>{t('bots.api.redeem_code')}</Label>
            <Input
              value={code}
              onChange={(e) => setCode(e.target.value)}
              placeholder="XXXXXXXXXXXXXXXX"
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
          </div>
          <div className="flex items-center justify-between gap-4">
            <div className="flex flex-col">
              <Label>{t('bots.api.redeem_renew')}</Label>
              <span className="text-xs text-muted-foreground">{t('bots.api.redeem_renew_hint')}</span>
            </div>
            <Switch
              checked={renew}
              onCheckedChange={setRenewChoice}
              disabled={currentKey.trim() === ''}
            />
          </div>
          {renew && (
            <div className="flex items-start gap-2 rounded-md border border-primary/40 bg-primary/5 p-2">
              <Info className="mt-0.5 h-4 w-4 shrink-0 text-primary" />
              <span className="text-xs">
                {t('bots.api.redeem_renew_active', {
                  last4: currentKey.trim().slice(-4),
                  until: keyStatus?.expires_at ?? '—',
                })}
              </span>
            </div>
          )}
          {!renew && (
            <div className="grid gap-1.5">
              <Label>{t('bots.api.redeem_email')}</Label>
              <Input
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="you@example.com"
                autoComplete="off"
                spellCheck={false}
              />
              <span className="text-xs text-muted-foreground">{t('bots.api.redeem_email_hint')}</span>
            </div>
          )}
          {done && <span className="text-sm text-emerald-400 [overflow-wrap:anywhere]">{done}</span>}
          {err && <span className="text-sm text-red-400 [overflow-wrap:anywhere]">{err}</span>}
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t('common.close')}
          </Button>
          <Button onClick={submit} disabled={busy || code.trim() === ''}>
            {busy ? t('bots.api.redeeming') : t('bots.api.redeem_submit')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
