import { Link } from 'react-router-dom'
import { useTranslation } from 'react-i18next'
import { Bot, Shield, ScrollText, Gamepad2, Settings as SettingsIcon, Download, X } from 'lucide-react'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Button } from '@/components/ui/button'
import { useBotStore } from '@/stores/botStore'
import { useCaptureStore } from '@/stores/captureStore'
import { useConfigStore } from '@/stores/configStore'
import { useAnalysisStore } from '@/stores/analysisStore'
import { useUiPrefsStore } from '@/stores/uiPrefsStore'
import { useAnnouncementStore } from '@/stores/announcementStore'
import { AKAGI_IOS_ENTRY_ID } from '@/announcements/entries'
import { fmtTime } from '@/lib/format'
import { AkagiWordmark } from '@/components/BrandLogo'
import { QrCode } from '@/components/QrCode'
import {
  AKAGI_IOS_SHORTCUT_URL,
  AKAGIMS_DOWNLOAD_URL,
  AKAGIMS_GITHUB_URL,
  openExternal,
} from '@/lib/external'
import akagimsScreenshot from '@/assets/akagims-fullauto.jpg'

const DOT: Record<string, string> = {
  ready:    'bg-emerald-500',
  running:  'bg-emerald-500',
  loading:  'bg-amber-500',
  starting: 'bg-amber-500',
  idle:     'bg-zinc-500',
  stopped:  'bg-zinc-500',
  error:    'bg-red-500',
}

export function Overview() {
  const { t } = useTranslation()
  const bot = useBotStore((s) => s.status)
  const capture = useCaptureStore((s) => s.status)
  const logDir = useConfigStore((s) => s.logDir)
  const lastAnalysis = useAnalysisStore((s) => s.updatedAt)

  const captureTitle = 'kind' in capture && capture.kind === 'chromium' ? t('overview.capture_chromium') : t('overview.capture_mitm')
  const captureDetail = 'descriptor' in capture && capture.descriptor ? capture.descriptor : '—'

  return (
    <div className="p-6 flex flex-col gap-6 w-full">
      <div className="flex justify-center pt-2 pb-1">
        <AkagiWordmark className="h-28" />
      </div>
      <header>
        <h1 className="text-2xl font-semibold">{t('overview.title')}</h1>
        <p className="text-sm text-muted-foreground">{t('overview.description')}</p>
      </header>

      <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
        <StatusCard
          icon={Bot}
          title={t('overview.bot_card_title')}
          state={bot.state}
          detail={'bot' in bot && bot.bot ? bot.bot : '—'}
          extra={'actor_id' in bot ? `actor_id ${bot.actor_id}` : 'error' in bot ? bot.error : undefined}
        />
        <StatusCard
          icon={Shield}
          title={captureTitle}
          state={capture.state}
          detail={captureDetail}
          extra={'error' in capture ? capture.error : undefined}
        />
        <Card>
          <CardHeader className="flex flex-row items-center gap-2">
            <ScrollText className="h-4 w-4 text-muted-foreground" />
            <CardTitle className="text-sm uppercase tracking-wider">{t('overview.log_session')}</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="font-mono text-xs break-all">{logDir || '—'}</div>
          </CardContent>
        </Card>
      </div>

      <Card>
        <CardHeader>
          <CardTitle className="text-sm uppercase tracking-wider">{t('overview.last_analysis')}</CardTitle>
        </CardHeader>
        <CardContent>
          <span className="font-mono text-sm">
            {lastAnalysis ? fmtTime(new Date(lastAnalysis)) : '—'}
          </span>
        </CardContent>
      </Card>

      <div className="flex gap-2">
        <Button asChild>
          <Link to="/game" className="gap-1.5">
            <Gamepad2 className="h-4 w-4" />
            {t('overview.open_dashboard')}
          </Link>
        </Button>
        <Button asChild variant="outline">
          <Link to="/settings" className="gap-1.5">
            <SettingsIcon className="h-4 w-4" />
            {t('settings.title')}
          </Link>
        </Button>
      </div>

      <AkagiMsPromoCard />
      <IosPromoCard />
    </div>
  )
}

