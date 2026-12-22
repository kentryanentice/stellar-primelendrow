import { useState } from 'react'
import { Coins, RefreshCw, Users } from 'lucide-react'
import useAdminLending from '../functions/Admin/useAdminLending'
import useAdminInterest from '../functions/Admin/useAdminInterest'
import LoansPanel from '../elements/Admin/LoansPanel'
import InterestPanel from '../elements/Admin/InterestPanel'

type Section = 'loans' | 'interest'

/**
 * Two consoles behind one header. The interest history sits beside the loan
 * book rather than inside it: it is read-only and pool-wide (one payment
 * reaches every depositor), while the loan book is per loan and holds the
 * controls that move money.
 *
 * Identity verification has no console: enrollment is automated and
 * confirmed on the Testnet registry, so there is nothing to approve by hand.
 */
function Admin() {
    const lending = useAdminLending()
    const interest = useAdminInterest()

    const [section, setSection] = useState<Section>('loans')
    const onInterest = section === 'interest'
    const busy = onInterest ? interest.loading : lending.loading

    return (
        <main className='admin-page'>
            <header className='admin-head'>
                <div>
                    <h1>{onInterest ? 'Interest history' : 'Lending operations'}</h1>
                    <p>
                        {onInterest
                            ? 'Every repayment’s interest: who received it, how much, and why.'
                            : 'The loan book, defaults, and the vault movements waiting for your key.'}
                    </p>
                    {onInterest ? (
                        <span className='admin-pending-pill'>
                            <Coins /> {interest.total} {interest.total === 1 ? 'repayment' : 'repayments'}
                        </span>
                    ) : (
                        <span className='admin-pending-pill'>
                            <Users /> {lending.total} {lending.total === 1 ? 'loan' : 'loans'}
                            {lending.actions.length > 0 && ` · ${lending.actions.length} awaiting signature`}
                        </span>
                    )}
                </div>
                <button
                    type='button'
                    className='admin-refresh'
                    onClick={() => (onInterest ? void interest.refresh() : void lending.refresh())}
                    disabled={busy}
                >
                    <RefreshCw className={busy ? 'is-spinning' : ''} /> Refresh
                </button>
            </header>

            <div className='admin-sections'>
                <button
                    type='button'
                    className={`lending-tab${!onInterest ? ' is-active' : ''}`}
                    onClick={() => setSection('loans')}
                >
                    Lending
                </button>
                <button
                    type='button'
                    className={`lending-tab${onInterest ? ' is-active' : ''}`}
                    onClick={() => setSection('interest')}
                >
                    Interest
                </button>
            </div>

            {onInterest ? <InterestPanel interest={interest} /> : <LoansPanel lending={lending} />}
        </main>
    )
}

export default Admin
