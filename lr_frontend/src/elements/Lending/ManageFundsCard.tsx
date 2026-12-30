import { useEffect, useRef, useState } from 'react'
import { useLocation } from 'react-router-dom'
import { AlertTriangle, Lock } from 'lucide-react'
import useMyFunds from '../../functions/Lending/useMyFunds'
import usePayouts from '../../functions/Lending/usePayouts'
import useStripeCheckout, { stripeCheckoutResult } from '../../functions/Lending/useStripeCheckout'
import { useToast } from '../../providers/useToast'
import { formatDate, parsePesoInput, pesos, pesosCompact } from '../../functions/Lending/money'
import { grossUp, payoutFee } from '../../functions/Lending/fees'
import { PAYOUT_LABEL, payoutNeedsAttention, type PoolResponse } from '../../functions/Lending/types'
import PayPalButton from './PayPalButton'
import StripeButton from './StripeButton'

type Tab = 'deposit' | 'withdraw'

/** How many past withdrawals the rail keeps in view — enough to see the one
 *  just requested and the couple before it, without turning the sidebar into
 *  a second ledger (that's YourDepositsCard's job). */
const RECENT_WITHDRAWALS = 3

/**
 * The sidebar money rail: the caller's balance at a glance (withdrawable /
 * locked / total deposited), then one active form at a time — a Deposit tab
 * and a Withdraw tab, rather than both forms shown together — so there's
 * always exactly one clear action in front of the user. The lot-by-lot
 * breakdown lives in its own card in the main column (YourDepositsCard);
 * this card only answers "what can I do with my money right now."
 *
 * Withdrawing is the Borrow page's payout flow, not a form of its own: the
 * request creates a tracked PayPal transfer (usePayouts) and the states it can
 * be in — queued, sent, waiting to be accepted, came back — are shown here
 * with the same words LoanHistoryCard uses for loan proceeds. A withdrawal is
 * a promise the engine keeps retrying, so a toast alone would be lying by
 * omission about where the money is.
 */
