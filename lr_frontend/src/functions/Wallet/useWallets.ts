import { useCallback, useEffect, useState } from 'react'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import { CONNECT_CANCELLED, SIGN_CANCELLED, connectVarial, proveWallet, truncateAddress, type WalletAction } from './wallet'
import { apiFetch } from '../apiFetch'

const API = import.meta.env.VITE_API_URL ?? ''

export type Wallet = {
    id: string
    address: string
    label: string | null
    /** "kyc_verified" | "user_added" */
    source: string
    /** "registering" | "active" | "disconnected" */
    status: string
    connected_at: number
    disconnected_at: number | null
    /** Listed in the public lookup under the member hash. */
    public: boolean
}

/** GET /wallets — reads only; `refresh` and the first-load effect apply it. */
async function fetchWallets(signal?: AbortSignal) {
    const res = await apiFetch(`${API}/wallets`, { credentials: 'include', signal })
    if (!res.ok) throw new Error()
    const data = await res.json() as { member_hash?: string | null, wallets: Wallet[] }
    return { memberHash: data.member_hash ?? null, wallets: data.wallets }
}

/**
 * Drives the "Wallets" settings card: loads the caller's wallet list, and
 * exposes connect, disconnect and the public-listing choice. Every change is
 * challenge -> sign -> submit, signed by the wallet it changes. Naming is
 * `use`-prefixed per this repo's React Compiler requirement — a plain
 * function here would have its internal state silently frozen.
 */
export default function useWallets() {
    const { csrfToken } = useSession()
    const toast = useToast()

    const [wallets, setWallets] = useState<Wallet[]>([])
    const [memberHash, setMemberHash] = useState<string | null>(null)
    const [loading, setLoading] = useState(true)
    const [error, setError] = useState(false)
    const [connecting, setConnecting] = useState(false)
    const [disconnectingId, setDisconnectingId] = useState<string | null>(null)
    const [listingId, setListingId] = useState<string | null>(null)

    const authHeaders = useCallback((): HeadersInit => ({
        'Content-Type': 'application/json',
        ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}),
    }), [csrfToken])

    const refresh = useCallback(async () => {
        setLoading(true)
        setError(false)
        try {
            const list = await fetchWallets()
            setWallets(list.wallets)
            setMemberHash(list.memberHash)
        } catch {
            setError(true)
        } finally {
            setLoading(false)
        }
    }, [])

    // First load. The initial state already says "loading", so state is only
    // written once the response is in — never synchronously in the effect.
    useEffect(() => {
        const controller = new AbortController()
        void (async () => {
            try {
                const list = await fetchWallets(controller.signal)
                if (!controller.signal.aborted) {
                    setWallets(list.wallets)
                    setMemberHash(list.memberHash)
                }
            } catch {
                if (!controller.signal.aborted) setError(true)
            } finally {
                if (!controller.signal.aborted) setLoading(false)
            }
        })()
        return () => controller.abort()
    }, [])

    // The address the wallet provider is on. A removal or listing change is
    // signed by the wallet it changes, so the provider must be on that one.
    // Closing the chooser is a choice, not a failure.
    const selectWallet = useCallback(async (expected?: string): Promise<string | null> => {
        const result = await connectVarial()
        if ('error' in result) {
            if (result.error === CONNECT_CANCELLED) toast.info('Wallet selection cancelled. Nothing was changed.')
            else toast.error(result.error)
            return null
        }
        if (expected && result.address !== expected) {
            toast.error(`Switch your wallet to ${truncateAddress(expected)} to sign this change.`)
            return null
        }
        return result.address
    }, [toast])

    // The signed proof for `request`. A declined prompt sends no change. If the
    // engine says the list on screen is out of date, it is read again.
    const prove = useCallback(async (request: WalletAction, address: string) => {
        const proof = await proveWallet(request, address, csrfToken)
        if ('error' in proof) {
            if (proof.error === SIGN_CANCELLED) toast.info('Signature cancelled. Nothing was changed.')
            else toast.error(proof.error)
            if (proof.stale) await refresh()
            return null
        }
        return proof
    }, [csrfToken, refresh, toast])

    const post = useCallback(async (path: string, body: unknown, fallback: string) => {
        const res = await apiFetch(`${API}${path}`, {
            method: 'POST',
            credentials: 'include',
            headers: authHeaders(),
            body: JSON.stringify(body),
        })
        if (!res.ok) throw new Error(await res.text() || fallback)
    }, [authHeaders])

    // The backend never trusts an address unless the wallet just signed a
    // one-time challenge naming this exact change (SEP-0053). Once a change
    // is sent, the list is reloaded either way: after a lost response it
    // shows whether the change took effect. Resolves true once a new address
    // is linked.
    const connectNewWallet = useCallback(async (label: string, publish: boolean): Promise<boolean> => {
        setConnecting(true)
        let sent = false
        try {
            const address = await selectWallet()
            if (!address) return false
            // The provider reports whichever account it was last on, often one
            // that is linked already. There is nothing to sign for that one.
            if (wallets.some(w => w.status === 'active' && w.address === address)) {
                toast.info(`${truncateAddress(address)} is already linked. Switch your wallet to another account first.`)
                return false
            }
            // An unticked box signs no listing choice, so the new link starts private.
            const proof = await prove({ action: 'link', address, ...(publish ? { publish } : {}) }, address)
            if (!proof) return false
            sent = true
            await post('/wallets/connect', { ...proof, address, label: label.trim() || undefined }, 'Unable to connect wallet')
            toast.success(publish ? 'Wallet connected and listed publicly' : 'Wallet connected')
            return true
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Unable to connect wallet')
            return false
        } finally {
            setConnecting(false)
            if (sent) await refresh()
        }
    }, [post, prove, refresh, selectWallet, toast, wallets])

    const disconnectWallet = useCallback(async (wallet: Wallet) => {
        setDisconnectingId(wallet.id)
        let sent = false
        try {
            if (!await selectWallet(wallet.address)) return
            const proof = await prove({ action: 'unlink', wallet_id: wallet.id }, wallet.address)
            if (!proof) return
            sent = true
            await post('/wallets/disconnect', { ...proof, wallet_id: wallet.id }, 'Unable to disconnect wallet')
            toast.success('Wallet disconnected')
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Unable to disconnect wallet')
        } finally {
            setDisconnectingId(null)
            if (sent) await refresh()
        }
    }, [post, prove, refresh, selectWallet, toast])

    const setListing = useCallback(async (wallet: Wallet, publish: boolean) => {
        setListingId(wallet.id)
        let sent = false
        try {
            if (!await selectWallet(wallet.address)) return
            const proof = await prove({ action: 'link', address: wallet.address, publish }, wallet.address)
            if (!proof) return
            sent = true
            await post('/wallets/connect', { ...proof, address: wallet.address }, 'Unable to change the public listing')
            toast.success(publish ? 'Listed publicly' : 'Removed from the public listing')
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Unable to change the public listing')
        } finally {
            setListingId(null)
            if (sent) await refresh()
        }
    }, [post, prove, refresh, selectWallet, toast])

    return {
        wallets, memberHash, loading, error, connecting, disconnectingId, listingId,
        connectNewWallet, disconnectWallet, setListing,
    }
}
