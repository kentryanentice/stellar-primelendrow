import { useRef } from 'react'
import { CloudUpload, Camera, CheckCircle } from 'lucide-react'
import type { KYCState } from './types'
import { guideCorners } from './documentFrame'

type IdUploadStepProps = Pick<KYCState,
    | 'idImageUrl' | 'idSource' | 'idFileName' | 'handleIdFile' | 'resetId'
    | 'cameraTarget' | 'videoRef' | 'openCamera' | 'closeCamera' | 'captureId' | 'documentGuide' | 'busy'
>

export default function IdUploadStep({
    idImageUrl, idSource, idFileName, handleIdFile, resetId,
    cameraTarget, videoRef, openCamera, closeCamera, captureId, documentGuide, busy,
}: IdUploadStepProps) {
    const input = useRef<HTMLInputElement>(null)
    if (cameraTarget === 'id') {
        const aspect = documentGuide?.aspect ?? 4 / 3
        const corners = documentGuide?.corners ?? guideCorners(aspect)
        const outline = corners.map(({ x, y }) => `${x},${y}`).join(' ')
        return (
            <div className='kyc-camera'>
                <p className='kyc-preview-sub' role='status'>{documentGuide?.hint ?? 'Starting camera…'}</p>
                <div className='kyc-document-frame' style={{ width: `min(100%, 600px, ${50 * aspect}svh)`, aspectRatio: aspect }}>
                    <video ref={videoRef} autoPlay playsInline muted className='kyc-camera-video kyc-camera-video--id' />
                    <svg viewBox='0 0 1 1' preserveAspectRatio='none' aria-hidden='true'>
                        <path d={`M0,0 H1 V1 H0 Z M${outline} Z`} fillRule='evenodd' fill='rgba(4,8,18,.45)' />
                        <polygon points={outline} fill='none' vectorEffect='non-scaling-stroke' strokeWidth='2'
                            stroke={documentGuide?.ready ? 'var(--auth-success)' : 'white'}
                            strokeDasharray={documentGuide?.corners ? undefined : '7 5'} />
                    </svg>
                </div>
                <div className='kyc-camera-actions'>
                    <button type='button' className='kyc-btn-ghost' onClick={closeCamera}>Cancel</button>
                    <button type='button' className='kyc-btn-primary' disabled={!documentGuide} onClick={captureId}>Capture now</button>
                </div>
            </div>
        )
    }

    return (
        <>
            {idImageUrl ? (
                <div className='kyc-dropzone is-file'>
                    <div className='kyc-preview-thumb'>
                        <img src={idImageUrl} alt='Your ID' />
                    </div>
                    <div>
                        <p className='kyc-preview-title'>{idSource === 'upload' ? idFileName : 'Camera photo'}</p>
                        <span className='kyc-ready'><CheckCircle size={15} />Ready to scan</span>
                        <p className='kyc-upload-note'>Continue to send this photo for scanning.</p>
                        <button type='button' className='kyc-text-btn' onClick={resetId}>Replace</button>
                    </div>
                </div>
            ) : (
                <div className='kyc-dropzone' onDragOver={e => e.preventDefault()} onDrop={e => {
                    e.preventDefault()
                    void handleIdFile(e.dataTransfer.files[0])
                }}>
                    <button type='button' className='kyc-browse' onClick={() => input.current?.click()} disabled={!!busy}>
                        <span className='kyc-upload-icon'><CloudUpload size={23} /></span>
                        <span className='kyc-desktop-prompt'>Drop a photo or browse</span>
                        <span className='kyc-mobile-prompt'>Take or choose a photo</span>
                        <span className='kyc-dropzone-sub'>Front only · JPG, PNG or WebP</span>
                    </button>
                    <button type='button' className='kyc-text-btn' disabled={!!busy} onClick={() => openCamera('id')}>
                        <Camera size={16} /><span className='kyc-desktop-prompt'>Take a photo</span>
                        <span className='kyc-mobile-prompt'>Guided camera</span>
                    </button>
                    <input ref={input} type='file' accept='image/jpeg,image/png,image/webp' disabled={!!busy} onChange={e => {
                        void handleIdFile(e.target.files?.[0])
                        e.target.value = ''
                    }} hidden />
                </div>
            )}
            <div className='kyc-accepted'>
                <strong>Accepted</strong>
                <div><span>PhilID or ePhilID</span><span>Passport</span><span>Driver’s license</span></div>
            </div>
            {!idImageUrl && <p className='kyc-upload-note'>For a printed ePhilID, fill the photo with only the half that has the photo, names and QR code.</p>}
        </>
    )
}
