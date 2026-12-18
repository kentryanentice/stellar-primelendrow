import { CheckCircle, Clock } from 'lucide-react'

export default function SuccessScreen({ activated, pending, onDone }: { activated: boolean, pending: boolean, onDone: () => void }) {
    if (pending) return (
        <div className='kyc-success' role='status'>
            <div className='kyc-success-icon'><Clock /></div>
            <h2>Confirming your credit identity</h2>
            <p>Waiting for Stellar Testnet. You can leave this page and check Settings later.</p>
            <button type='button' className='kyc-btn-primary' onClick={onDone}>Go to Settings</button>
        </div>
    )
    return (
        <div className='kyc-success'>
            <div className='kyc-success-icon'><CheckCircle /></div>
            <h2>{activated ? 'Identity verified' : 'Wallet ownership confirmed'}</h2>
            <p>{activated ? 'Your Stellar wallet is linked. Your account is ready to use.'
                : 'Your account is still pending. Your wallet wasn’t linked.'}</p>
            <button type='button' className='kyc-btn-primary' onClick={onDone}>Go to dashboard</button>
        </div>
    )
}
