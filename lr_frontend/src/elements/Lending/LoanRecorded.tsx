import { ExternalLink } from 'lucide-react'
import { contractLink, shortId, txLink } from '../../functions/Lending/explorer'
import type { RecordedLoan } from '../../functions/Lending/types'

/**
 * Links to the loan on Stellar. Nothing for a loan that isn't on the contract.
 *
 * For the borrower's own loans and Operations only: the transaction names the
 * borrower's credit identity, which the public loan book never does.
 */
function LoanRecorded({ recorded }: { recorded?: RecordedLoan }) {
    if (!recorded) return null
    return (
        <p className='lending-muted'>
            Recorded on Stellar:{' '}
            <a className='lending-inline-link' href={txLink(recorded.tx_hash)} target='_blank' rel='noreferrer noopener'>
                <span>{shortId(recorded.tx_hash)}</span>
                <ExternalLink aria-hidden='true' />
            </a>
            {' '}·{' '}
            <a className='lending-inline-link' href={contractLink(recorded.contract_id)} target='_blank' rel='noreferrer noopener'>
                <span>View contract</span>
                <ExternalLink aria-hidden='true' />
            </a>
        </p>
    )
}

export default LoanRecorded
