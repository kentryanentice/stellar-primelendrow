import { CloudUpload, Camera } from 'lucide-react'
import type { KYCState } from './types'

type IdUploadStepProps = Pick<KYCState,
    | 'idImageUrl' | 'idSource' | 'idFileName' | 'handleIdFile' | 'resetId'
    | 'cameraTarget' | 'videoRef' | 'openCamera' | 'closeCamera' | 'captureId'
>

export default function IdUploadStep({
    idImageUrl, idSource, idFileName, handleIdFile, resetId,
    cameraTarget, videoRef, openCamera, closeCamera, captureId,
}: IdUploadStepProps) {
    if (cameraTarget === 'id') {
        return (
            <div className='kyc-camera'>
                <p className='kyc-preview-sub'>Show all four corners and avoid glare.</p>
                <video ref={videoRef} autoPlay playsInline muted className='kyc-camera-video kyc-camera-video--id' />
                <div className='kyc-camera-actions'>
                    <button type='button' className='kyc-btn-ghost' onClick={closeCamera}>Cancel</button>
                    <button type='button' className='kyc-btn-primary' onClick={captureId}>Capture</button>
                </div>
            </div>
        )
    }

    if (idImageUrl) {
        return (
            <div className='kyc-preview-row'>
                <div className='kyc-preview-thumb'>
                    <img src={idImageUrl} alt='Your ID' />
                </div>
                <div>
                    <p className='kyc-preview-title'>ID captured</p>
                    <p className='kyc-preview-sub'>{idSource === 'upload' ? idFileName : 'Captured with camera'}</p>
                    <button type='button' className='kyc-btn-outline' onClick={resetId}>Change photo</button>
                </div>
            </div>
        )
    }

    return (
        <div className='kyc-dropzone-grid'>
            <label className='kyc-dropzone' onDragOver={e => e.preventDefault()} onDrop={e => {
                e.preventDefault()
                void handleIdFile(e.dataTransfer.files[0])
            }}>
                <CloudUpload />
                <span className='kyc-dropzone-title'>Upload photo</span>
                <span className='kyc-dropzone-sub'>JPG, PNG or WebP · Up to 8 MB</span>
                <input type='file' accept='image/jpeg,image/png,image/webp' onChange={e => {
                    void handleIdFile(e.target.files?.[0])
                    e.target.value = ''
                }} hidden />
            </label>
            <button type='button' className='kyc-dropzone' onClick={() => openCamera('id')}>
                <Camera />
                <span className='kyc-dropzone-title'>Take a photo</span>
            </button>
        </div>
    )
}
