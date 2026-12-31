import { useEffect, useState } from 'react'
import { Circle, CircleCheck, CircleDot, CircleX, Loader2 } from 'lucide-react'
import type { Reservation } from '../../functions/Lending/types'

/** After this long the wait is called slow instead of normal. */
const SLOW_MS = 180_000

type Step = { label: string; state: 'done' | 'busy' | 'now' | 'next' | 'refused'; note?: string }

/** Whether something has been waiting for too long. Counted from `since`, in
 *  seconds, or from when it was first shown. */
function useSlow(waiting: boolean, since?: number) {
    const [slow, setSlow] = useState(false)
    useEffect(() => {
        if (!waiting) return
        // A device clock that runs behind must not make this wait any longer.
        const left = since === undefined ? SLOW_MS : Math.min(SLOW_MS, since * 1000 + SLOW_MS - Date.now())
        const timer = window.setTimeout(() => setSlow(true), Math.max(0, left))
        return () => window.clearTimeout(timer)
    }, [waiting, since])
    return waiting && slow
}

function StepIcon({ state }: { state: Step['state'] }) {
    switch (state) {
        case 'done': return <CircleCheck role='img' aria-label='Done' />
        case 'busy': return <Loader2 className='settings-wallet-spin' role='img' aria-label='In progress' />
        case 'now': return <CircleDot role='img' aria-label='Next step' />
        case 'refused': return <CircleX role='img' aria-label='Refused' />
        case 'next': return <Circle role='img' aria-label='Not yet' />
    }
}

/**
 * How far a new application is, from applying to being paid out. Only for an
 * engine with a loan registry, which has to take the loan before any XLM is
 * locked or any money is paid.
 */
function LoanSteps({ reservation, lock, guarantors, since, cancel = '' }: {
    reservation: Reservation
    /** The loan's XLM, if it needs any. `sent` = signed, but not confirmed yet. */
    lock?: 'open' | 'sent' | 'done'
    /** Whether its guarantors have all accepted, if it has any. */
    guarantors?: 'open' | 'done'
    since?: number
    /** What to say about cancelling when it takes too long. */
    cancel?: string
}) {
    const waiting = reservation.state === 'waiting'
    const slow = useSlow(waiting, since)

    const steps: Step[] = [{ label: 'Application sent', state: 'done' }]
    if (reservation.state === 'refused') {
        steps.push({ label: 'Not registered on Stellar', state: 'refused', note: reservation.message })
    } else {
        const after = (done: boolean) => done ? 'done' : waiting ? 'next' : 'now'
        const safe = !lock ? ' and nothing has been paid out' : lock === 'open' ? ' and no XLM has been locked' : ''
        steps.push(waiting ? {
            label: 'Registering your loan on Stellar…',
            state: 'busy',
            note: slow
                ? `This is taking longer than usual. Your application is safe${safe}. ${cancel}`
                : 'Usually takes a minute or two. You can leave this page.',
        } : { label: 'Loan registered on Stellar', state: 'done' })
        if (lock) {
            steps.push({
                label: 'Lock your XLM',
                state: after(lock === 'done'),
                note: !waiting && lock === 'open' ? 'Your loan is ready. You can lock your XLM now.' : undefined,
            })
        }
        if (guarantors) steps.push({ label: 'Your guarantors accept', state: after(guarantors === 'done') })
        const left = lock === 'open' || lock === 'sent' || guarantors === 'open'
        steps.push({ label: 'Loan paid out', state: left ? 'next' : after(false) })
    }

    return (
        <ol className='lending-steps'>
            {steps.map(({ label, state, note }) => (
                <li key={label} className={`is-${state}`} aria-current={state === 'busy' || state === 'now' ? 'step' : undefined}>
                    <StepIcon state={state} />
                    <span>{label}</span>
                    {note && <p role='status'>{note}</p>}
                </li>
            ))}
        </ol>
    )
}

export default LoanSteps
