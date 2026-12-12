import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import type { Payout } from './types'
import { apiFetch } from '../apiFetch'

const API = import.meta.env.VITE_API_URL ?? ''

/** GET /payouts — reads only; `refresh` and the first-load effect apply it. */
async function fetchPayouts(signal?: AbortSignal) {
    const res = await apiFetch(`${API}/payouts`, { credentials: 'include', signal })
    if (!res.ok) throw new Error()
    const data = await res.json() as { payouts: Payout[] }
    return data.payouts
}

/**
 * The member's payouts (GET /payouts), and the two requests that start one:
 * loan proceeds (POST /loans/payout, Borrow page) and a pool withdrawal
 * (POST /pool/withdraw, Lend page). They are the same transfer with different
 * reasons, so they share this hook rather than each owning half a rail.
 *
 * Once a request is sent an interrupted response can leave a committed
 * withdrawal. Keep the original request key for a safe status lookup.
 *
 * `use`-prefixed per this repo's React Compiler requirement.
 */
export default function usePayouts() {
    const { csrfToken, user } = useSession()
    const toast = useToast()

    const [payouts, setPayouts] = useState<Payout[]>([])
    const [loading, setLoading] = useState(true)
    const [withdrawing, setWithdrawing] = useState(false)
    const inFlight = useRef(false)

    const refresh = useCallback(async () => {
        try {
            setPayouts(await fetchPayouts())
        } catch {
            setPayouts([])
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
                const payouts = await fetchPayouts(controller.signal)
                if (!controller.signal.aborted) setPayouts(payouts)
            } catch {
                if (!controller.signal.aborted) setPayouts([])
            } finally {
                if (!controller.signal.aborted) setLoading(false)
            }
        })()
        return () => controller.abort()
    }, [])

    const authHeaders = useCallback((): HeadersInit => ({
        'Content-Type': 'application/json',
        ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}),
    }), [csrfToken])

    /**
     * Takes `centavos` out of the caller's withdrawable deposit and sends it
     * to their PayPal — loan proceeds included, which land in that balance at
     * disbursement. Each account and amount retains its request key across
     * reloads until the response proves the outcome of that attempt.
     */
    const requestWithdrawal = useCallback(async (centavos: number) => {
        if (inFlight.current || !user) return false
        inFlight.current = true
        const storageKey = `plr:withdraw:${user.id}:${centavos}`
        setWithdrawing(true)
        try {
            const requestKey = localStorage.getItem(storageKey) ?? crypto.randomUUID()
            localStorage.setItem(storageKey, requestKey)
            const res = await apiFetch(`${API}/pool/withdraw`, {
                method: 'POST',
                credentials: 'include',
                headers: authHeaders(),
                body: JSON.stringify({ amount: centavos, request_key: requestKey }),
            })
            if (!res.ok) {
                const message = await res.text()
                throw new Error(message || 'Unable to confirm withdrawal. Check payout history.')
            }
            const data = await res.json() as { message?: string; payout?: Payout }
            if (!data.message || !data.payout?.id || data.payout.amount !== centavos) throw new Error('Withdrawal status unknown. Check payout history.')
            localStorage.removeItem(storageKey)
            toast.success(data.message)
            await refresh()
            return true
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Unable to withdraw')
            return false
        } finally {
            inFlight.current = false
            setWithdrawing(false)
        }
    }, [authHeaders, refresh, toast, user])

    /** The payout for one loan, if the member has already asked for it. */
    const forLoan = useCallback(
        (loanId: string) => payouts.find(p => p.loan_id === loanId) ?? null,
        [payouts],
    )

    /** Withdrawals only, newest first (the engine already orders the list). */
    const withdrawals = useMemo(
        () => payouts.filter(p => p.kind === 'deposit_withdrawal'),
        [payouts],
    )

    return {
        payouts, loading, refresh,
        forLoan,
        requestWithdrawal, withdrawing, withdrawals,
    }
}
