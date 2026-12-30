import type { Reservation } from '../../functions/Lending/types'

/** What an application is waiting for, or why the loan registry refused it.
 *  Nothing once it is reserved: `LoanRecorded` links to it from then on. */
function LoanReservation({ reservation }: { reservation?: Reservation }) {
    if (!reservation) return null
    if (reservation.message) return <p className='lending-muted'>{reservation.message}</p>
    if (reservation.state !== 'waiting') return null
    return <p className='lending-muted'>Being reserved on Stellar. Nothing is paid out before that’s confirmed.</p>
}

export default LoanReservation
