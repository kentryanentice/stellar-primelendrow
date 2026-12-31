import { lazy, Suspense, useState } from 'react'
import useLendingPool from '../functions/Lending/useLendingPool'
import useLoanHistory from '../functions/Lending/useLoanHistory'
import useLoans from '../functions/Lending/useLoans'
import useReservation from '../functions/Lending/useReservation'
import useBorrowForm from '../functions/Lending/useBorrowForm'
import { pesosCompact } from '../functions/Lending/money'
import EligibilityCard from '../elements/Lending/EligibilityCard'
import OpenLoanCard from '../elements/Lending/OpenLoanCard'
import { OpenLoanSkeleton } from '../elements/Lending/Skeleton'
import BorrowSkeleton, { BorrowCardSkeleton, LoanHistoryCardSkeleton } from '../elements/Lending/BorrowSkeleton'
import type { PolicyParams } from '../functions/Lending/types'

// Same split as Lending: BorrowCard pulls the wallet kit, LoanHistoryCard is
// lazy alongside it so the page shell paints first.
const BorrowCard = lazy(() => import('../elements/Lending/BorrowCard'))
const LoanHistoryCard = lazy(() => import('../elements/Lending/LoanHistoryCard'))
// Only for an open loan with XLM behind it.
const LoanWalletsCard = lazy(() => import('../elements/Lending/LoanWalletsCard'))
// Only for a finished loan whose XLM is still in the vault.
const CollateralReturnCard = lazy(() => import('../elements/Lending/CollateralReturnCard'))

// Stands in only until GET /pool resolves: useBorrowForm needs a PolicyParams
// shape to initialize (term defaults to its min; validation reads min_loan),
// and hooks can't be called conditionally once data arrives.
const FALLBACK_POLICY: PolicyParams = {
    bands: [],
    deposit_ltv_pct: 0,
    xlm_min_collateral_pct: 0,
    xlm_liquidation_pct: 0,
    guarantor_cap_multiple: 1,
    guarantors_max: 1,
    // The other placeholders are 0 because a zero cap or ratio simply renders
    // nothing useful. This one is a FLOOR, so a zero would read as "you need
    // to cover nothing" for the frame before the real policy lands. It stands
    // in at the value policy actually uses, and is replaced either way.
    borrower_cover_min_pct: 50,
    term_months: { min: 3, max: 12 },
    min_deposit: 0,
    min_loan: 0,
    interest_split: {
        platform: 0,
        reserve: 0,
        depositors: 0,
        risk_band: 0,
        guarantor_cap: 0,
        guarantor_tiers: [],
    },
    deposit_limits: { tiers: [], below_floor_pct: 50 },
    payment_fees: {
        paypal: { receive_bps: 0, receive_fixed: 0, payout_bps: 0, payout_cap: 0 },
        stripe: { receive_bps: 0, receive_fixed: 0, payout_bps: 0, payout_cap: 0 },
    },
}

/**
 * A sticky "Your credit" rail (score, the one loan currently open if any,
 * borrowing history) next to a scrolling column for applying (three
 * products) and browsing loan history. Shares the pool read with the
 * Lending page (GET /pool) since the quote/policy numbers this page shows
 * come from the same engine data — this page just doesn't render the
 * pool/funds/guarantor cards that live over there.
 */
