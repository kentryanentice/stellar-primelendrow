import { IdCard } from 'lucide-react'
import { ID_TYPE_LABELS } from '../../functions/KYC/idParsing'
import type { KYCState } from './types'

export default function IdScanStep({ scan, scanIssue, idImageUrl, busy, resetId }: Pick<KYCState, 'scan' | 'scanIssue' | 'idImageUrl' | 'busy' | 'resetId'>) {
    if (scanIssue) return (
        <div className='kyc-scan-issue' role='alert'>
            {scanIssue.id_type && <p className='kyc-detected-type'><IdCard />{ID_TYPE_LABELS[scanIssue.id_type]}</p>}
            <p>{scanIssue.message}</p>
            {scanIssue.fields_read.length > 0 && <p className='kyc-preview-sub'>Fields read · {scanIssue.fields_read.join(' · ')}</p>}
        </div>
    )
    if (!scan) return (
        <div className='kyc-preview-row'>
            <div className='kyc-preview-thumb kyc-preview-thumb--scan'>
                {idImageUrl && <img src={idImageUrl} alt='Your ID' />}
                <div className={`kyc-scan-sweep${busy === 'scan' ? ' is-active' : ''}`} />
            </div>
            <p className='kyc-preview-title' role='status'>{busy === 'scan' ? 'Reading your ID…' : 'Our server reads this photo when you scan.'}</p>
        </div>
    )

    const { id_type, first_name, middle_name, last_name, id_number, dob, expiry } = scan.identity
    return (
        <div className='kyc-form-grid'>
            <p className='kyc-detected-type kyc-field--wide'><IdCard />{scan.paper_ephilid ? 'Printed ePhilID' : ID_TYPE_LABELS[id_type]}</p>
            {[
                ['Given names', first_name], ['Middle name', middle_name], ['Last name', last_name],
                ['ID number', id_number], [scan.paper_ephilid ? 'Date of birth (QR code)' : 'Date of birth', dob], ['Expiry date', expiry],
            ].map(([label, value]) => value && (
                <label className='kyc-field' key={label}>
                    <span>{label}</span>
                    <input readOnly value={value} />
                </label>
            ))}
            <button className='kyc-btn-outline' type='button' onClick={resetId}>Retake ID</button>
        </div>
    )
}
