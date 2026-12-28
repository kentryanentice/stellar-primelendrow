import { ExternalLink } from 'lucide-react'
import { shortId } from '../../functions/Lending/explorer'
import { publicIdentityPath } from '../../functions/publicIdentity'

/**
 * The credit identity a loan was taken under, linked to its public page.
 *
 * For the borrower's own loans and Operations only. The public loan book never
 * says whose loan it is showing.
 */
function LoanIdentity({ hash }: { hash?: string | null }) {
    // An engine from before 062 doesn't say, so neither does the page.
    if (hash === undefined) return null
    return (
        <p className='lending-muted'>
            {hash ? (
                <>
                    Credit identity:{' '}
                    <a className='lending-inline-link' href={publicIdentityPath(hash)} target='_blank' rel='noreferrer' title={hash}>
                        <span>{shortId(hash)}</span>
                        <ExternalLink aria-hidden='true' />
                    </a>
                </>
            ) : 'No credit identity on this loan'}
        </p>
    )
}

export default LoanIdentity