function Borrow() {
    const { data, loading, error, refresh } = useLendingPool()
    const history = useLoanHistory()
    const loans = useLoans()

    // Applying, locking, or resuming a lock can change the pool's badge
    // totals (GET /pool), the paginated history list, and which loan (if
    // any) is open — refresh all three together so nothing on the page
    // disagrees with anything else.
    const handleChanged = () => {
        refresh()
        history.refresh()
        loans.refresh()
    }

    // Counts XLM returns, to remount the history card: it keeps the custody
    // records it has read, and the returned loan's has just gained a movement.
    const [returns, setReturns] = useState(0)
    const handleReturned = () => {
        setReturns(n => n + 1)
        handleChanged()
    }

    // Lifted to the page (not owned inside BorrowCard) so EligibilityCard can
    // read the same live product/quote instead of racing a second debounced
    // quote request of its own.
    const form = useBorrowForm(data?.params.policy ?? FALLBACK_POLICY, handleChanged)

    const openLoan = loans.loans.find(l => ['pending', 'active', 'defaulted', 'reconciling'].includes(l.status)) ?? null

    // Only does anything for a new application on an engine with a loan registry.
    const payoutHeld = useReservation(openLoan, handleChanged)

    // The lock prompt is drawn from the apply response held in memory, which
    // nothing else updates. Once the loan it's for shows up as no longer
    // pending — cancelled from the history card, declined by its guarantors,
    // already funded — the prompt is stale, so it goes as soon as the loan
    // list says so, without a reload.
    const lockLoan = loans.loans.find(l => l.id === form.pendingLock?.loan_id) ?? null
    const lockEnded = lockLoan !== null && lockLoan.status !== 'pending'

    // Older engines return the complete history without aggregate fields.
    const repaidCount = loans.repaid_count ?? loans.loans.filter(l => l.status === 'closed').length
    const borrowedTotal = loans.borrowed_total ?? loans.loans.filter(l => l.disbursed_at !== null).reduce((sum, l) => sum + l.principal, 0)
    const hasLatePayment = loans.loans.some(l => l.schedule.some(row => row.status === 'late'))

    if (loading) {
        return <main className='lending-page'><BorrowSkeleton /></main>
    }

    if (error || !data) {
        return (
            <main className='lending-page'>
                <header className='lending-head'>
                    <p className='lending-eyebrow'>Borrowing</p>
                    <h1>Your credit</h1>
                </header>
                <section className='lending-card'>
                    <p className='lending-muted'>Couldn’t load the lending pool. Please try again later.</p>
                    <button type='button' className='lending-btn' onClick={refresh}>Retry</button>
                </section>
            </main>
        )
    }

    return (
        <main className='lending-page'>
            <header className='lending-head lending-head-with-pill'>
                <div>
                    <p className='lending-eyebrow'>Borrowing</p>
                    <h1>Your credit &amp; loans</h1>
                </div>
                {history.total > 0 && <p className='lending-muted'>{history.total} {history.total === 1 ? 'loan' : 'loans'}</p>}
            </header>

            <div className='lending-borrow-layout'>
                <aside className='lending-borrow-sidebar'>
                    <EligibilityCard data={data} />
                    {loans.loading ? <OpenLoanSkeleton /> : !loans.error && (
                        <>
                            {loans.loans.filter(l => l.collateral?.return_due).map(loan => (
                                <Suspense key={loan.id} fallback={null}>
                                    <CollateralReturnCard loan={loan} onReturned={handleReturned} />
                                </Suspense>
                            ))}
                            <OpenLoanCard loan={openLoan} payoutHeld={payoutHeld} />
                            {openLoan?.collateral && (
                                <Suspense fallback={null}>
                                    <LoanWalletsCard loan={openLoan} />
                                </Suspense>
                            )}
                        </>
                    )}
                    {!loans.loading && !loans.error && loans.loans.length > 0 && (
                        <div className='lending-lifetime-stats'>
                            <span className='lending-stat-label'>Borrowing lifetime stats</span>
                            <div className='lending-lifetime-pills'>
                                <span className='lending-lifetime-pill'>{repaidCount} {repaidCount === 1 ? 'loan' : 'loans'} repaid</span>
                                <span className='lending-lifetime-pill'>{pesosCompact(borrowedTotal)} borrowed</span>
                                <span className={`lending-lifetime-pill${hasLatePayment ? ' is-warn' : ' is-good'}`}>
                                    {hasLatePayment ? 'Overdue installments' : 'No overdue installments'}
                                </span>
                            </div>
                        </div>
                    )}
                </aside>

                <div className='lending-borrow-main'>
                    <Suspense fallback={<BorrowCardSkeleton />}>
                        <BorrowCard data={data} form={form} openLoan={openLoan} lockLoan={lockLoan} lockEnded={lockEnded} />
                    </Suspense>
                    <Suspense fallback={<LoanHistoryCardSkeleton />}>
                        <LoanHistoryCard
                            key={returns}
                            history={history}
                            lockShown={form.pendingLock !== null && !lockEnded}
                            onChanged={handleChanged}
                        />
                    </Suspense>
                </div>
            </div>
        </main>
    )
}

export default Borrow
