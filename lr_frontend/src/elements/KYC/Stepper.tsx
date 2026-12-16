import { IdCard, Scan, Camera, Wallet, ListCheck, Check, type LucideIcon } from 'lucide-react'
import type { KYCState } from './types'
import type { KYCStep } from './useEnrollment'

const STEPS: { key: KYCStep; label: string; icon: LucideIcon }[] = [
    { key: 1, label: 'ID upload', icon: IdCard },
    { key: 2, label: 'ID scan', icon: Scan },
    { key: 3, label: 'Face check', icon: Camera },
    { key: 4, label: 'Wallet', icon: Wallet },
    { key: 5, label: 'Review', icon: ListCheck },
]

type StepperProps = Pick<KYCState, 'step' | 'maxStep' | 'goToStep'>

export default function Stepper({ step, maxStep, goToStep }: StepperProps) {
    return (
        <aside className='kyc-stepper'>
            <div className='kyc-stepper-line' />
            <div className='kyc-stepper-list'>
                {STEPS.map(s => {
                    const isDone = s.key < step
                    const isActive = s.key === step
                    const clickable = s.key <= maxStep
                    const Icon = s.icon
                    return (
                        <button
                            key={s.key}
                            type='button'
                            aria-label={s.label}
                            aria-current={isActive ? 'step' : undefined}
                            disabled={!clickable}
                            onClick={() => goToStep(s.key)}
                            className={`kyc-step${isActive ? ' is-active' : ''}${isDone ? ' is-done' : ''}`}
                        >
                            <span className='kyc-step-circle'>
                                {isDone ? <Check /> : <Icon />}
                            </span>
                            <span className='kyc-step-text kyc-step-label'>{s.label}</span>
                        </button>
                    )
                })}
            </div>
        </aside>
    )
}
