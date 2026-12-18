import { useEffect, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { ArrowLeft, ArrowRight, BadgeCheck, Camera, LoaderCircle, ShieldQuestion, Wallet } from 'lucide-react'
import { useSession } from '../providers/useSession'
import useEnrollment from '../elements/KYC/useEnrollment'
import Stepper, { VerificationHeader } from '../elements/KYC/Stepper'
import IdUploadStep from '../elements/KYC/IdUploadStep'
import IdScanStep from '../elements/KYC/IdScanStep'
import SelfieStep from '../elements/KYC/SelfieStep'
import FaceMatchStep from '../elements/KYC/FaceMatchStep'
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
                <SuccessScreen activated={kyc.activated} pending={kyc.pending} testnet={kyc.mode === 'testnet'}
                    onDone={() => navigate(kyc.pending || kyc.activated ? '/settings' : '/dashboard')} />
            </main>
        )
    }

    if (user?.role === 'Verifying' || (user?.role === 'User' && !kyc.canRenew && kyc.mode !== 'loading') || user?.role === 'Admin') {
        const showStatus = user.role !== 'Admin'
        const heading = user.role === 'Verifying' ? 'Verification already submitted'
            : user.role === 'User' ? 'Check your verification status' : 'You’re already verified'
        return (
            <main className='kyc'>
                <div className='kyc-guard'>
                    <div className={`kyc-guard-icon${showStatus ? ' is-verifying' : ' is-verified'}`}>
                        {showStatus ? <ShieldQuestion /> : <BadgeCheck />}
                    </div>
                    <h2>{heading}</h2>
                    <button
                        type='button'
                        className='kyc-btn-primary'
                        onClick={() => navigate(showStatus ? '/settings' : '/dashboard')}
                    >
                        {showStatus ? 'Go to Settings' : 'Go to dashboard'}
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

    const expires = proof?.expires_at ?? scan?.expires_at
    const titles = {
        1: kyc.cameraTarget === 'id' ? 'Line up your ID' : kyc.renewing ? 'Verify your ID again' : 'Upload your ID',
        2: kyc.scanIssue ? 'ID scan unsuccessful' : 'Scan ID',
        3: kyc.mode === 'signed' ? 'Verify your signed capture' : 'Liveness check',
        4: 'Face comparison',
        5: kyc.walletAddress ? 'Review and sign' : 'Connect wallet',
    }

    let primaryLabel = 'Continue'
    let primaryAction = advance
    let primaryDisabled = !canContinue
    let Icon = ArrowRight

    if (step === 1 && kyc.idImageUrl && !scan && !kyc.scanIssue) {
        primaryAction = () => { advance(); void scanId() }
    } else if (step === 2 && kyc.scanIssue) {
        primaryLabel = 'Choose another photo'
        primaryAction = kyc.resetId
        primaryDisabled = !!busy
    } else if (step === 2 && !scan) {
        primaryLabel = busy ? 'Reading…' : 'Scan ID'
        primaryAction = scanId
        primaryDisabled = !!busy || !kyc.idImageUrl
    } else if (step === 2) {
        primaryLabel = 'Looks right'
    } else if (step === 3 && !proof) {
        if (kyc.mode !== 'signed' && kyc.captures.length !== 3) {
            primaryLabel = 'Start face check'
            Icon = Camera
            primaryAction = () => void kyc.openCamera('selfie')
            primaryDisabled = !!busy
        } else {
            primaryLabel = busy ? 'Loading…' : kyc.mode === 'signed' ? 'Verify' : 'Retry check'
            primaryAction = compareFaces
            primaryDisabled = !!busy || kyc.captures.length !== 3
        }
    } else if (step === 4 && !proof) {
        primaryLabel = 'Comparing…'
        primaryDisabled = true
    } else if (step === 5) {
        Icon = Wallet
        primaryDisabled = !!busy || !proof
        if (!kyc.walletAddress) {
            primaryLabel = busy ? 'Waiting for approval…' : 'Connect Varial wallet'
            primaryAction = kyc.connectWallet
        } else {
            primaryLabel = busy === 'sign' ? 'Sign in wallet…' : busy ? 'Submitting…' : 'Sign and submit'
            primaryAction = finish
        }
    }

    return (
        <div className='kyc kyc-flow'>
            <VerificationHeader {...kyc} />
            <main className='kyc-layout'>
                <Stepper {...kyc} />
                <section className='kyc-main' aria-labelledby='verification-step'>
                    <header className='kyc-head'>
                        <div>
                            <span className='kyc-step-count'>Step {step} of 5</span>
                            <h2 className='kyc-step-title' id='verification-step'>{titles[step]}</h2>
                        </div>
                        {expires && <TimeLeft key={expires} expires={expires} />}
                    </header>
                    <div className='kyc-card'>
                        {step === 1 && <IdUploadStep {...kyc} />}
                        {step === 2 && <IdScanStep {...kyc} />}
                        {step === 3 && <SelfieStep {...kyc} />}
                        {step === 4 && <FaceMatchStep {...kyc} />}
                        {step === 5 && <>
                            <WalletStep {...kyc} />
                            {kyc.walletAddress && <ReviewStep {...kyc} />}
                        </>}
                    </div>
                    {!kyc.cameraTarget && <footer className='kyc-actions'>
                        {step > 1 && !kyc.scanIssue && <button type='button' className='kyc-btn-ghost' disabled={!!busy} onClick={back}>
                            <ArrowLeft size={17} />Back
                        </button>}
                        <button type='button' className='kyc-btn-primary' disabled={primaryDisabled} onClick={primaryAction}>
                            {primaryLabel}
                            {busy ? <LoaderCircle className='kyc-face-spinner' size={17} /> : <Icon size={17} />}
                        </button>
                    </footer>}
                </section>
            </main>
        </div>
    )
}

export default KYC
