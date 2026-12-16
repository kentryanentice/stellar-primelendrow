import { truncateAddress } from '../../functions/Wallet/wallet'
import type { KYCState } from './types'

export default function ReviewStep({ scan, proof, walletAddress }: Pick<KYCState, 'scan' | 'proof' | 'walletAddress'>) {
    if (!scan || !proof || !walletAddress) return null
    const { first_name, middle_name, last_name, id_number, dob } = scan.identity
    const rows = [
        ['Name', [first_name, middle_name, last_name].filter(Boolean).join(' ')],
        ['ID number', `•••• ${id_number.slice(-4)}`],
        ['Date of birth', dob],
        proof.activation_eligible ? ['Document, face and liveness', 'Verified'] : ['Face and liveness', 'Passed'],
        ['Stellar wallet', truncateAddress(walletAddress)],
    ]
    return (
        <div className='kyc-review'>
            <div className='kyc-review-rows'>
                {rows.map(([label, value]) => (
                    <div key={label} className='kyc-review-row'><span>{label}</span><span>{value}</span></div>
                ))}
            </div>
            <p className='kyc-review-note'>{proof.activation_eligible
                ? 'Sign to link your wallet. No funds will move.'
                : 'Signing only confirms ownership. Your account stays pending and your wallet stays unlinked.'}</p>
        </div>
    )
}
