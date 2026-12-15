import { useCallback, useEffect, useState } from 'react'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import { formatDate } from './money'
import type { Loan } from './types'
import { apiFetch } from '../apiFetch'

const API = import.meta.env.VITE_API_URL ?? ''

/** GET /loans — reads only; `refresh` and the first-load effect apply it. */
type LoanOverview = { loans: Loan[]; repaid_count?: number; borrowed_total?: number }
async function fetchLoans(signal?: AbortSignal) {
    const res = await apiFetch(`${API}/loans?recent=true`, { credentials: 'include', signal })
    if (!res.ok) throw new Error()
    return await res.json() as LoanOverview
}

/**
 * The reference a borrower presents to say "I paid" — the repayment twin of
 * `DepositRef`. Exactly one of the two, and which one it is names the rail.
 */
export type RepayRef = { order_id: string } | { session_id: string }

/**
 * The caller's loans with their engine-pinned schedules, plus repayment
 * (PayPal order id in, engine allocates interest-then-principal out).
 * `use`-prefixed per this repo's React Compiler requirement.
 *
 * `onRepaid` reloads whatever else a payment changes on the caller's page
 * (pool totals, payment history). It runs alongside this hook's own loan
 * refresh rather than after it, and `repayingId` stays set until both land,
 * so every card updates together instead of one after another.
 */
export default function useLoans(onRepaid?: () => Promise<unknown>) {
    const { csrfToken } = useSession()
    const toast = useToast()

    const [overview, setOverview] = useState<LoanOverview>({ loans: [] })
    const [loading, setLoading] = useState(true)
    const [error, setError] = useState(false)
    const [repayingId, setRepayingId] = useState<string | null>(null)

    const refresh = useCallback(async () => {
        setError(false)
        try {
            setOverview(await fetchLoans())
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
                const loans = await fetchLoans(controller.signal)
                if (!controller.signal.aborted) setOverview(loans)
            } catch {
                if (!controller.signal.aborted) setError(true)
            } finally {
                if (!controller.signal.aborted) setLoading(false)
            }
        })()
        return () => controller.abort()
    }, [])

    /**
     * Applies a verified payment to a loan.
     *
     * Takes the same `PaymentRef` shape the deposit path does — a PayPal order
     * id from the Buttons flow, or a Stripe Checkout Session id from the
     * redirect back. The engine accepts exactly one of the two and asks that
     * provider what was really paid, so which rail it came from changes
     * nothing about how the money is verified.
     */
    const repay = useCallback(async (loanId: string, ref: RepayRef) => {
        setRepayingId(loanId)
        try {
            const res = await apiFetch(`${API}/loans/repay`, {
                method: 'POST',
                credentials: 'include',
                headers: {
                    'Content-Type': 'application/json',
                    ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}),
                },
                body: JSON.stringify({ loan_id: loanId, ...ref }),
            })
            if (!res.ok) throw new Error(await res.text() || 'Unable to apply your payment')
            const data = await res.json() as { message: string; score_rise_at?: number; release_pending?: boolean }
            const review = data.score_rise_at ? ` Score review scheduled for ${formatDate(data.score_rise_at)}.` : ''
            const release = data.release_pending ? ' XLM release is waiting for vault confirmation.' : ''
            toast.success(data.message + review + release)
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Unable to apply your payment')
            setRepayingId(null)
            return false
        }
        // The payment is applied; a failed reload is the reload's own error
        // state to show, never a reason to tell the member the payment failed.
        await Promise.allSettled([refresh(), onRepaid?.()])
        setRepayingId(null)
        return true
    }, [csrfToken, onRepaid, refresh, toast])

    return { ...overview, loading, error, refresh, repay, repayingId }
}
