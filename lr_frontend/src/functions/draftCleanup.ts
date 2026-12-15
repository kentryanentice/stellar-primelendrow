// Matches the version-one wizard store. Inspect metadata and delete atomically
// so a newly saved draft cannot be removed by an older expiry check.
const lifetime = 24 * 60 * 60 * 1000

export function purgeExpiredDraft(owner?: string, clear = false): Promise<void> {
    return new Promise<void>((resolve, reject) => {
        const request = indexedDB.open('primelendrow-kyc', 1)
        request.onupgradeneeded = () => request.result.createObjectStore('draft')
        request.onerror = () => reject(request.error)
        request.onsuccess = () => {
            const db = request.result
            if (!db.objectStoreNames.contains('draft')) {
                db.close()
                resolve()
                return
            }
            const tx = db.transaction('draft', 'readwrite')
            const store = tx.objectStore('draft')
            tx.oncomplete = () => resolve()
            tx.onabort = () => reject(tx.error)
            if (clear) store.delete('current')
            else {
                const read = store.get('current')
                read.onsuccess = () => {
                    const draft = read.result
                    if (!draft) return
                    const age = Date.now() - draft.savedAt
                    if ((owner && owner !== draft.userId) || !Number.isFinite(age) || age < 0 || age >= lifetime) {
                        store.delete('current')
                    }
                }
            }
            db.close()
        }
    }).catch(() => undefined)
}

export const clearKycDraft = () => purgeExpiredDraft(undefined, true)
