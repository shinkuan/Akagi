import { create } from 'zustand'

/**
 * Bumped when a renewal or upgrade changes a key's plan or expiry in place.
 * The key string stays the same, so views keyed on it subscribe to this to
 * refetch `GET /v3/key` and `GET /v3/models`.
 */
export const useKeyRevisionStore = create<{ revision: number; bump: () => void }>((set) => ({
  revision: 0,
  bump: () => set((s) => ({ revision: s.revision + 1 })),
}))
