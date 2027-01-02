import { beforeEach, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, within } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'

import { AnnouncementsDialog } from '@/components/AnnouncementsDialog'
import { AKAGI_IOS_SHORTCUT_URL } from '@/lib/external'
import { useUiPrefsStore } from '@/stores/uiPrefsStore'
import { Overview } from './Overview'

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: 'en' } }),
}))
vi.mock('qrcode.react', () => ({
  QRCodeSVG: ({ value, title }: { value: string; title: string }) => <img alt={title} src={value} />,
}))

const qr = () => screen.queryByAltText('announcements.entries.akagi_ios.qr_alt')?.getAttribute('src')

beforeEach(() => useUiPrefsStore.setState({ iosCardDismissed: false, akagimsCardDismissed: false }))

it('shows the shortcut as a QR code on the overview until it is dismissed', () => {
  render(<Overview />, { wrapper: MemoryRouter })
  expect(qr()).toBe(AKAGI_IOS_SHORTCUT_URL)
  fireEvent.click(
    screen.getByLabelText('announcements.akagims.card_dismiss: announcements.akagi_ios.card_title'),
  )
  expect(qr()).toBeUndefined()
  // The other card stays.
  screen.getByText('announcements.akagims.card_title')
})

it('opens only its announcement, with the QR code, from the card', () => {
  render(<><AnnouncementsDialog /><Overview /></>, { wrapper: MemoryRouter })
  fireEvent.click(screen.getByText('announcements.akagi_ios.details'))
  const dialog = within(screen.getByRole('dialog'))
  const qrCode = dialog.getByAltText('announcements.entries.akagi_ios.qr_alt')
  expect(qrCode.getAttribute('src')).toBe(AKAGI_IOS_SHORTCUT_URL)
  dialog.getByText('announcements.entries.akagi_ios.games_desc')
  expect(dialog.getAllByRole('listitem').filter((li) => li.querySelector('[aria-expanded]'))).toHaveLength(1)
})
