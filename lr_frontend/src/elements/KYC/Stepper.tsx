import { ArrowLeft, Check, ShieldCheck, X } from 'lucide-react'
import { Link } from 'react-router-dom'
import type { KYCState } from './types'

const steps = ['Upload ID', 'Scan ID', 'Liveness', 'Face match', 'Wallet']
type Props = Pick<KYCState, 'step' | 'maxStep' | 'goToStep' | 'busy' | 'back' | 'mode'>

export function VerificationHeader({ step, back, busy }: Pick<Props, 'step' | 'back' | 'busy'>) {
    const logo = <img src='/pictures/primelendrow.webp' width='32' height='26' alt='' />
    return (
        <header className='kyc-header'>
            <Link className='kyc-brand' to='/dashboard' aria-label='PrimeLendRow dashboard'>
                {logo}<span>Prime<b>LendRow</b></span>
            </Link>
            <Link className='kyc-btn-ghost kyc-exit' to='/dashboard'>Exit</Link>
            <div className='kyc-mobile-heading'>
                {step === 1
                    ? <Link to='/dashboard' aria-label='Exit'><X size={22} /></Link>
                    : <button type='button' aria-label='Back' disabled={!!busy} onClick={back}><ArrowLeft size={22} /></button>}
                <div>
                    <h1>Verify your identity</h1>
                    <span>{step} of 5 · {steps[step - 1]}</span>
                </div>
                {logo}
            </div>
            <div className='kyc-progress' aria-hidden='true'>
                {steps.map((name, i) => <i key={name} className={i + 1 === step ? 'is-active' : i < step ? 'is-done' : ''} />)}
            </div>
        </header>
    )
}

export default function Stepper({ step, maxStep, goToStep, busy, mode }: Props) {
    return (
        <aside className='kyc-stepper' aria-label='Verification steps'>
            <div className='kyc-stepper-panel'>
                <h1>Verify your identity</h1>
                <ol className='kyc-stepper-list'>
                    {steps.map((name, index) => {
                        const n = (index + 1) as KYCState['step']
                        const done = n < step
                        return (
                            <li key={name} className={done ? 'is-done' : ''}>
                                <button type='button' className='kyc-step' aria-current={n === step ? 'step' : undefined}
                                    disabled={!!busy || n > maxStep} onClick={() => goToStep(n)}>
                                    <span className='kyc-step-circle' aria-hidden='true'>{done ? <Check size={17} /> : n}</span>
                                    {name}
                                </button>
                            </li>
                        )
                    })}
                </ol>
            </div>
            <div className='kyc-privacy'>
                <ShieldCheck size={20} aria-hidden='true' />
                <div className='kyc-privacy-text'>
                    <span>{mode === 'local' ? 'These checks won’t activate your account or link a wallet.'
                        : mode === 'testnet' ? 'Testnet only. PrimeLendRow checks your ID and photos without contacting the issuer.'
                        : mode === 'service' ? 'Your ID and photos are shared with the verification provider.'
                        : 'Your ID and photos are used for identity checks.'}</span>
                    <span>PrimeLendRow doesn’t store your ID, photos, face scans or personal details.</span>
                </div>
            </div>
        </aside>
    )
}
