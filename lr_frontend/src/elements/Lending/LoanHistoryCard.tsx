import { useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { ClipboardList, ChevronDown, ChevronUp, ChevronLeft, ChevronRight, AlertTriangle, CreditCard } from 'lucide-react'
import type useLoanHistory from '../../functions/Lending/useLoanHistory'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import { lockAndConfirmCollateral, quoteFromPinned, savedLock } from '../../functions/Lending/stellarLock'
import { formatDate, pesos, rate, xlm } from '../../functions/Lending/money'
import { PAYOUT_LABEL, PRODUCT_LABEL, payoutNeedsAttention, type Loan } from '../../functions/Lending/types'
import useCollateralRecord from '../../functions/Lending/useCollateralRecord'
import usePayouts from '../../functions/Lending/usePayouts'
import CollateralRecordCard from './CollateralRecordCard'
import LoanIdentity from './LoanIdentity'
import LoanRecorded from './LoanRecorded'
import LoanReservation from './LoanReservation'
import { CollateralRecordSkeleton, LoanRowsSkeleton, PagerSkeleton } from './Skeleton'

const STATUS_CLS: Record<Loan['status'], string> = {
    pending: 'is-pending',
    active: 'is-active',
    closed: 'is-closed',
    defaulted: 'is-defaulted',
    // Settling a past default, then settled. Neither wears the default's red:
    // one is a live obligation, the other is a resolved one.
    reconciling: 'is-pending',
    reconciled: 'is-closed',
    declined: 'is-declined',
    cancelled: 'is-declined',
}

/**
 * The caller's loans, one page at a time (POST /loans/history) — status,
 * pinned schedule, collateral health for XLM positions, and the resume path
 * for a pending lock that was interrupted. Read-only history; actually
 * paying an installment happens on the Pay page (the "Pay" button below
 * just routes there).
 */
function LoanHistoryCard({ history, lockShown, onChanged }: {
    history: ReturnType<typeof useLoanHistory>
    /** The card above is already showing the new application's steps. */
    lockShown: boolean
    onChanged: () => void
}) {
    const { loans, page, total, totalPages, loading, error, refresh, goToPage, cancelLoan, cancellingId } = history
    const { csrfToken } = useSession()
    const toast = useToast()
    const navigate = useNavigate()
    /** Undefined until a row was opened or closed. */
    const [openRow, setOpenRow] = useState<{ id: string; submitted: string | null } | null>()
    // An application on its way to being paid out opens by itself, so its steps
    // are still there after a reload. Only once: after that it's the member's.
    const applying = loans.find(l => l.status === 'pending' && ['waiting', 'reserved'].includes(l.reservation?.state ?? ''))
    if (openRow === undefined && applying && !lockShown) {
        setOpenRow({ id: applying.id, submitted: null })
    }
    const [lockingId, setLockingId] = useState<string | null>(null)
    /** The application whose cancellation is being confirmed. Cancelling gives
     *  the borrower's deposit back but ends the application for good, so it
     *  asks first — the same one-step confirm a default gets in the console. */
    const [confirmCancel, setConfirmCancel] = useState<Loan | null>(null)
    /** The open row's custody record, fetched only when it's actually opened.
     *
     *  Keyed off the POSITION, not the product. Since the 50% rule a guarantor
     *  loan can carry part of the borrower's own half in coins, and that
     *  position has transaction hashes and price evidence exactly like a pure
     *  collateral loan's — gating on the product meant a guarantor borrower
     *  could lock XLM on chain and then never be shown a single record of it.
     *  The engine's own query fixed this same mistake (`loans.rs`), and the
     *  render below has always keyed off `loan.collateral`; only the fetch
     *  was still asking the wrong question. */
    const openLoan = loans.find(l => l.id === openRow?.id)
    const custody = useCollateralRecord(openLoan?.collateral ? openLoan.id : null)
    const { forLoan } = usePayouts()

    const resumeLock = async (loan: Loan, submitted: string | null) => {
        if (!loan.collateral) return
        if (loan.status !== 'pending' && !submitted) return
        // Resuming submits the quote pinned when the loan was applied for,
        // never a fresh one — the position is priced once, at issuance. If
        // XLM has since moved outside the vault's band, the contract refuses
        // and says so, which is the fail-closed behaviour, not a bug.
        const quote = quoteFromPinned(loan.collateral)
        if (!quote) {
            toast.error('This application has no checkable price on it — apply again to get a fresh quote')
            return
        }
        setLockingId(loan.id)
        try {
            const result = await lockAndConfirmCollateral({
                contractId: loan.collateral.contract_id,
                walletAddress: loan.collateral.wallet_address,
                loanId: loan.id,
                stroops: loan.collateral.required_stroops,
                // The position's own figure, not the loan's principal — see
                // `collateral.principal_centavos` (034). They are the same
                // number on an xlm_collateral loan and deliberately different
                // on a guarantor one.
                principalCentavos: loan.collateral.principal_centavos,
                quote,
                verifiedHash: loan.collateral.lock_tx_hash,
                submittedHash: submitted,
                reserved: !!loan.reservation,
                csrfToken,
            })
            if (!('error' in result) || result.failedOnChain) {
                setOpenRow(row => row?.id === loan.id ? { ...row, submitted: null } : row)
            }
            if ('error' in result) {
                toast.error(result.error)
                return
            }
            toast.success(result.message)
            // The record just gained a lock transaction — drop the cached
            // copy so reopening the row reads the new one.
            custody.invalidate(loan.id)
            await refresh()
            onChanged()
        } finally {
            setLockingId(null)
        }
    }

    return (
        <section className='lending-card lending-card-loans'>
            <div className='lending-card-head'>
                <span className='lending-card-icon is-accent'><ClipboardList /></span>
                <h2>Your loans</h2>
            </div>

            {loading ? (
                <>
                    <ul className='lending-loans' aria-hidden='true'>
                        <LoanRowsSkeleton />
                    </ul>
                    {totalPages > 1 && <PagerSkeleton />}
                </>
            ) : error ? (
                <p className='lending-muted'>Couldn’t load your loans. Please try again later.</p>
            ) : total === 0 ? (
                <p className='lending-muted'>No loans yet — when you borrow, the full repayment schedule shows up here.</p>
            ) : (
                <>
                    <ul className='lending-loans'>
                        {loans.map(loan => {
                            const open = openRow?.id === loan.id
                            const submitted = loan.collateral?.lock_tx_hash
                                ?? (open ? openRow.submitted : null)
                                ?? savedLock(loan.id, loan.collateral?.contract_id ?? '')
                            // With a loan registry, a first lock waits until it
                            // has taken the loan. One already sent is never held up.
                            const mayLock = !loan.reservation || loan.reservation.state === 'reserved'
                            const lockSoon = loan.status === 'pending' && loan.collateral?.status === 'pending'
                                && loan.reservation?.state === 'waiting' && !submitted
                            const awaitingLock = !!loan.collateral && (
                                (loan.status === 'pending' && ((loan.collateral.status === 'pending' && mayLock) || !!submitted))
                                || (['cancelled', 'declined'].includes(loan.status) && !!submitted && !loan.collateral.lock_tx_hash)
                            )
                            return (
                                <li key={loan.id} className='lending-loan'>
                                    <button
                                        type='button'
                                        className='lending-loan-summary'
                                        aria-expanded={open}
                                        onClick={() => setOpenRow(open ? null : { id: loan.id, submitted })}
                                    >
                                        <div className='lending-loan-title'>
                                            <b>{pesos(loan.principal)}</b>
                                            <span>{PRODUCT_LABEL[loan.product]} · {rate(loan.rate_bps)} · {loan.term_months} mo</span>
                                        </div>
                                        <span className={`lending-loan-status ${STATUS_CLS[loan.status]}`}>{loan.status}</span>
                                        {open ? <ChevronUp aria-hidden='true' /> : <ChevronDown aria-hidden='true' />}
                                    </button>

                                    {open && (
                                        <div className='lending-loan-detail'>
                                            {loan.status === 'active' && (
                                                <p className='lending-muted'>
                                                    Outstanding principal: <b>{pesos(loan.principal_outstanding)}</b>
                                                    {loan.disbursed_at && <> · disbursed {formatDate(loan.disbursed_at)}</>}
                                                </p>
                                            )}
                                            <LoanIdentity hash={loan.member_hash} />
                                            <LoanReservation loan={loan} submitted={submitted} />
                                            <LoanRecorded recorded={loan.recorded} />

                                            {/* The proceeds. Disbursement credits them to the
                                                member's pool balance; they take the money out
                                                with an ordinary withdrawal. A loan paid out the
                                                old way still shows how that payout went. */}
                                            {loan.status === 'active' && (() => {
                                                const payout = forLoan(loan.id)
                                                if (!payout) {
                                                    return (
                                                        <p className='lending-muted'>
                                                            The {pesos(loan.principal)} was added to your pool balance.{' '}
                                                            <Link to='/lending' state={{ tab: 'withdraw' }} className='lending-text-link'>
                                                                Withdraw it on the Lend page
                                                            </Link>.
                                                        </p>
                                                    )
                                                }
                                                return (
                                                    <p className={`lending-muted${payoutNeedsAttention(payout) ? ' lending-liquidation' : ''}`}>
                                                        {payoutNeedsAttention(payout) && <AlertTriangle />}
                                                        {PAYOUT_LABEL[payout.status]}
                                                        {payout.status === 'paid' && payout.settled_at !== null && (
                                                            <> on {formatDate(payout.settled_at)}</>
                                                        )}
                                                        {payout.note && <> — {payout.note}</>}
                                                    </p>
                                                )
                                            })()}

                                            {/* The full custody record replaces the one-line
                                                summary once it loads: same numbers, plus the
                                                transaction hashes and the feeds behind the
                                                price. The line stays as the fallback for a
                                                record that couldn't be fetched. */}
                                            {loan.collateral && (
                                                custody.record && custody.record.loan_id === loan.id ? (
                                                    <CollateralRecordCard record={custody.record} />
                                                ) : custody.loading ? (
                                                    <CollateralRecordSkeleton />
                                                ) : (
                                                    <p className={`lending-muted${loan.collateral.liquidatable ? ' lending-liquidation' : ''}`}>
                                                        {loan.collateral.liquidatable && <AlertTriangle />}
                                                        Collateral: {xlm(loan.collateral.locked_stroops || loan.collateral.required_stroops)} ({loan.collateral.status})
                                                        {loan.collateral.health_pct !== null && <> · health {loan.collateral.health_pct}%</>}
                                                        {loan.collateral.liquidatable && <> — below the liquidation threshold, top-up is not supported: repay to protect it</>}
                                                    </p>
                                                )
                                            )}

                                            {loan.guarantors.length > 0 && (
                                                <p className='lending-muted'>
                                                    Guarantors: {loan.guarantors.map(g => `${g.username} (${pesos(g.pledge_amount)}, ${g.status})`).join(', ')}
                                                </p>
                                            )}

                                            {(awaitingLock || lockSoon) && (
                                                <button
                                                    type='button'
                                                    className='lending-btn-primary'
                                                    disabled={lockSoon || lockingId === loan.id}
                                                    onClick={() => resumeLock(loan, submitted)}
                                                >
                                                    {lockingId === loan.id ? 'Checking…' : submitted ? 'Resume confirmation' : `Lock ${xlm(loan.collateral?.required_stroops ?? 0)} with Varial`}
                                                </button>
                                            )}

                                            {loan.status === 'pending' && (loan.guarantors.some(g => g.status === 'accepted') ? (
                                                <p className='lending-muted'>A guarantor has accepted. They can withdraw their pledge on the Lend page before funding to close this application.</p>
                                            ) : (
                                                <button
                                                    type='button'
                                                    className='lending-btn'
                                                    disabled={cancellingId === loan.id || lockingId === loan.id}
                                                    onClick={() => setConfirmCancel(loan)}
                                                >
                                                    {cancellingId === loan.id ? 'Cancelling…' : 'Cancel this application'}
                                                </button>
                                            ))}

                                            {loan.schedule.length > 0 && (
                                                <div className='lending-schedule-scroll'>
                                                    <table className='lending-schedule'>
                                                        <thead>
                                                            <tr><th>#</th><th>Due</th><th>Principal</th><th>Interest</th><th>Status</th></tr>
                                                        </thead>
                                                        <tbody>
                                                            {loan.schedule.map(row => (
                                                                <tr key={row.installment} className={row.status === 'paid' ? 'is-paid' : undefined}>
                                                                    <td>{row.installment}</td>
                                                                    <td>{formatDate(row.due_at)}</td>
                                                                    <td>{pesos(row.principal_due)}</td>
                                                                    <td>{pesos(row.interest_due)}</td>
                                                                    <td>{row.status}</td>
                                                                </tr>
                                                            ))}
                                                        </tbody>
                                                    </table>
                                                </div>
                                            )}

                                            {loan.status === 'active' && (
                                                <button
                                                    type='button'
                                                    className='lending-btn-primary lending-loan-pay'
                                                    onClick={() => navigate('/pay')}
                                                >
                                                    <CreditCard aria-hidden='true' /> Pay this loan
                                                </button>
                                            )}
                                        </div>
                                    )}
                                </li>
                            )
                        })}
                    </ul>

                    {totalPages > 1 && (
                        <div className='lending-pager'>
                            <button
                                type='button'
                                className='lending-pager-btn'
                                aria-label='Previous page'
                                disabled={page <= 1}
                                onClick={() => goToPage(page - 1)}
                            >
                                <ChevronLeft />
                            </button>
                            <span className='lending-muted'>Page {page} of {totalPages}</span>
                            <button
                                type='button'
                                className='lending-pager-btn'
                                aria-label='Next page'
                                disabled={page >= totalPages}
                                onClick={() => goToPage(page + 1)}
                            >
                                <ChevronRight />
                            </button>
                        </div>
                    )}
                </>
            )}

            {/* Cancelling ends the application for good — there is no un-cancel,
                and reapplying re-prices the loan at whatever XLM is worth then.
                Worth one confirm step, in the same shape the console's default
                modal uses. */}
            {confirmCancel && (
                <div className='admin-default-modal' role='dialog' aria-modal='true' aria-label='Confirm cancellation'>
                    <div className='admin-default-card'>
                        <h3>Cancel this application?</h3>
                        <p className='lending-muted'>
                            Your {pesos(confirmCancel.principal)} application ends and any deposit backing it becomes
                            withdrawable again. Nothing has been disbursed, so there's no effect on your credit score.
                        </p>
                        {confirmCancel.guarantors.length > 0 && (
                            <p className='lending-muted'>
                                Open invitations close. Once a guarantor accepts, only a guarantor can withdraw their pledge to close the application.
                            </p>
                        )}
                        <p className='lending-muted'>
                            Any XLM you already locked stays in the vault until its return is signed. You can apply again afterwards — the new application is priced at the rate on the day,
                            not this one's.
                        </p>
                        <div className='admin-default-actions'>
                            <button
                                type='button'
                                className='lending-btn'
                                disabled={cancellingId !== null}
                                onClick={() => setConfirmCancel(null)}
                            >
                                Keep it
                            </button>
                            <button
                                type='button'
                                className='admin-default-btn is-solid'
                                disabled={cancellingId !== null}
                                onClick={async () => {
                                    const loanId = confirmCancel.id
                                    if (await cancelLoan(loanId)) {
                                        setConfirmCancel(null)
                                        // The deposit just came back — the pool
                                        // card and lot list have to be told.
                                        onChanged()
                                    }
                                }}
                            >
                                {cancellingId !== null ? 'Cancelling…' : 'Cancel application'}
                            </button>
                        </div>
                    </div>
                </div>
            )}
        </section>
    )
}

export default LoanHistoryCard
