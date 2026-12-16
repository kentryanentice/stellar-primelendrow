import { useEffect, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { ShieldQuestion, BadgeCheck } from 'lucide-react'
import { useSession } from '../providers/useSession'
import useEnrollment from '../elements/KYC/useEnrollment'
import Stepper from '../elements/KYC/Stepper'
import IdUploadStep from '../elements/KYC/IdUploadStep'
import IdScanStep from '../elements/KYC/IdScanStep'
import SelfieStep from '../elements/KYC/SelfieStep'
import WalletStep from '../elements/KYC/WalletStep'
import ReviewStep from '../elements/KYC/ReviewStep'
import SuccessScreen from '../elements/KYC/SuccessScreen'

function TimeLeft({ expires }: { expires: number }) {
    const [now, setNow] = useState(Date.now)
    useEffect(() => {
        const timer = window.setInterval(() => setNow(Date.now()), 1000)
        return () => window.clearInterval(timer)
    }, [])
    const seconds = Math.max(0, Math.ceil(expires - now / 1000))
    return <span className='kyc-time-left' role='timer'>{Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')} left</span>
}

function KYC() {
    const { user } = useSession()
    return <Enrollment key={user?.id} />
}

function Enrollment() {
    const navigate = useNavigate()
    const { user } = useSession()
    const kyc = useEnrollment()
    const { step, canContinue, advance, back, finish, busy, scan, scanId, proof, compareFaces } = kyc

    if (step === 6) {
        return (
            <main className='kyc'>
                <SuccessScreen activated={kyc.activated} onDone={() => navigate('/dashboard')} />
            </main>
        )
    }

    if (user?.role === 'Verifying' || user?.role === 'User' || user?.role === 'Admin') {
        const verifying = user.role === 'Verifying'
        return (
            <main className='kyc'>
                <div className='kyc-guard'>
                    <div className={`kyc-guard-icon${verifying ? ' is-verifying' : ' is-verified'}`}>
                        {verifying ? <ShieldQuestion /> : <BadgeCheck />}
                    </div>
                    <h2>{verifying ? 'Verification already submitted' : 'You’re already verified'}</h2>
                    {verifying && <p>Track your status in Settings.</p>}
                    <button
                        type='button'
                        className='kyc-btn-primary'
                        onClick={() => navigate(verifying ? '/settings' : '/dashboard')}
                    >
                        {verifying ? 'Go to Settings' : 'Go to dashboard'}
                    </button>
                </div>
            </main>
        )
    }

    if (kyc.mode === 'loading' || kyc.mode === 'unavailable') {
        return (
            <main className='kyc'>
                <div className='kyc-guard' role='status'>
                    <div className='kyc-guard-icon'><ShieldQuestion /></div>
                    <h2>{kyc.mode === 'loading' ? 'Checking availability…' : 'Identity verification is temporarily unavailable'}</h2>
                    {kyc.mode === 'unavailable' && <>
                        <p>Try again later.</p>
                        <button type='button' className='kyc-btn-primary' onClick={() => navigate('/settings')}>Go to Settings</button>
                    </>}
                </div>
            </main>
        )
    }

    const canActivate = kyc.mode !== 'local'
    const autoCapture = step === 3 && kyc.mode !== 'signed' && !proof && (kyc.captures.length < 3 || busy === 'verify')
    const expires = proof?.expires_at ?? scan?.expires_at
    const titles = {
        1: 'Choose your ID',
        2: scan ? 'Check your ID details' : 'Scan your ID',
        3: kyc.mode === 'signed' ? 'Verify your signed capture' : 'Face verification',
        4: canActivate ? 'Connect your wallet' : 'Confirm wallet ownership',
        5: 'Review your details',
    }

    let primaryLabel = 'Continue'
    let primaryAction = advance
    let primaryDisabled = !canContinue

    if (step === 2 && kyc.scanIssue) {
        primaryLabel = 'Choose another photo'
        primaryAction = kyc.resetId
        primaryDisabled = !!busy
    } else if (step === 2 && !scan) {
        primaryLabel = busy ? 'Scanning…' : 'Scan ID'
        primaryAction = scanId
        primaryDisabled = !!busy || !kyc.idImageUrl
    } else if (step === 3 && !proof) {
        primaryLabel = busy === 'upload' ? 'Loading…' : busy ? 'Checking…' : kyc.mode === 'signed' ? 'Verify' : 'Retry check'
        primaryAction = compareFaces
        primaryDisabled = !!busy || kyc.captures.length !== 3
    } else if (step === 5) {
        primaryLabel = busy === 'sign' ? 'Confirm in your wallet…' : busy ? 'Submitting…' : canActivate ? 'Sign and finish' : 'Confirm ownership'
        primaryAction = finish
        primaryDisabled = !!busy || !proof || !kyc.walletAddress
    }

    return (
        <main className='kyc'>
            <div className='kyc-wrap'>
                <h1 className='kyc-title'>Identity verification</h1>
                {!canActivate && step === 1 && <p className='kyc-lede'>These checks won’t activate your account or link a wallet.</p>}

                <div className='kyc-layout'>
                    <Stepper step={kyc.step} maxStep={kyc.maxStep} goToStep={kyc.goToStep} />

                    <section className='kyc-main'>
                        <p className='kyc-step-count'>
                            Step {step} of 5
                            {expires && <TimeLeft key={expires} expires={expires} />}
                        </p>
                        <h2 className='kyc-step-title'>{kyc.scanIssue ? 'ID scan unsuccessful' : titles[step]}</h2>
                        {step === 1 && !kyc.idImageUrl && !kyc.cameraTarget && (
                            <p className='kyc-step-subtitle'>Philippine National ID, printed ePhilID, driver’s license or passport photo page.</p>
                        )}

                        <div className='kyc-card'>
                            {step === 1 && <IdUploadStep {...kyc} />}
                            {step === 2 && <IdScanStep {...kyc} />}
                            {step === 3 && <SelfieStep {...kyc} />}
                            {step === 4 && <WalletStep {...kyc} />}
                            {step === 5 && <ReviewStep {...kyc} />}
                        </div>

                        <div className='kyc-actions'>
                            {step > 1 && !kyc.scanIssue && <button type='button' className='kyc-btn-outline' disabled={!!busy} onClick={back}>Back</button>}
                            {!autoCapture && <button type='button' className='kyc-btn-primary' disabled={primaryDisabled} onClick={primaryAction}>
                                {primaryLabel}
                            </button>}
                        </div>
                    </section>
                </div>
            </div>
        </main>
    )
}

export default KYC
