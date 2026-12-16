import { ArrowLeft, ArrowRight, Camera, CheckCircle, LoaderCircle, ScanFace } from 'lucide-react'
import type { KYCState } from './types'

type Props = Pick<KYCState, 'scan' | 'proof' | 'captures' | 'cameraTarget' | 'videoRef' | 'openCamera' | 'closeCamera' | 'guidance' | 'busy' | 'importSignedCapture'>

export default function SelfieStep({ scan, proof, captures, cameraTarget, videoRef, openCamera, closeCamera, guidance, busy, importSignedCapture }: Props) {
    if (!scan) return null
    if (proof) return <p className='kyc-detected-type' role='status'><CheckCircle />Face and liveness checks passed</p>
    if (busy === 'verify') return (
        <div className='kyc-camera' role='status'>
            <LoaderCircle className='kyc-face-spinner' />
            <p>Checking liveness and matching your face to your ID…</p>
        </div>
    )
    if (scan.verification_mode === 'signed') return (
        <div className='kyc-camera'>
            <p>Use this code and the same ID photo in your trusted capture app. Turn {scan.turn} when prompted.</p>
            <code>{scan.attempt}</code>
            <label className='kyc-field'>
                <span>Signed capture file</span>
                <input type='file' accept='.json,application/json' disabled={!!busy} onChange={importSignedCapture} />
            </label>
            {captures.length === 3 && <p role='status'>Ready to verify.</p>}
        </div>
    )
    if (cameraTarget === 'selfie') {
        const index = guidance?.index ?? 0
        const pose = scan.poses[index]
        const Icon = pose === 'left' ? ArrowLeft : pose === 'right' ? ArrowRight : ScanFace
        return (
            <div className='kyc-camera'>
                <div className='kyc-face-prompt' role='status' aria-atomic='true'>
                    <strong><Icon aria-hidden='true' />{pose === 'front' ? 'Face the camera' : `Turn your head to your ${pose}`}</strong>
                    <span>{index + 1} of 3 · {guidance?.hint ?? 'Preparing face detection…'}</span>
                </div>
                <div className='kyc-camera-frame'>
                    <video ref={videoRef} autoPlay playsInline muted className='kyc-camera-video' />
                    <div className={`kyc-camera-guide${guidance?.holding ? ' kyc-camera-guide--ok' : ''}`} />
                </div>
                <div className='kyc-face-progress' aria-hidden='true'>
                    {scan.poses.map((direction, i) => <span key={direction} className={i < index ? 'done' : i === index ? 'current' : ''} />)}
                </div>
                <button type='button' className='kyc-btn-ghost' onClick={closeCamera}>Cancel</button>
            </div>
        )
    }
    if (captures.length === 3) return (
        <div className='kyc-camera'>
            <p role='status'>Your photos are ready. Retry when the server is free.</p>
            <button className='kyc-btn-outline' type='button' onClick={() => openCamera('selfie')}>Start over</button>
        </div>
    )
    return (
        <div className='kyc-camera'>
            <p>Your camera takes three photos automatically. Our server checks liveness and matches each photo to your ID.</p>
            {scan.verification_mode === 'service' && <p>Our verification provider will also receive your ID and photos.</p>}
            <button type='button' className='kyc-btn-primary' onClick={() => openCamera('selfie')}><Camera /> Start face check</button>
        </div>
    )
}
