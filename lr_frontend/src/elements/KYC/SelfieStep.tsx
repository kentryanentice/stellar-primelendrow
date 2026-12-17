import { ArrowLeft, ArrowRight, CheckCircle, ScanFace } from 'lucide-react'
import type { KYCState } from './types'

type Props = Pick<KYCState, 'scan' | 'proof' | 'captures' | 'cameraTarget' | 'videoRef' | 'closeCamera' | 'guidance' | 'busy' | 'importSignedCapture'>

export default function SelfieStep({ scan, proof, captures, cameraTarget, videoRef, closeCamera, guidance, busy, importSignedCapture }: Props) {
    if (!scan) return null
    if (proof) return <p className='kyc-detected-type' role='status'><CheckCircle />Face and liveness checks passed</p>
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
    if (captures.length === 3) return (
        <div className='kyc-camera'>
            <p role='status'>Your photos are ready. Retry when the server is free.</p>
        </div>
    )
    const active = cameraTarget === 'selfie'
    const pose = guidance?.pose ?? 'front'
    const Icon = pose === 'left' ? ArrowLeft : pose === 'right' ? ArrowRight : ScanFace
    const completed = guidance?.completed ?? []
    const name = (p: string) => p === 'front' ? 'Face the camera' : `Turn your head to your ${p}`
    // The server can request an extra return to center. Only show prompts it
    // has disclosed, without predicting the next direction or the total.
    const moves = active ? [...completed, pose].map(name)
        : ['Face the camera', 'Follow the turns in random order', 'Return to center']
    return (
        <div className='kyc-live'>
            <div className='kyc-camera-frame'>
                {active ? <video ref={videoRef} autoPlay playsInline muted className='kyc-camera-video' />
                    : <ScanFace size={70} strokeWidth={1.25} aria-hidden='true' />}
                <div className={`kyc-camera-guide${guidance?.holding ? ' kyc-camera-guide--ok' : ''}`} />
            </div>
            <div className='kyc-live-guidance'>
                <div className='kyc-face-prompt' role='status' aria-atomic='true'>
                    <strong><Icon aria-hidden='true' />{active ? name(pose) : 'Follow the prompts'}</strong>
                    <span>{active ? guidance?.hint ?? 'Preparing face detection…'
                        : 'The server checks your movements and compares your selfie with your ID.'}</span>
                </div>
                <ol className='kyc-movements'>
                    {moves.map((move, i) => (
                        <li key={i} className={i < completed.length ? 'is-done' : i === completed.length ? 'is-active' : ''}>
                            {i < completed.length ? <CheckCircle size={18} /> : <span>{i + 1}</span>}
                            {move}
                        </li>
                    ))}
                </ol>
                {active && <button type='button' className='kyc-btn-ghost' onClick={closeCamera}>Cancel</button>}
            </div>
        </div>
    )
}
