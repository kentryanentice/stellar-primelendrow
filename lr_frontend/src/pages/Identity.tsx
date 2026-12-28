import { Link, useParams } from 'react-router-dom'
import { ExternalLink, Fingerprint, Wallet as WalletIcon } from 'lucide-react'
import Theme from '../elements/Theme'
import { SkeletonBone } from '../elements/Lending/Skeleton'
import { loanRef } from '../elements/Records/recordLabels'
import { shortId } from '../functions/Lending/explorer'
import { formatDateTime } from '../functions/Lending/money'
import {
    testnetAccountLink,
    testnetContractLink,
    testnetTxLink,
    usePublicIdentity,
    type PublicLoanXlm,
    type PublicVerification,
    type PublicWalletLoans,
} from '../functions/publicIdentity'

/** Where the verification stands, and every confirmation behind it, each with
 *  the Stellar transaction that proves it. */
function Verification({ verification }: { verification: PublicVerification }) {
    return (
        <>
            <dl className='records-facts'>
                <div>
                    <dt>{verification.status === 'verified' ? 'Valid until' : 'Expired'}</dt>
                    <dd>{formatDateTime(verification.expires_at)}</dd>
                </div>
                <div>
                    <dt>Renewals</dt>
                    <dd>{verification.renewals}</dd>
                </div>
            </dl>
            <ol className='records-timeline'>
                {verification.history.map(step => (
                    <li key={step.revision}>
                        <b>{step.revision === 1 ? 'Verified' : 'Renewed'}</b>
                        <span className='lending-muted'>{formatDateTime(step.verified_at)}</span>
                        <span className='lending-muted'>
                            <a className='lending-inline-link' href={testnetTxLink(step.tx_hash)} target='_blank' rel='noreferrer noopener'>
                                <span>{shortId(step.tx_hash)}</span>
                                <ExternalLink aria-hidden='true' />
                            </a>
                        </span>
                    </li>
                ))}
            </ol>
        </>
    )
}

const loanCount = (count: number, state: string) => `${count} ${state} ${count === 1 ? 'loan' : 'loans'}`

function LoanStatus({ loans }: { loans: PublicWalletLoans | null }) {
    if (!loans) return <span className='lending-muted'>Loan status not shared</span>
    if (loans.unpaid + loans.paid === 0) return <span className='lending-muted'>No loans from this wallet</span>
    return (
        <>
            {loans.unpaid > 0 && <span className='lending-loan-status is-pending'>{loanCount(loans.unpaid, 'unpaid')}</span>}
            {loans.paid > 0 && <span className='lending-loan-status is-closed'>{loanCount(loans.paid, 'paid')}</span>}
        </>
    )
}

/** Each loan, linked to its public record, and what happened to its XLM, as
 *  links to the transactions on Stellar. */
function LoanXlm({ loans }: { loans: PublicLoanXlm[] }) {
    return (
        <ul className='records-wallet-xlm'>
            {loans.map((loan, i) => {
                const status = loan.status === 'paid' ? 'Paid loan' : 'Unpaid loan'
                const steps = [
                    ['XLM locked', loan.lock_tx_hash],
                    ['XLM returned', loan.return_tx_hash],
                    ['XLM seized', loan.seizure_tx_hash],
                ].filter((step): step is [string, string] => step[1] !== null)
                return (
                    <li key={loan.loan_id ?? loan.lock_tx_hash ?? i}>
                        {loan.loan_id ? (
                            <Link className='lending-inline-link' to={`/records/${loan.loan_id}`}>
                                <span>{`${status} #${loanRef(loan.loan_id)}`}</span>
                            </Link>
                        ) : (
                            <span className='lending-muted'>{status}</span>
                        )}
                        {steps.length === 0 && <span className='lending-muted'>No Stellar transaction recorded</span>}
                        {steps.map(([label, hash]) => (
                            <a
                                key={label}
                                className='lending-inline-link'
                                href={testnetTxLink(hash)}
                                target='_blank'
                                rel='noreferrer noopener'
                                aria-label={`${label}, transaction ${shortId(hash)}`}
                            >
                                <span>{label}</span>
                                <ExternalLink aria-hidden='true' />
                            </a>
                        ))}
                    </li>
                )
            })}
        </ul>
    )
}

