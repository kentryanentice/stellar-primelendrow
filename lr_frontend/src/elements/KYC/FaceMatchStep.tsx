import { CircleCheck, IdCard, LoaderCircle, ScanFace } from 'lucide-react'
import type { KYCState } from './types'

export default function FaceMatchStep({ proof, idImageUrl, captures }: Pick<KYCState, 'proof' | 'idImageUrl' | 'captures'>) {
    return (
        <div className='kyc-comparison'>
            <figure>
                <div>{idImageUrl ? <img src={idImageUrl} alt='' /> : <IdCard size={54} />}</div>
                <figcaption>ID photo</figcaption>
            </figure>
            <div className='kyc-comparison-result' role='status'>
                {proof ? <><CircleCheck size={44} />Face and liveness checks passed</>
                    : <><LoaderCircle className='kyc-face-spinner' />Checking liveness and comparing faces…</>}
            </div>
            <figure>
                <div>{captures[2]?.startsWith('data:image/jpeg;base64,') ? <img src={captures[2]} alt='' /> : <ScanFace size={54} />}</div>
                <figcaption>Selfie</figcaption>
            </figure>
        </div>
    )
}
