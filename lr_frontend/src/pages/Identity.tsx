import { useParams } from 'react-router-dom'
import { ExternalLink, Fingerprint, Wallet as WalletIcon } from 'lucide-react'
import Theme from '../elements/Theme'
import { SkeletonBone } from '../elements/Lending/Skeleton'
import { testnetAccountLink, testnetContractLink, usePublicIdentity } from '../functions/publicIdentity'

function PublicIdentityCards({ memberHash }: { memberHash: string }) {
    const { data, loading, error, valid } = usePublicIdentity(memberHash)

    if (!valid) {
        return (
            <section className='lending-card'>
                <p className='lending-muted'>That isn’t a valid member reference. Check that you have the whole link.</p>
            </section>
        )
    }

    return (
        <>
            <section className='lending-card'>
                <div className='lending-card-head'>
                    <span className='lending-card-icon is-accent'><Fingerprint /></span>
                    <h2>Member reference</h2>
                </div>
                <p className='records-identity-ref'>{memberHash}</p>
                <p className='lending-muted'>
                    Every member who passes the identity check gets a reference like this one. It isn’t their name or an
                    account number.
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
                    {data && data.addresses.length > 0 && <span className='records-count'>{data.addresses.length}</span>}
                </div>
                {loading ? (
                    <ul className='records-wallets' role='status' aria-label='Loading public wallets'>
                        {[0, 1].map(i => <li key={i}><span className='records-wallet'><SkeletonBone width='70%' height={14} /></span></li>)}
                    </ul>
                ) : error || !data ? (
                    <p className='lending-muted'>Couldn’t load the public wallets. Please try again later.</p>
                ) : data.addresses.length === 0 ? (
                    <p className='lending-muted'>
                        No public wallets are listed for this reference. Members can keep their wallets private.
                    </p>
                ) : (
                    <>
                        <ul className='records-wallets'>
                            {data.addresses.map(address => (
                                <li key={address}>
                                    <a className='records-wallet' href={testnetAccountLink(address)} target='_blank' rel='noreferrer noopener'>
                                        <span>{address}</span>
                                        <ExternalLink aria-hidden='true' />
                                    </a>
                                </li>
                            ))}
                        </ul>
                        <p className='lending-muted'>
                            These links are PrimeLendRow records. Each wallet signed a message to be listed here. The
                            contract on Stellar records the identity, not its wallets.
                        </p>
                    </>
                )}
            </section>
        </>
    )
}

/**
 * One credit identity's public wallets (/identity/:memberHash). No account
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
                        The wallets this member chose to show publicly. Their name, ID, loans and payments aren’t shown
                        here.
                    </p>
                </header>

                <PublicIdentityCards key={memberHash} memberHash={memberHash} />
            </main>
        </div>
    )
}

export default Identity