function IosPromoCard() {
  const { t } = useTranslation()
  const dismissed = useUiPrefsStore((s) => s.iosCardDismissed)
  const dismiss = useUiPrefsStore((s) => s.markIosCardDismissed)
  const openEntry = useAnnouncementStore((s) => s.openEntry)
  if (dismissed) return null

  return (
    <PromoCard
      title={t('announcements.akagi_ios.card_title')}
      description={t('announcements.akagi_ios.card_desc')}
      onDismiss={dismiss}
      visual={
        <QrCode value={AKAGI_IOS_SHORTCUT_URL} title={t('announcements.entries.akagi_ios.qr_alt')} />
      }
    >
      <Button size="sm" variant="outline" onClick={() => openEntry(AKAGI_IOS_ENTRY_ID)}>
        {t('announcements.akagi_ios.details')}
      </Button>
    </PromoCard>
  )
}

function AkagiMsPromoCard() {
  const { t } = useTranslation()
  const dismissed = useUiPrefsStore((s) => s.akagimsCardDismissed)
  const dismiss = useUiPrefsStore((s) => s.markAkagimsCardDismissed)
  if (dismissed) return null

  return (
    <PromoCard
      title={t('announcements.akagims.card_title')}
      description={t('announcements.akagims.card_desc')}
      onDismiss={dismiss}
      visual={
        <button
          type="button"
          className="shrink-0 w-full sm:w-56 cursor-pointer"
          onClick={() => openExternal(AKAGIMS_GITHUB_URL)}
          aria-label="AkagiMS"
        >
          <img
            src={akagimsScreenshot}
            alt={t('announcements.akagims.screenshot_alt')}
            className="w-full rounded-md border border-border"
          />
        </button>
      }
    >
      <Button size="sm" onClick={() => openExternal(AKAGIMS_DOWNLOAD_URL)} className="gap-1.5">
        <Download className="h-4 w-4" />
        {t('announcements.akagims.view_download')}
      </Button>
      <Button size="sm" variant="outline" onClick={() => openExternal(AKAGIMS_GITHUB_URL)}>
        GitHub
      </Button>
    </PromoCard>
  )
}

// Dismissible promo — the persistent, quieter counterpart to the one-time
// announcement dialog.
function PromoCard({
  title,
  description,
  visual,
  onDismiss,
  children,
}: {
  title: string
  description: string
  visual: React.ReactNode
  onDismiss: () => void
  /** Buttons. */
  children: React.ReactNode
}) {
  const { t } = useTranslation()
  return (
    <Card className="relative overflow-hidden">
      <Button
        variant="ghost"
        size="icon"
        className="absolute right-2 top-2 h-7 w-7 text-muted-foreground hover:text-foreground"
        onClick={onDismiss}
        aria-label={`${t('announcements.akagims.card_dismiss')}: ${title}`}
      >
        <X className="h-4 w-4" />
      </Button>
      <CardContent className="flex flex-col sm:flex-row items-start gap-4 pt-6">
        {visual}
        <div className="min-w-0 flex flex-col gap-2">
          <div className="text-sm font-semibold">{title}</div>
          <p className="text-xs text-muted-foreground">{description}</p>
          <div className="flex flex-wrap gap-2 pt-1">{children}</div>
        </div>
      </CardContent>
    </Card>
  )
}

function StatusCard({
  icon: Icon, title, state, detail, extra,
}: {
  icon: typeof Bot
  title: string
  state: string
  detail: string
  extra?: string
}) {
  return (
    <Card>
      <CardHeader className="flex flex-row items-center gap-2">
        <Icon className="h-4 w-4 text-muted-foreground" />
        <CardTitle className="text-sm uppercase tracking-wider">{title}</CardTitle>
      </CardHeader>
      <CardContent>
        <div className="flex items-center gap-2">
          <span className={`h-2 w-2 rounded-full ${DOT[state] ?? 'bg-zinc-500'}`} />
          <span className="capitalize text-sm font-medium">{state}</span>
        </div>
        <div className="text-xs font-mono text-muted-foreground mt-1">{detail}</div>
        {extra && <div className="text-xs text-muted-foreground mt-1">{extra}</div>}
      </CardContent>
    </Card>
  )
}
