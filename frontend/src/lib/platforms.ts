// Platform metadata used by the Setup wizard, Settings page, and any
// UI that needs to show platform-specific defaults / hints.
//
// `kind` mirrors `src/config/platform.rs::Platform` (PascalCase JSON), so
// the values flow into `AppConfig.platform.kind` unchanged.

import type { PlatformKind } from '@/types'

export type PlatformInfo = {
  kind: PlatformKind
  /** i18n key resolving to the localised platform name. */
  labelKey: string
  /** i18n key resolving to the one-line localised summary shown beside the picker. */
  descriptionKey: string
  /**
   * Default URL for the Chromium capture backend's `start_url` when this
   * platform is active. Picked so the launched browser lands directly on
   * the game's lobby/match-find page. Empty for native-only platforms that
   * have no web client (see `supportsChromium`).
   */
  defaultStartUrl: string
  /**
   * Whether the Chromium (CDP) capture backend can drive this platform.
   * `false` for native clients with no web build (e.g. Riichi City), which
   * are only reachable through the MITM proxy. The UI hides / disables the
   * Chromium option and forces MITM for these.
   */
  supportsChromium: boolean
  /**
   * Whether autoplay sends the client's own protocol messages through the
   * MITM proxy instead of acting on a page (no Chromium needed). The user is
   * warned of the risk whenever such autoplay is switched on.
   */
  autoplayInjects: boolean
  /** Whether the phone link covers it. See `src/phone/README.md`. */
  supportsPhone: boolean
  /** Whether it plays over TLS, so that a phone has to trust our certificate. */
  phoneNeedsCertificate: boolean
}

export const PLATFORMS: PlatformInfo[] = [
  {
    kind: 'Majsoul',
    labelKey: 'platform.majsoul',
    descriptionKey: 'platform.majsoul_desc',
    defaultStartUrl: 'https://game.maj-soul.com/1/',
    supportsChromium: true,
    autoplayInjects: false,
    supportsPhone: true,
    phoneNeedsCertificate: true,
  },
  {
    kind: 'Tenhou',
    labelKey: 'platform.tenhou',
    descriptionKey: 'platform.tenhou_desc',
    defaultStartUrl: 'https://tenhou.net/4/',
    supportsChromium: true,
    autoplayInjects: false,
    supportsPhone: true,
    phoneNeedsCertificate: true,
  },
  {
    kind: 'RiichiCity',
    labelKey: 'platform.riichi_city',
    descriptionKey: 'platform.riichi_city_desc',
    // Native client, no web build → MITM only.
    defaultStartUrl: '',
    supportsChromium: false,
    autoplayInjects: true,
    supportsPhone: true,
    phoneNeedsCertificate: true,
  },
  {
    kind: 'HoloMahjong',
    labelKey: 'platform.holo_mahjong',
    descriptionKey: 'platform.holo_mahjong_desc',
    // Native client, no web build → MITM only.
    defaultStartUrl: '',
    supportsChromium: false,
    autoplayInjects: true,
    supportsPhone: true,
    phoneNeedsCertificate: false,
  },
]

const BY_KIND: Record<PlatformKind, PlatformInfo> = Object.fromEntries(
  PLATFORMS.map((p) => [p.kind, p]),
) as Record<PlatformKind, PlatformInfo>

export function platformInfo(kind: PlatformKind): PlatformInfo {
  return BY_KIND[kind]
}

/**
 * Set of every URL we have ever shipped as a "default" for a platform.
 * Used to decide whether `start_url` is still a known default (so it's
 * safe to swap for the new platform's default on a platform change) or
 * whether the user has customised it (in which case we leave it alone).
 */
const KNOWN_DEFAULT_URLS = new Set<string>(PLATFORMS.map((p) => p.defaultStartUrl))

export function isKnownDefaultStartUrl(url: string): boolean {
  return KNOWN_DEFAULT_URLS.has(url.trim())
}
