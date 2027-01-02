import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { QRCodeSVG } from 'qrcode.react'
import { platformInfo } from '@/lib/platforms'
import { invoke } from '@/lib/tauri'
import { cn } from '@/lib/utils'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import type { PhoneLinkInfo, PlatformKind } from '@/types'

const POLL_MS = 2000
/** A connected phone reports every 25 s, so this allows for one lost report. */
const CONNECTED_SECS = 60
/** The capture may still be restarting after the settings were saved. */
const STARTING_POLLS = 2

const isConnected = (info: PhoneLinkInfo) =>
  info.last_seen_secs !== null && info.last_seen_secs <= CONNECTED_SECS

type Answer = {
  info: PhoneLinkInfo
  /** The address it was asked for. */
  ip: string | null
  /** How many answers in a row said that the link is not running. */
  stopped: number
}

/** Sets a phone up for the phone link: one QR code for the WireGuard app, one
 *  for the certificate if the game needs it. Mounted only while open. */
export function PhoneLinkDialog({
  platform,
  port,
  onClose,
}: {
  platform: PlatformKind
  port: number
  onClose: () => void
}) {
  const { t } = useTranslation()
  const [answer, setAnswer] = useState<Answer | null>(null)
  const [error, setError] = useState<string | null>(null)
  // `null` lets the backend pick the likeliest address.
  const [ip, setIp] = useState<string | null>(null)
  const [device, setDevice] = useState('ios')
  const [tab, setTab] = useState('connect')
  const connected = useRef(false)
  const [confirming, setConfirming] = useState(false)
  const [resetting, setResetting] = useState(false)
  const [resetError, setResetError] = useState<string | null>(null)

  useEffect(() => {
    if (resetting) return
    let current = true
    let timer: ReturnType<typeof setTimeout>
    const poll = async () => {
      try {
        const info = await invoke<PhoneLinkInfo>('phone_link_info', { ip })
        if (!current) return
        setAnswer((last) => ({ info, ip, stopped: info.running ? 0 : (last?.stopped ?? 0) + 1 }))
        setError(info.error)
        const now = isConnected(info)
        if (now && !connected.current) setTab('finish')
        connected.current = now
        // The PC left that network.
        if (ip && !info.addresses.some((a) => a.ip === ip)) setIp(null)
      } catch (e) {
        if (!current) return
        setAnswer(null)
        setError(String(e))
      }
      timer = setTimeout(poll, POLL_MS)
    }
    void poll()
    return () => {
      current = false
      clearTimeout(timer)
    }
  }, [ip, resetting])

  const reset = async () => {
    setResetting(true)
    setResetError(null)
    // The old code must not be scanned any more.
    setAnswer(null)
    try {
      await invoke('phone_link_reset_keys')
      setConfirming(false)
      setTab('connect')
    } catch (e) {
      setResetError(String(e))
    } finally {
      setResetting(false)
    }
  }

  const cancel = () => {
    setConfirming(false)
    setResetError(null)
  }

  const info = answer?.info
  const config = answer?.ip === ip ? info?.phone_config : null
  const android = device === 'android'
  const {
    labelKey,
    supportsChromium: hasWebVersion,
    phoneNeedsCertificate: needsCertificate,
  } = platformInfo(platform)
  const game = t(labelKey)
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t('settings.phone.title')}</DialogTitle>
          <DialogDescription>{t('settings.phone.description')}</DialogDescription>
        </DialogHeader>

        {answer && <LinkStatus info={answer.info} starting={answer.stopped <= STARTING_POLLS} />}
        {error && <p className="text-red-400">{error}</p>}
        {resetError && (
          <p className="text-red-400">{t('settings.phone.reset_failed', { error: resetError })}</p>
        )}

        <div className="flex flex-wrap items-center gap-3">
          <span className="font-medium">{t('settings.phone.device')}</span>
          <Tabs value={device} onValueChange={setDevice}>
            <TabsList>
              <TabsTrigger value="ios">iPhone / iPad</TabsTrigger>
              <TabsTrigger value="android">Android</TabsTrigger>
            </TabsList>
          </Tabs>
        </div>
        {android && needsCertificate && !hasWebVersion && (
          <p className="text-amber-600 dark:text-amber-400">
            {t('settings.phone.play_android_app', { game })}
          </p>
        )}

        {/* One code at a time, or the phone may read the wrong one. */}
        <Tabs value={tab} onValueChange={setTab} className="gap-4">
          <TabsList>
            <TabsTrigger value="connect">{t('settings.phone.connect_title')}</TabsTrigger>
            <TabsTrigger value="finish">
              {t(`settings.phone.${needsCertificate ? 'certificate' : 'play'}_title`)}
            </TabsTrigger>
          </TabsList>
          <Step value="connect" qr={config} qrLabel={t('settings.phone.config_qr')}>
            <ol className="grid list-decimal gap-1 pl-4">
              <li>{t(`settings.phone.connect_install_${device}`)}</li>
              <li>{t(`settings.phone.connect_scan_${device}`)}</li>
              <li>{t('settings.phone.connect_on')}</li>
            </ol>
            {info && info.addresses.length > 0 && (
              <div className="grid gap-1.5">
                <Label htmlFor="phone-link-address">{t('settings.phone.address')}</Label>
                <Select value={ip ?? info.addresses[0].ip} onValueChange={setIp}>
                  <SelectTrigger id="phone-link-address" className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {info.addresses.map((a) => (
                      <SelectItem key={a.ip} value={a.ip}>
                        {a.ip} ({a.interface})
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            )}
            <p className="text-xs text-muted-foreground">{t('settings.phone.connect_trouble', { port })}</p>
            <p className="text-xs text-muted-foreground">{t('settings.phone.connect_secret')}</p>
          </Step>

          {needsCertificate ? (
            <Step
              value="finish"
              qr={info?.certificate_url}
              qrLabel={t('settings.phone.certificate_qr')}
            >
              <ol className="grid list-decimal gap-1 pl-4">
                <li>
                  {t(`settings.phone.certificate_download_${device}`, {
                    url: info?.certificate_url ?? '…',
                  })}
                </li>
                <li>{t(`settings.phone.certificate_install_${device}`)}</li>
                {!android && <li>{t('settings.phone.certificate_trust_ios')}</li>}
              </ol>
              <p className="text-xs text-muted-foreground">{t('settings.phone.certificate_once')}</p>
              {!android && <p>{t('settings.phone.play')}</p>}
              {android && hasWebVersion && (
                <>
                  <p>{t('settings.phone.play_android_web', { game })}</p>
                  <p className="text-xs text-muted-foreground">
                    {t('settings.phone.play_android_trouble')}
                  </p>
                </>
              )}
              <p className="text-amber-600 dark:text-amber-400">{t('settings.phone.play_off')}</p>
            </Step>
          ) : (
            <TabsContent value="finish" className="grid gap-3">
              <p>{t('settings.phone.play_now', { game })}</p>
              <p className="text-amber-600 dark:text-amber-400">{t('settings.phone.play_off')}</p>
            </TabsContent>
          )}
        </Tabs>

        <DialogFooter className="items-center">
          {confirming ? (
            <>
              <span className="mr-auto text-xs">{t('settings.phone.reset_confirm')}</span>
              <Button variant="outline" size="sm" onClick={cancel} disabled={resetting}>
                {t('common.cancel')}
              </Button>
              <Button variant="destructive" size="sm" onClick={reset} disabled={resetting}>
                {t('settings.phone.reset')}
              </Button>
            </>
          ) : (
            <>
              <Button variant="ghost" size="sm" className="sm:mr-auto" onClick={() => setConfirming(true)}>
                {t('settings.phone.reset')}
              </Button>
              <Button size="sm" onClick={onClose}>
                {t('common.close')}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function LinkStatus({ info, starting }: { info: PhoneLinkInfo; starting: boolean }) {
  const { t } = useTranslation()
  const state = info.running
    ? isConnected(info)
      ? 'connected'
      : 'waiting'
    : starting && !info.start_error
      ? 'starting'
      : 'stopped'
  const dot = {
    starting: 'bg-amber-500',
    stopped: 'bg-red-500',
    waiting: 'bg-amber-500',
    connected: 'bg-emerald-500',
  }[state]
  return (
    <div className="grid gap-1.5" role="status">
      <div className="flex items-center gap-2 font-medium">
        <span className={cn('size-2 shrink-0 rounded-full', dot)} />
        {t(`settings.phone.status_${state}`, { button: t('settings.restart_capture') })}
      </div>
      {info.start_error && info.start_error !== info.error && (
        <p className="text-red-400">{info.start_error}</p>
      )}
      {info.dns_problem && (
        <p className="text-amber-600 dark:text-amber-400">{t(`settings.phone.dns_${info.dns_problem}`)}</p>
      )}
    </div>
  )
}

function Step({
  value,
  qr,
  qrLabel,
  children,
}: {
  value: string
  qr: string | null | undefined
  qrLabel: string
  children: React.ReactNode
}) {
  return (
    <TabsContent value={value} className="grid gap-4 sm:grid-cols-[240px_1fr]">
      {/* White in the dark theme and not scaled with the UI, for the camera. */}
      <div className="size-[240px] overflow-hidden rounded-md bg-white">
        {qr && <QRCodeSVG value={qr} title={qrLabel} size={240} marginSize={4} />}
      </div>
      <div className="grid content-start gap-3">{children}</div>
    </TabsContent>
  )
}
