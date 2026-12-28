import { useNavigate } from 'react-router-dom'
import { Hourglass, ShieldQuestion } from 'lucide-react'

/**
 * What a Pending or Verifying account sees instead of the overview.
 * AccessProvider lets both onto /dashboard (it's where sign-in lands), but
 * every figure on the overview belongs to member features they're still gated
 * out of — so the page says what unlocks it instead. Same split as the
 * sidebar's status card: Pending can start, Verifying can check progress.
 */
function VerifyPrompt({ verifying }: { verifying: boolean }) {
    const navigate = useNavigate()
    const Icon = verifying ? ShieldQuestion : Hourglass

    return (
        <section className='lending-card dash-locked'>
            <div className='lending-empty'>
                <div className='lending-empty-icon'><Icon aria-hidden='true' /></div>
                <p className='lending-empty-title'>
                    {verifying ? 'Verification in progress' : 'Verify your identity to get started'}
                </p>
                <p className='lending-muted'>
                    {verifying
                        ? 'We check your identity automatically. Once verified, you can lend and borrow.'
                        : 'Once you’re verified, your balance, loans and credit score all show up here.'}
                </p>
                <button
                    type='button'
                    className='lending-btn-primary'
                    onClick={() => navigate(verifying ? '/settings' : '/verification')}
                >
                    {verifying ? 'Check status in Settings' : 'Verify account'}
                </button>
            </div>
        </section>
    )
}

export default VerifyPrompt