function PublicIdentityCards({ memberHash }: { memberHash: string }) {
    const { data, wallets, loading, error, valid } = usePublicIdentity(memberHash)

    if (!valid) {
        return (
            <section className='lending-card'>
                <p className='lending-muted'>That isn’t a valid member reference. Check that you have the whole link.</p>
            </section>
        )
    }

    const verification = data?.verification

    return (
        <>
            <section className='lending-card'>
                <div className='lending-card-head'>
                    <span className='lending-card-icon is-accent'><Fingerprint /></span>
                    <h2>Member reference</h2>
                    {verification && (
                        <span className={`lending-loan-status ${verification.status === 'verified' ? 'is-closed' : 'is-defaulted'}`}>
                            {verification.status === 'verified' ? 'Verified' : 'Expired'}
                        </span>
                    )}
                </div>
                <p className='records-identity-ref'>{memberHash}</p>
                {loading ? (
                    <div className='records-facts' aria-hidden='true'>
                        {[0, 1].map(i => <div key={i}><SkeletonBone width='60%' height={34} /></div>)}
                    </div>
                ) : error || !data ? (
                    <p className='lending-muted'>Couldn’t load the verification status. Please try again later.</p>
                ) : verification ? (
                    <Verification verification={verification} />
                ) : verification === null && (
                    <p className='lending-muted'>There’s no confirmed verification for this reference.</p>
                )}
                <p className='lending-muted'>
                    Every member who passes the identity check gets a reference like this one. It isn’t their name or an
                    account number, and it stays the same when they renew.
                </p>
                {data?.registry && (
                    <p className='lending-muted'>
                        <a className='lending-inline-link' href={testnetContractLink(data.registry)} target='_blank' rel='noreferrer noopener'>
                            <span>Identity contract on Stellar Testnet</span>
                            <ExternalLink aria-hidden='true' />
                        </a>
                    </p>
                )}
            </section>

            <section className='lending-card'>
                <div className='lending-card-head'>
                    <span className='lending-card-icon is-accent'><WalletIcon /></span>
                    <h2>Public wallets</h2>
                    {wallets.length > 0 && <span className='records-count'>{wallets.length}</span>}
                </div>
                {loading ? (
                    <ul className='records-wallets' role='status' aria-label='Loading public wallets'>
                        {[0, 1].map(i => (
                            <li key={i} className='records-wallet'>
                                <span className='records-wallet-link'><SkeletonBone width='70%' height={14} /></span>
                                <span className='records-wallet-loans'><SkeletonBone width={110} height={18} /></span>
                            </li>
                        ))}
                    </ul>
                ) : error || !data ? (
                    <p className='lending-muted'>Couldn’t load the public wallets. Please try again later.</p>
                ) : wallets.length === 0 ? (
                    <p className='lending-muted'>
                        No public wallets are listed for this reference. Members can keep their wallets private.
                    </p>
                ) : (
                    <>
                        <ul className='records-wallets'>
                            {wallets.map(({ address, loans }) => (
                                <li key={address} className='records-wallet'>
                                    <a className='records-wallet-link' href={testnetAccountLink(address)} target='_blank' rel='noreferrer noopener'>
                                        <span>{address}</span>
                                        <ExternalLink aria-hidden='true' />
                                    </a>
                                    <div className='records-wallet-loans'><LoanStatus loans={loans} /></div>
                                    {loans?.xlm && loans.xlm.length > 0 && <LoanXlm loans={loans.xlm} />}
                                </li>
                            ))}
                        </ul>
                        <p className='lending-muted'>
                            Each wallet signed a message to be listed here. Its status covers only loans backed by XLM
                            locked from that wallet. A loan belongs to the member, not the wallet, so they may have
                            others that aren’t shown.
                        </p>
                        <p className='lending-muted'>
                            Each loan listed here was saved with this member reference. Open one to see its amount and
                            payments. The XLM links open the transactions on Stellar. A return or seizure appears once
                            it’s confirmed. Wallet links and loans are PrimeLendRow records, and the identity contract
                            records only the verification.
                        </p>
                    </>
                )}
            </section>
        </>
    )
}

/**
 * One credit identity (/identity/:memberHash): its verification and renewals,
 * and the wallets the member made public with their loan status, a link to each
 * loan's public record and the transactions that moved its XLM. No account
 * needed, like the loan book, and laid out in the same way. It shows only what
 * the public lookup returns, so it can't say more about a member than that.
 */
function Identity() {
    const { memberHash = '' } = useParams()

    return (
        <div className='records'>
            <Theme />
            <main className='lending-page'>
                <header className='lending-head'>
                    <p className='lending-eyebrow'>Public records</p>
                    <h1>Credit identity</h1>
                    <p>
                        This member’s verification status, and the wallets they chose to show publicly. Their name and ID
                        aren’t shown here.
                    </p>
                </header>

                <PublicIdentityCards key={memberHash} memberHash={memberHash} />
            </main>
        </div>
    )
}

export default Identity
