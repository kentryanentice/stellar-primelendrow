import { CheckCircle, Wallet } from 'lucide-react'
import type { KYCState } from './types'
import { truncateAddress } from '../../functions/Wallet/wallet'

type WalletStepProps = Pick<KYCState, 'walletAddress' | 'walletConnecting' | 'disconnectWallet' | 'busy'>

export default function WalletStep({ walletAddress, walletConnecting, disconnectWallet, busy }: WalletStepProps) {
    return (
        <div className='kyc-wallet'>
            <div className='kyc-wallet-link' aria-hidden='true'>
                <img src='/pictures/primelendrow.webp' width='44' alt='' />
                <span />
                {walletAddress ? <CheckCircle size={40} /> : <Wallet size={40} />}
            </div>
            <div className='kyc-wallet-row'>
                <div className='kyc-wallet-icon'>V</div>
                <div>
                    <strong>Varial wallet</strong>
                    <p role='status'>{walletAddress ? `${truncateAddress(walletAddress)} · Connected`
                        : walletConnecting ? 'Approve in Varial…' : 'Stellar'}</p>
                </div>
                {walletAddress && <button type='button' className='kyc-text-btn' disabled={!!busy} onClick={disconnectWallet}>Disconnect</button>}
            </div>
        </div>
    )
}