function ManageFundsCard({ data, onChanged }: { data: PoolResponse; onChanged: () => void }) {
    const { me, params } = data
    const { confirmDeposit, confirming } = useMyFunds(onChanged)
    const { requestWithdrawal, withdrawing, withdrawals } = usePayouts()
    // For the return trip of a card payment: a cancelled one releases its hold
    // on the deposit limit instead of waiting out the hour.
    const { cancelCheckout } = useStripeCheckout()
    const toast = useToast()

    // Coming back from Stripe Checkout. Unlike PayPal — where approval happens
    // in an iframe and `onApprove` fires without the page ever unloading — a
    // Stripe deposit is confirmed on page *load*, because the member has been
    // away paying on stripe.com. `stripeCheckoutResult` consumes the query
    // parameter on its first read, so React's development double-invoke can't
    // submit the same session twice.
    useEffect(() => {
        const result = stripeCheckoutResult()
        if (!result) return
        if ('cancelled' in result) {
            // Release the hold the started payment had on their deposit limit,
            // rather than leaving it until it times out.
            void cancelCheckout('deposit')
            toast.error('Payment cancelled — nothing was charged')
            return
        }
        void confirmDeposit({ session_id: result.sessionId })
    }, [cancelCheckout, confirmDeposit, toast])

    // A link to withdraw (LoanHistoryCard) opens that tab and brings it into
    // view: the pool's figures sit above this card, further down on a phone.
    const { state } = useLocation()
    const toWithdraw = (state as { tab?: Tab } | null)?.tab === 'withdraw'
    const tabs = useRef<HTMLDivElement>(null)
    useEffect(() => {
        if (toWithdraw) tabs.current?.scrollIntoView({ block: 'center' })
    }, [toWithdraw])

    const [tab, setTab] = useState<Tab>(toWithdraw ? 'withdraw' : 'deposit')
    const [depositInput, setDepositInput] = useState('')
    const [withdrawInput, setWithdrawInput] = useState('')

    const depositCentavos = parsePesoInput(depositInput)
    const withdrawCentavos = parsePesoInput(withdrawInput)
    const depositTooSmall = depositCentavos !== null && depositCentavos < params.policy.min_deposit
    // The engine's number (042): the tightest of the per-deposit, 24-hour,
    // 30-day and balance limits for this member's score tier. It refuses
    // anything larger when the payment is started; this only says so first.
    const limits = me.deposit_limits ?? null
    const depositTooBig = limits !== null && depositCentavos !== null && depositCentavos > limits.allowance
    const depositBlocked = depositTooSmall || depositTooBig
    const withdrawTooBig = withdrawCentavos !== null && withdrawCentavos > me.available
    // The engine's floor is the deposit minimum, with the one exception it
    // makes too: the whole available balance can always go, however small.
    const minWithdrawal = params.policy.min_deposit
    const withdrawTooSmall =
        withdrawCentavos !== null && withdrawCentavos < minWithdrawal && withdrawCentavos !== me.available
    const withdrawBlocked = withdrawTooBig || withdrawTooSmall
    // Fee estimates (engine 043, 049), from policy. A deposit adds the fee to
    // what's charged so the member is credited exactly what they typed — the
    // same way a repayment does. A withdrawal is the other way round: its fee
    // comes out of the claim, so the pool pays exactly what was asked for.
    // `?.` so an older engine just shows no fee line.
    const fees = params.policy.payment_fees ?? null
    const depositFees = fees && depositCentavos && !depositBlocked
        ? { paypal: grossUp(depositCentavos, fees.paypal), card: grossUp(depositCentavos, fees.stripe) }
        : null
    const withdrawFee = fees && withdrawCentavos && !withdrawBlocked ? payoutFee(withdrawCentavos, fees.paypal) : null

    const locked = me.lent + me.collateral + me.pledged
    const totalDeposited = me.deposits_total ?? (me.available + locked - me.proceeds)

    return (
        <section className='lending-card lending-card-funds'>
            <div className='lending-rail-balance'>
                <span className='lending-stat-label'>Your balance</span>
                <div className='lending-rail-balance-row'>
                    <span className='lending-rail-balance-value'>{pesos(me.available)}</span>
                    <span className='lending-muted'>withdrawable</span>
                </div>
            </div>

            <div className='lending-rail-secondary'>
                <div>
                    <span className='lending-muted'>Locked in loans</span>
                    <span>{pesos(locked)}</span>
                </div>
                <div>
                    <span className='lending-muted'>Total deposited</span>
                    <span>{pesos(totalDeposited)}</span>
                </div>
            </div>

            {(me.proceeds_total ?? me.proceeds) > 0 && (
                <p className='lending-muted'>Loan proceeds are separate from deposits.
                    {' '}{pesos(me.proceeds)} is included in your withdrawable balance.</p>
            )}

            {locked > 0 && (
                <p className='lending-muted lending-locked-breakdown'>
                    <Lock />
                    {me.lent > 0 && <>Funding loans {pesosCompact(me.lent)}</>}
                    {me.lent > 0 && (me.collateral > 0 || me.pledged > 0) && ' · '}
                    {me.collateral > 0 && <>Backing my loan {pesosCompact(me.collateral)}</>}
                    {me.collateral > 0 && me.pledged > 0 && ' · '}
                    {me.pledged > 0 && <>Pledged {pesosCompact(me.pledged)}</>}
                </p>
            )}

            <div className='lending-tab-group' ref={tabs}>
                <button type='button' className={`lending-tab${tab === 'deposit' ? ' is-active' : ''}`} onClick={() => setTab('deposit')}>
                    Deposit
                </button>
                <button type='button' className={`lending-tab${tab === 'withdraw' ? ' is-active' : ''}`} onClick={() => setTab('withdraw')}>
                    Withdraw
                </button>
            </div>

            {tab === 'deposit' ? (
                <div className='lending-rail-form'>
                    <div className='lending-rail-input'>
                        <span>₱</span>
                        <input
                            inputMode='decimal'
                            placeholder='0.00'
                            value={depositInput}
                            onChange={e => setDepositInput(e.target.value)}
                            disabled={confirming}
                            aria-label='Deposit amount'
                        />
                    </div>
                    {depositTooSmall ? (
                        <p className='lending-field-error'>Minimum deposit is {pesos(params.policy.min_deposit)}.</p>
                    ) : depositTooBig && limits ? (
                        <p className='lending-field-error'>
                            {limits.allowance > 0
                                ? `You can deposit up to ${pesos(limits.allowance)} right now.`
                                : 'You’ve reached your deposit limit for now.'}
                        </p>
                    ) : (
                        <p className='lending-muted'>Minimum {pesos(params.policy.min_deposit)} · funds are lent out as borrowers request</p>
                    )}
                    {limits && (
                        <p className='lending-muted lending-deposit-limits'>
                            Up to <b>{pesos(limits.allowance)}</b> now · {pesosCompact(Math.max(0, limits.limits.daily - limits.used_24h))} left today
                            {' '}· {pesosCompact(Math.max(0, limits.limits.monthly - limits.used_30d))} left this month
                            {' '}· balance cap {pesosCompact(limits.limits.max_balance)}
                        </p>
                    )}
                    {(params.paypal_ready || !params.stripe_ready) && (
                        <>
                            {params.paypal_ready && depositFees && (
                                <p className='lending-muted lending-fee-note'>
                                    PayPal total <b>{pesos(depositFees.paypal.total)}</b> · estimated fee {pesos(depositFees.paypal.fee)}
                                </p>
                            )}
                            <PayPalButton
                                amountCentavos={depositBlocked ? null : depositCentavos}
                                purpose='deposit'
                                onApproved={orderId => {
                                    setDepositInput('')
                                    return confirmDeposit({ order_id: orderId })
                                }}
                            />
                        </>
                    )}
                    {/* A second way to pay into the same pool, on Stripe's own
                        page. Hidden when the engine has no Stripe key. */}
                    {params.stripe_ready && (
                        <StripeButton
                            amountCentavos={depositBlocked || confirming ? null : depositCentavos}
                            estimate={depositFees?.card ?? null}
                            purpose='deposit'
                        />
                    )}
                    {confirming && <p className='lending-muted'>Confirming your deposit…</p>}
                </div>
            ) : (
                <div className='lending-rail-form'>
                    <div className='lending-rail-input'>
                        <span>₱</span>
                        <input
                            inputMode='decimal'
                            placeholder='0.00'
                            value={withdrawInput}
                            onChange={e => setWithdrawInput(e.target.value)}
                            disabled={withdrawing}
                            aria-label='Withdraw amount'
                        />
                        <button
                            type='button'
                            className='lending-rail-max'
                            disabled={withdrawing || me.available <= 0}
                            onClick={() => setWithdrawInput((me.available / 100).toFixed(2))}
                        >
                            Max
                        </button>
                    </div>
                    {withdrawTooBig ? (
                        <p className='lending-field-error'>Only {pesos(me.available)} of your deposit is withdrawable right now.</p>
                    ) : withdrawTooSmall ? (
                        <p className='lending-field-error'>
                            Minimum withdrawal is {pesos(minWithdrawal)}, or your whole balance if it’s less.
                        </p>
                    ) : (
                        <p className='lending-muted'>
                            Up to {pesos(me.available)} available now
                            {me.available >= minWithdrawal && <> · minimum {pesos(minWithdrawal)}</>}
                            {' '}· sent to your connected PayPal
                        </p>
                    )}
                    {withdrawFee !== null && withdrawCentavos && (
                        <p className='lending-muted lending-fee-note'>
                            PayPal payout fee {pesos(withdrawFee)} · you receive <b>{pesos(withdrawCentavos - withdrawFee)}</b>
                        </p>
                    )}
                    <button
                        type='button'
                        className='lending-btn-primary lending-btn-withdraw'
                        disabled={!withdrawCentavos || withdrawBlocked || withdrawing}
                        onClick={async () => {
                            if (!withdrawCentavos) return
                            if (!await requestWithdrawal(withdrawCentavos)) return
                            setWithdrawInput('')
                            // The lots are gone and the balance has moved —
                            // the pool card and the lot list have to be told.
                            onChanged()
                        }}
                    >
                        {withdrawing
                            ? 'Sending to PayPal…'
                            : withdrawCentavos && !withdrawBlocked
                                ? `Send ${pesos(withdrawCentavos)} to my PayPal`
                                : 'Send to my PayPal'}
                    </button>

                    {/* Where the money actually got to. The engine owns a
                        withdrawal from the moment it answers — it retries what
                        PayPal never received — so this list, not the toast, is
                        the truth about a transfer. */}
                    {withdrawals.length > 0 && (
                        <div className='lending-rail-payouts'>
                            <span className='lending-stat-label'>Recent withdrawals</span>
                            {withdrawals.slice(0, RECENT_WITHDRAWALS).map(payout => (
                                <p
                                    key={payout.id}
                                    className={`lending-muted${payoutNeedsAttention(payout) ? ' lending-liquidation' : ''}`}
                                >
                                    {payoutNeedsAttention(payout) && <AlertTriangle />}
                                    <b>{pesos(payout.sent ?? payout.amount)}</b>
                                    {payout.fee > 0 && <> (after {pesos(payout.fee)} fee)</>}
                                    {' '}· {PAYOUT_LABEL[payout.status]}
                                    {payout.status === 'paid' && payout.settled_at !== null && (
                                        <> on {formatDate(payout.settled_at)}</>
                                    )}
                                    {payout.note && <> — {payout.note}</>}
                                </p>
                            ))}
                        </div>
                    )}
                </div>
            )}
        </section>
    )
}

export default ManageFundsCard
