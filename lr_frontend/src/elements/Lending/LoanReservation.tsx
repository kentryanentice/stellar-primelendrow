import { ExternalLink } from 'lucide-react'
import { shortId, txLink } from '../../functions/Lending/explorer'
import type { Reservation } from '../../functions/Lending/types'

/** Where a loan stands with the loan registry. Nothing where there isn't one. */
function LoanReservation({ reservation }: { reservation?: Reservation }) {
    if (!reservation) return null
    if (reservation.message) return <p className='lending-muted'>{reservation.message}</p>
    if (reservation.state === 'waiting') {
        return <p className='lending-muted'>Being reserved on Stellar. Nothing is paid out before that’s confirmed.</p>
    }
    if (!reservation.tx_hash) return null
    return (
        <p className='lending-muted'>
            Reserved on Stellar:{' '}
            <a className='lending-inline-link' href={txLink(reservation.tx_hash)} target='_blank' rel='noreferrer noopener'>
                <span>{shortId(reservation.tx_hash)}</span>
                <ExternalLink aria-hidden='true' />
            </a>
        </p>
    )
}

export default LoanReservation
