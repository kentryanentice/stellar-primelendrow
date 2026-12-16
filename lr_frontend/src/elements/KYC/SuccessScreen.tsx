import { CheckCircle } from 'lucide-react'

export default function SuccessScreen({ activated, onDone }: { activated: boolean, onDone: () => void }) {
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
