import type { Loan } from '../../functions/Lending/types'
import LoanSteps from './LoanSteps'

/** How far an application is, or why the loan registry refused it. Nothing once
 *  it is paid out or over: `LoanRecorded` links to it from then on. */
function LoanReservation({ loan, submitted }: {
    loan: Loan
    /** A lock transaction that was sent and may not be confirmed yet. */
    submitted: string | null
}) {
    const { reservation, collateral, guarantors } = loan
    if (!reservation) return null
    const applying = loan.status === 'pending' && (reservation.state === 'waiting' || reservation.state === 'reserved')
    if (!applying && !(loan.status === 'declined' && reservation.state === 'refused')) {
        return reservation.message ? <p className='lending-muted'>{reservation.message}</p> : null
    }
    return (
        <LoanSteps
            reservation={reservation}
            lock={!collateral ? undefined : collateral.status === 'locked' ? 'done' : submitted ? 'sent' : 'open'}
            guarantors={guarantors.length === 0 ? undefined : guarantors.every(g => g.status === 'accepted') ? 'done' : 'open'}
            since={loan.created_at}
            // Once a guarantor has accepted, only they can close it.
            cancel={guarantors.some(g => g.status === 'accepted') ? 'You can keep waiting.' : 'You can keep waiting or cancel.'}
        />
    )
}

export default LoanReservation
