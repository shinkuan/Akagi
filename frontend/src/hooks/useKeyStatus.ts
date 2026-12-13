import { useEffect, useState } from 'react'
import { invoke } from '@/lib/tauri'
import { useKeyRevisionStore } from '@/stores/keyRevisionStore'
import type { KeyStatus } from '@/types'

/**
 * Live status of the saved MJOT key (`GET /v3/key`), or `null` while unknown.
 *
 * `null` covers every "don't build UI on this key" case at once: no key
 * typed, no server URL, fetch still in flight, and — because an expired or
 * disabled key answers 401 — a key that is no longer usable. The purchase
 * and redeem dialogs lean on exactly that: their "add time to my current
 * key" default flips on only when this returns a status.
 *
 * Purely advisory — errors are swallowed, never surfaced. The answer is
 * tagged with the key it was fetched for and filtered on read, so a stale
 * response for a previously-typed key reads as `null` instead of needing a
 * state reset in the effect (which would cascade renders). A renewal or
 * upgrade of the same key refetches via the key revision.
 */
export function useKeyStatus(baseUrl: string, proxy: string, key: string): KeyStatus | null {
  return useKeyState(baseUrl, proxy, key).status
}

/**
 * What a failed `native_api_key_status` says about the key: `expired` (the
 * 401 for a key past its expiry, which can still be renewed), `rejected`
 * (any other client error: unknown, disabled, malformed), or `unreachable`
 * (network, 5xx, 407/408/429 — nothing learned about the key).
 */
export function keyErrorKind(e: unknown): 'expired' | 'rejected' | 'unreachable' {
  const msg = String(e)
  if (msg.includes('HTTP 401') && msg.includes('expired key')) return 'expired'
  const code = Number(/HTTP (\d{3})/.exec(msg)?.[1] ?? 0)
  return code >= 400 && code < 500 && ![407, 408, 429].includes(code) ? 'rejected' : 'unreachable'
}

/**
 * {@link useKeyStatus} plus what is known when there is no status: the key
 * `expired`, or it is `unverified` (the check couldn't reach the server), and
 * whether the first answer for this key is still pending (`checking`).
 */
export function useKeyState(
  baseUrl: string,
  proxy: string,
  key: string,
): { status: KeyStatus | null; expired: boolean; unverified: boolean; checking: boolean } {
  const [got, setGot] = useState<{
    key: string
    st: KeyStatus | null
    expired: boolean
    unverified: boolean
  } | null>(null)
  const trimmed = key.trim()
  const revision = useKeyRevisionStore((s) => s.revision)
  useEffect(() => {
    if (trimmed === '' || baseUrl.trim() === '') return
    let cancelled = false
    void invoke<KeyStatus>('native_api_key_status', { baseUrl, proxy, key: trimmed })
      .then((st) => {
        if (!cancelled) setGot({ key: trimmed, st, expired: false, unverified: false })
      })
      .catch((e) => {
        if (cancelled) return
        const kind = keyErrorKind(e)
        setGot((prev) => {
          // An unreachable server keeps a status already known for this key.
          const known = kind === 'unreachable' && prev?.key === trimmed ? prev.st : null
          return {
            key: trimmed,
            st: known,
            expired: kind === 'expired',
            unverified: kind === 'unreachable' && known === null,
          }
        })
      })
    return () => {
      cancelled = true
    }
  }, [baseUrl, proxy, trimmed, revision])
  const cur = got !== null && got.key === trimmed ? got : null
  const checking = cur === null && trimmed !== '' && baseUrl.trim() !== ''
  return {
    status: cur?.st ?? null,
    expired: cur?.expired ?? false,
    unverified: cur?.unverified ?? false,
    checking,
  }
}
