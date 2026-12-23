import { IdCard } from 'lucide-react'
import { ID_TYPE_LABELS } from '../../functions/KYC/idParsing'
import type { KYCState } from './types'

export default function IdScanStep({ scan, scanIssue, idImageUrl, busy, resetId }: Pick<KYCState, 'scan' | 'scanIssue' | 'idImageUrl' | 'busy' | 'resetId'>) {
    const id = scan?.identity
    return (
        <div className='kyc-scan'>
            {idImageUrl && <div className='kyc-scan-photo'>
                <img src={idImageUrl} alt='Your ID' />
                <div className={`kyc-scan-sweep${busy === 'scan' ? ' is-active' : ''}`} />
            </div>}
            {scanIssue ? (
                <div className='kyc-scan-issue' role='alert'>
                    {scanIssue.id_type && <p className='kyc-detected-type'><IdCard />{ID_TYPE_LABELS[scanIssue.id_type]}</p>}
                    <p>{scanIssue.message}</p>
                    {scanIssue.fields_read.length > 0 && <p className='kyc-preview-sub'>Fields read · {scanIssue.fields_read.join(' · ')}</p>}
                </div>
            ) : id ? (
                <div>
                    <p className='kyc-detected-type'><IdCard />{scan.paper_ephilid ? 'Printed ePhilID' : ID_TYPE_LABELS[id.id_type]}</p>
                    <dl className='kyc-fields'>
                        {[
                            ['Given names', id.first_name],
                            // Only the National ID prints a middle name. Show a blank one, so the holder can check it.
                            ['Middle name', id.middle_name || (id.id_type === 'philsys' ? 'None on this ID' : '')],
                            ['Last name', id.last_name],
                            ['ID number', id.id_number], [scan.paper_ephilid ? 'Birth date (QR)' : 'Date of birth', id.dob],
                            ['Expiry date', id.expiry],
                        ].map(([label, value]) => value && (
                            <div key={label}><dt>{label}</dt><dd>{value}</dd></div>
                        ))}
                    </dl>
                    <button className='kyc-text-btn' type='button' onClick={resetId}>Retake ID</button>
                </div>
            ) : (
                <p className='kyc-preview-title' role='status'>{busy === 'scan' ? 'Reading your ID…' : 'Ready to scan'}</p>
            )}
        </div>
    )
}
