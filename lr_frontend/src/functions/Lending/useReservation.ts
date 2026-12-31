import { useEffect, useRef, useState } from 'react'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import type { Loan, LoanProgress } from './types'
import { apiFetch } from '../apiFetch'

const API = import.meta.env.VITE_API_URL ?? ''
const SOON_MS = 4_000
const LATER_MS = 15_000
/** How often to ask at the short interval before settling for the long one. */
const SOON_TRIES = 15

/**
 * Follows a new application while the loan registry takes it, and gets it paid
 * out if nothing else is missing (POST /loans/progress does both). It asks once
 * when the page opens and goes on only while the engine says it's waiting.
 * Without a registry no loan has a `reservation`, and this never asks.
 *
 * Returns why a loan that could be paid out hasn't been, if the engine said so.
 * `use`-prefixed per this repo's React Compiler requirement.
 */
export default function useReservation(loan: Loan | null, onChanged: () => void) {
    const { csrfToken } = useSession()
    const toast = useToast()
    const [held, setHeld] = useState<{ loanId: string; reason: string } | null>(null)

    const state = loan?.status === 'pending' ? loan.reservation?.state : undefined
    // What a reply is compared with and handed to, without asking again
    // whenever one of them changes.
    const latest = useRef({ onChanged, toast, state, loan })
    useEffect(() => { latest.current = { onChanged, toast, state, loan } })
    const loanId = loan && (state === 'waiting' || state === 'reserved') ? loan.id : null

    useEffect(() => {
        if (!loanId) return
        let stopped = false
        let timer: number | undefined
        let tries = 0

        const ask = async () => {
            let next: LoanProgress | null = null
            try {
                const res = await apiFetch(`${API}/loans/progress`, {
                    method: 'POST',
                    credentials: 'include',
                    headers: {
                        'Content-Type': 'application/json',
                        ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}),
                    },
                    body: JSON.stringify({ loan_id: loanId }),
                })
                if (res.ok) next = await res.json() as LoanProgress
            } catch {
                // Asked again below: the application itself is safe.
            }
            if (stopped) return

            if (next) {
                setHeld(next.message ? { loanId, reason: next.message } : null)
                if (next.status === 'active') {
                    latest.current.toast.success('Your loan is registered on Stellar and paid out')
                } else if (next.reservation?.state === 'refused' && next.reservation.message) {
                    latest.current.toast.error(next.reservation.message)
                } else if (next.reservation?.state === 'reserved' && latest.current.state === 'waiting' && !next.message) {
                    // It has just been taken, and what's missing isn't the engine's.
                    const { collateral, guarantors } = latest.current.loan ?? {}
                    if (collateral?.status === 'pending' && !collateral.lock_tx_hash) {
                        latest.current.toast.success('Your loan is ready. You can lock your XLM now.')
                    } else if (guarantors?.length) {
                        latest.current.toast.success('Your loan is registered. It’s paid out once your guarantors accept.')
                    }
                }
                // The page shows something else than the engine just said.
                if (next.status !== 'pending' || next.reservation?.state !== latest.current.state) {
                    latest.current.onChanged()
                }
            }
            if (!next || next.waiting) {
                tries += 1
                timer = window.setTimeout(ask, next?.message || tries > SOON_TRIES ? LATER_MS : SOON_MS)
            }
        }
        void ask()
        return () => {
            stopped = true
            window.clearTimeout(timer)
        }
    }, [csrfToken, loanId])

    return held && held.loanId === loanId ? held.reason : null
}
