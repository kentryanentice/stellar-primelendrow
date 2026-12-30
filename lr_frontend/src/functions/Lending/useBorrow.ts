import { useCallback, useEffect, useRef, useState } from 'react'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import { lockAndConfirmCollateral, quoteFromPinned } from './stellarLock'
import type { ApplyResponse, Product, QuoteResponse } from './types'
import { apiFetch } from '../apiFetch'

const API = import.meta.env.VITE_API_URL ?? ''
/** How long after the last keystroke before asking the engine for a quote. */
const QUOTE_DEBOUNCE_MS = 350

export type GuarantorAsk = { username: string; pledge_amount: number }

/**
 * The borrow flow: live engine quotes while the form is edited, the apply
 * POST (intent only — product, amount, term, invitees; the engine prices and
 * gates), and the XLM lock-then-confirm continuation for collateral loans.
 * `use`-prefixed per this repo's React Compiler requirement.
 */
export default function useBorrow(onChanged: () => void) {
    const { csrfToken } = useSession()
    const toast = useToast()

    const [quote, setQuote] = useState<QuoteResponse | null>(null)
    const [quoting, setQuoting] = useState(false)
    const [applying, setApplying] = useState(false)
    /** A just-applied XLM loan waiting on its on-chain lock. */
    const [pendingLock, setPendingLock] = useState<(ApplyResponse & { walletId: string }) | null>(null)
    const [locking, setLocking] = useState(false)
    const generation = useRef(0)
    const debounceTimer = useRef<number | undefined>(undefined)

    const authHeaders = useCallback((): HeadersInit => ({
        'Content-Type': 'application/json',
        ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}),
    }), [csrfToken])

    useEffect(() => () => {
        generation.current++
        if (debounceTimer.current) window.clearTimeout(debounceTimer.current)
    }, [])

    /** Debounced: the engine's numbers replace whatever the screen showed. */
    const requestQuote = useCallback((product: Product, amountCentavos: number | null, termMonths: number, xlmCover: number) => {
        const current = ++generation.current
        setQuote(null)
        setQuoting(true)
        if (debounceTimer.current) window.clearTimeout(debounceTimer.current)
        debounceTimer.current = window.setTimeout(async () => {
            try {
                const params = new URLSearchParams({ product, term_months: String(termMonths) })
                if (xlmCover > 0) params.set('xlm_cover', String(xlmCover))
                if (amountCentavos) params.set('amount', String(amountCentavos))
                const res = await apiFetch(`${API}/loans/quote?${params}`, { credentials: 'include' })
                if (!res.ok) throw new Error()
                const next = await res.json() as QuoteResponse
                if (current === generation.current) setQuote(next)
            } catch {
                if (current === generation.current) setQuote(null)
            } finally {
                if (current === generation.current) setQuoting(false)
            }
        }, QUOTE_DEBOUNCE_MS)
    }, [])

    const apply = useCallback(async (input: {
        consent: { accepted: true; policy_id: number; rate_bps: number; deposit_hold: number; stroops: number }
        product: Product
        amount: number
        term_months: number
        wallet_id?: string
        guarantors?: GuarantorAsk[]
        /** guarantor: how much of the borrower's own half each leg carries.
         *  Intent only — the engine settles it against the policy floor and
         *  derives the stroops itself. */
        deposit_cover?: number
        xlm_cover?: number
    }) => {
        setApplying(true)
        try {
            const res = await apiFetch(`${API}/loans/apply`, {
                method: 'POST',
                credentials: 'include',
                headers: authHeaders(),
                body: JSON.stringify(input),
            })
            if (!res.ok) throw new Error(await res.text() || 'Unable to submit your application')
            const data = await res.json() as ApplyResponse
            toast.success(data.message)
            // Keyed off the response, not the product: since the 50% rule a
            // guarantor loan can carry part of the borrower's own half in
            // coins, and that leg needs the same lock step. The engine says
            // whether there is one by returning a requirement.
            if (data.required_stroops && data.collateral_contract && input.wallet_id) {
                setPendingLock({ ...data, walletId: input.wallet_id })
            }
            onChanged()
            return data
        } catch (err) {
            toast.error(err instanceof Error ? err.message : 'Unable to submit your application')
            return null
        } finally {
            setApplying(false)
        }
    }, [authHeaders, onChanged, toast])

    /** The engine verifies the vault evidence before disbursement. */
    const lockAndConfirm = useCallback(async (walletAddress: string) => {
        if (!pendingLock?.required_stroops || !pendingLock.collateral_contract) return
        // The contract will not lock against a rate it can't check, so a
        // quote missing its dollar leg never reaches the wallet.
        const quote = quoteFromPinned(pendingLock)
        if (!quote) {
            toast.error('This application has no checkable price on it — apply again to get a fresh quote')
            return
        }
        setLocking(true)
        try {
            const result = await lockAndConfirmCollateral({
                contractId: pendingLock.collateral_contract,
                walletAddress,
                loanId: pendingLock.loan_id,
                stroops: pendingLock.required_stroops,
                // What the coins stand behind, NOT the loan's principal. On a
                // guarantor loan the coin leg covers only the borrower's share,
                // and the vault measures its 120% against whatever it is told
                // here — pass the principal and it demands 120% of the whole
                // loan from coins sized for half of it, which is refused every
                // time (034).
                principalCentavos: pendingLock.collateral_principal_centavos ?? pendingLock.principal,
                quote,
                reserved: !!pendingLock.reservation,
                csrfToken,
            })
            if ('error' in result) {
                toast.error(result.error)
                return
            }
            toast.success(result.message)
            setPendingLock(null)
            onChanged()
        } finally {
            setLocking(false)
        }
    }, [csrfToken, onChanged, pendingLock, toast])

    return {
        quote, quoting, requestQuote,
        apply, applying,
        pendingLock, setPendingLock, lockAndConfirm, locking,
    }
}
