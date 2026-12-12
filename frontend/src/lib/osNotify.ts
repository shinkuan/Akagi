import { isPermissionGranted, requestPermission, sendNotification } from '@tauri-apps/plugin-notification'
import { toast } from '@/components/ui/sonner'

/** An OS notification and an in-app toast: the OS one can fail without an error. */
export async function osNotify(id: string, title: string, body: string): Promise<void> {
  toast.warning(title, { id, description: body, duration: 30_000 })
  try {
    let granted = await isPermissionGranted()
    if (!granted) granted = (await requestPermission()) === 'granted'
    if (granted) sendNotification({ title, body })
  } catch {
    // The toast above still reaches the user.
  }
}
