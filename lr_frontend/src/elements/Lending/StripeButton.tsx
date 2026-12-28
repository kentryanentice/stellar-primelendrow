import { ArrowUpRight, CreditCard, Loader2 } from 'lucide-react'
import useStripeCheckout, { type CheckoutPurpose } from '../../functions/Lending/useStripeCheckout'
import { pesos } from '../../functions/Lending/money'

/** Stripe's own mark, white on its brand purple so it reads on both themes. */
const StripeLogo = () => (
    <svg className='lending-stripe-logo' viewBox='0 0 24 24' aria-hidden='true'>
        <rect width='24' height='24' rx='5' fill='#635bff' />
        <path
            fill='#fff'
            transform='translate(4.95 5.04) scale(.58)'
            d='M13.976 9.15c-2.172-.806-3.356-1.426-3.356-2.409 0-.831.683-1.305 1.901-1.305 2.227 0 4.515.858 6.09 1.631l.89-5.494C18.252.975 15.697 0 12.165 0 9.667 0 7.589.654 6.104 1.872 4.56 3.147 3.757 4.992 3.757 7.218c0 4.039 2.467 5.76 6.476 7.219 2.585.92 3.445 1.574 3.445 2.583 0 .98-.84 1.545-2.354 1.545-1.875 0-4.965-.921-6.99-2.109l-.9 5.555C5.175 22.99 8.385 24 11.714 24c2.641 0 4.843-.624 6.328-1.813 1.664-1.305 2.525-3.236 2.525-5.732 0-4.128-2.524-5.851-6.594-7.305h.003z'
        />
    </svg>
)

type StripeButtonProps = {
    /** Whole centavos to apply to the deposit or loan; null disables checkout. */
    amountCentavos: number | null
    /** Grossed-up charge and processing fee, estimated from the engine's policy. */
    estimate: { total: number; fee: number } | null
    purpose: CheckoutPurpose
    /** Required when `purpose` is 'repay'. */
    loanId?: string
}

/**
 * Starts a Stripe payment. The counterpart of PayPalButton, and deliberately
 * much smaller.
 *
 * PayPalButton has to load an SDK, render an iframe, hold the amount in a ref
 * so keystrokes don't tear the iframe down, and create the order in the
 * browser. None of that exists here: the engine creates the Checkout Session —
 * deciding the amount and stamping in who is paying — and this component's
 * whole job is to ask for it and navigate. There is nothing in this file a
 * tampered page could change that would alter what gets charged or credited.
 *
 * The cost is that the member leaves the app to pay. `ManageFundsCard` picks
 * them back up on return.
 */
function StripeButton({ amountCentavos, estimate, purpose, loanId }: StripeButtonProps) {
    const { startCheckout, starting } = useStripeCheckout()
    const quote = amountCentavos && estimate ? { ...estimate, amount: amountCentavos } : null

    return (
        <div className='lending-stripe-checkout'>
            {quote && (
                <div className='lending-stripe-summary'>
                    <h3>Card payment</h3>
                    <dl>
                        <div>
                            <dt>{purpose === 'deposit' ? 'Deposit amount' : 'Loan payment'}</dt>
                            <dd>{pesos(quote.amount)}</dd>
                        </div>
                        <div>
                            <dt>Estimated processing fee</dt>
                            <dd>{pesos(quote.fee)}</dd>
                        </div>
                        <div className='lending-stripe-total'>
                            <dt>Estimated total</dt>
                            <dd>{pesos(quote.total)}</dd>
                        </div>
                    </dl>
                </div>
            )}
            <button
                type='button'
                className='lending-btn-primary lending-stripe-button'
                disabled={!amountCentavos || starting}
                aria-busy={starting}
                onClick={() => {
                    if (!amountCentavos) return
                    void startCheckout(purpose, amountCentavos, loanId)
                }}
            >
                {starting
                    ? <><Loader2 className='settings-wallet-spin' aria-hidden='true' /> Opening secure checkout…</>
                    : <><CreditCard aria-hidden='true' /> <span>Pay by card{quote && <> · {pesos(quote.total)}</>}</span></>}
            </button>
            <p className='lending-stripe-brand'>
                <StripeLogo /> Secure checkout by Stripe <ArrowUpRight aria-hidden='true' />
            </p>
        </div>
    )
}

export default StripeButton
