import { useState } from 'react'
import { Loader2, Undo2 } from 'lucide-react'
import { claimCollateral } from '../../functions/Lending/stellarClaim'
import { shortId } from '../../functions/Lending/explorer'
import { xlm } from '../../functions/Lending/money'
import type { Loan } from '../../functions/Lending/types'
import { useSession } from '../../providers/useSession'
import { useToast } from '../../providers/useToast'
import { loanRef } from '../Records/recordLabels'

/**
 * A finished loan whose XLM is still in the vault. The wallet that locked it
 * signs once, which records the repayment on chain and sends the XLM back.
 * Shows nothing for any other loan.
 */
export default function CollateralReturnCard({ loan, onReturned }: { loan: Loan; onReturned: () => void }) {
    const { csrfToken } = useSession()
    const toast = useToast()
    const [returning, setReturning] = useState(false)
    if (!loan.collateral?.return_due) return null

    const { wallet_address: wallet, locked_stroops: locked, can_claim: canClaim } = loan.collateral
    const repaid = loan.status === 'closed' || loan.status === 'reconciled'

    const claim = async () => {
        setReturning(true)
        try {
            const result = await claimCollateral(loan.id, csrfToken)
            if ('error' in result) {
                toast.error(result.error)
                return
            }
            toast.success(result.message)
            onReturned()
        } finally {
            setReturning(false)
        }
    }

    return (
        <section className='lending-card lending-card-return'>
            <div className='lending-card-head'>
                <span className='lending-card-icon is-accent'><Undo2 /></span>
                <h2>{canClaim ? 'Get your XLM back' : 'Your XLM is coming back'}</h2>
                <span className='lending-muted'>Loan #{loanRef(loan.id)}</span>
            </div>

            <div className='lending-quote-rows'>
                <div className='lending-quote-row'>
                    <span>XLM in the vault</span>
                    <b>{xlm(locked)}</b>
                </div>
                <div className='lending-quote-row'>
                    <span>Goes back to</span>
                    <b title={wallet}>{shortId(wallet)}</b>
                </div>
            </div>

            <p className='lending-muted'>
                {repaid ? 'This loan is fully repaid. ' : 'This application is closed. '}
                {canClaim
                    ? `Sign once with the wallet above${repaid ? ' to record the repayment on chain and get your XLM back.' : ' to get your XLM back.'}`
                    : 'An administrator will return the XLM to the wallet above.'}
            </p>

            {canClaim && (
                <button type='button' className='lending-btn-primary' onClick={claim} disabled={returning}>
                    {returning && <Loader2 className='settings-wallet-spin' />}
                    {returning ? 'Returning your XLM…' : 'Sign and get XLM back'}
                </button>
            )}
        </section>
    )
}
