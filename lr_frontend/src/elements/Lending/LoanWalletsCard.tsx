import { Loader2, Wallet as WalletIcon } from 'lucide-react'
import useConnectedWallet from '../../functions/Wallet/useConnectedWallet'
import useWallets, { type Wallet } from '../../functions/Wallet/useWallets'
import { shortId } from '../../functions/Lending/explorer'
import type { Loan } from '../../functions/Lending/types'
import { loanRef } from '../Records/recordLabels'

/** `wallets` is null while the member's links aren't known: no claim is made then. */
function Address({ address, wallets }: { address: string; wallets: Wallet[] | null }) {
    const linked = wallets?.some(w => w.address === address && w.status === 'active')
    return (
        <b title={address}>
            {shortId(address)}
            {linked !== undefined && (
                <>
                    {' '}
                    <span className={`lending-tx-status ${linked ? 'is-good' : 'is-muted'}`}>{linked ? 'Linked' : 'Not linked'}</span>
                </>
            )}
        </b>
    )
}

/** What it means for this loan that the wallet app is on another wallet. */
function otherWalletNote(loan: Loan) {
    if (loan.collateral?.status === 'pending') return 'The XLM for this loan has to come from the collateral wallet.'
    if (loan.status === 'active') {
        return 'Switching wallets doesn’t change this loan. Once it’s repaid, the XLM goes back to the collateral wallet.'
    }
    return 'Switching wallets doesn’t change this loan.'
}

/**
 * The wallet the member's app is on, beside the one that locked this loan's
 * XLM. The two can differ, because the loan belongs to the account: switching
 * or removing a wallet moves neither the debt nor the collateral. Only shown
 * for a loan with XLM behind it, and only for display. Nothing here picks the
 * wallet for a lock or a payment.
 */
export default function LoanWalletsCard({ loan }: { loan: Loan }) {
    const { wallet, connect, connecting } = useConnectedWallet()
    const { wallets, loading, error } = useWallets()
    if (!loan.collateral) return null

    const links = loading || error ? null : wallets
    const from = loan.collateral.wallet_address
    const problem = wallet && 'error' in wallet ? wallet.error : null
    const current = wallet && 'address' in wallet ? wallet.address : null

    return (
        <section className='lending-card lending-card-wallets'>
            <div className='lending-card-head'>
                <span className='lending-card-icon is-accent'><WalletIcon /></span>
                <h2>Wallets</h2>
                <span className='lending-muted'>Loan #{loanRef(loan.id)}</span>
            </div>

            <div className='lending-quote-rows'>
                <div className='lending-quote-row'>
                    <span>Connected wallet</span>
                    {current ? <Address address={current} wallets={links} />
                        : wallet === undefined ? <span>Checking…</span>
                        : problem ? <b>—</b>
                        : (
                            <button type='button' className='settings-wallet-action' onClick={connect} disabled={connecting}>
                                {connecting && <Loader2 className='settings-wallet-spin' />}
                                {connecting ? 'Connecting…' : 'Connect'}
                            </button>
                        )}
                </div>
                <div className='lending-quote-row'>
                    <span>Collateral wallet</span>
                    <Address address={from} wallets={links} />
                </div>
            </div>

            {problem ? <p className='lending-muted'>{problem}</p>
                : current && current !== from && <p className='lending-muted'>{otherWalletNote(loan)}</p>}
        </section>
    )
}
