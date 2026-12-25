import { useEffect, useRef, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { Check, Clock, Copy, ExternalLink, ShieldCheck, X } from 'lucide-react'

import { useToast } from '../../providers/useToast'
import type { KycStatus } from '../../functions/creditIdentity'
import { publicIdentityPath } from '../../functions/publicIdentity'
import { IdentityTimelineSkeleton } from './Skeleton'

type Tone = 'accent' | 'ok' | 'warn' | 'bad'
type StepState = 'done' | 'current' | 'upcoming' | 'warn' | 'expired' | 'rejected' | 'todo'
type Step = { title: string; time: string; state: StepState }
type IdentityView = { tone: Tone; pill: string; lead: string; steps: Step[]; action: string | null }

/** The header tile and pill for each tone, in the card classes Settings already has. */
const TONE: Record<Tone, { icon: string; pill: string }> = {
    accent: { icon: '', pill: 'is-accent' },
    ok: { icon: 'is-success', pill: 'is-approved' },
    warn: { icon: 'is-warn', pill: 'is-warn' },
    bad: { icon: 'is-bad', pill: 'is-rejected' },
}

/** A verification reads as "Expiring" for its last week, or for the last fifth
 *  of a shorter one: with a 10-minute testnet TTL a flat week would mean it
 *  never reads as Verified at all. */
const EXPIRING_WINDOW_SECS = 7 * 24 * 60 * 60

const expiringFrom = (expiresAt: number, checkedAt: number | null) => {
    const lifetime = checkedAt != null && expiresAt > checkedAt ? expiresAt - checkedAt : Infinity
    return expiresAt - Math.min(EXPIRING_WINDOW_SECS, lifetime / 5)
}

// submitted_at/reviewed_at/expires_at are unix seconds. "Dec 18, 2026 · 5:34 PM"
const formatDate = (secs: number | null) => {
    if (secs == null) return ''
    const d = new Date(secs * 1000)
    const day = d.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' })
    const time = d.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })
    return `${day} · ${time}`
}

/** "f84d1015…beba4136f4"-style: the full hash stays in the title and on copy. */
const shortHash = (hash: string) => (hash.length > 20 ? `${hash.slice(0, 8)}…${hash.slice(-8)}` : hash)

/** Grounded in what /kyc/status returns: no invented timestamps. A registry
 *  record (the automated flow) decides the state; without one, the legacy
 *  reviewed submission does. */
const identityView = (kyc: KycStatus, expiring: boolean): IdentityView => {
    const r = kyc.registry

    if (r) {
        const checked: Step = { title: 'Checks passed', time: formatDate(kyc.submitted_at), state: 'done' }
        const expiry = formatDate(r.expires_at)
        const renew = kyc.enrollment_available ? (r.revision ? 'Renew verification' : 'Verify again') : null

        if (r.pending) {
            return {
                tone: 'accent', pill: 'Confirming', lead: 'Your registration is being confirmed. You can leave this page.',
                steps: [checked, { title: 'Waiting for Stellar Testnet', time: '', state: 'current' }], action: null,
            }
        }
        // a first registration that never confirmed: nothing on-chain to expire
        if (!r.revision) {
            return {
                tone: 'bad', pill: 'Not confirmed', lead: 'Your registration couldn’t be confirmed. Verify again to continue.',
                steps: [checked, { title: 'Registration not confirmed', time: '', state: 'rejected' }], action: renew,
            }
        }
        if (!r.current) {
            return {
                tone: 'bad', pill: 'Expired', lead: 'Verify again to borrow. Repayments still work.',
                steps: [checked, { title: 'Expired', time: expiry, state: 'expired' }], action: renew,
            }
        }
        const failed = r.last_failed ? 'Renewal was unsuccessful. Your original expiry still applies.' : ''
        if (expiring) {
            return {
                tone: 'warn', pill: 'Expiring', lead: failed || 'Renew before it expires to keep borrowing.',
                steps: [checked, { title: 'Expires', time: expiry, state: 'warn' }], action: renew,
            }
        }
        return {
            tone: 'ok', pill: 'Verified', lead: failed,
            steps: [checked, { title: 'Valid until', time: expiry, state: 'upcoming' }],
            // a renewal that just failed can be retried straight away
            action: r.last_failed ? renew : null,
        }
    }

    const submitted: Step = { title: 'Documents submitted', time: formatDate(kyc.submitted_at), state: 'done' }
    if (kyc.status === 'approved') {
        return {
            tone: 'ok', pill: 'Verified', lead: 'Your identity has been confirmed.',
            steps: [submitted, { title: 'Identity verified', time: formatDate(kyc.reviewed_at), state: 'done' }], action: null,
        }
    }
    if (kyc.status === 'rejected') {
        return {
            tone: 'bad', pill: 'Rejected', lead: 'We couldn’t verify your submission. Please review the reason below and resubmit.',
            steps: [
                submitted,
                { title: 'Reviewed by our team', time: formatDate(kyc.reviewed_at), state: 'done' },
                { title: 'Rejected — resubmit required', time: formatDate(kyc.reviewed_at), state: 'rejected' },
            ],
            action: 'Resubmit verification',
        }
    }
    // verifying: no "last checked" time exists until a decision is made
    return {
        tone: 'accent', pill: 'Under review',
        lead: 'A reviewer is verifying your ID against your selfie. This usually takes 24–48 hours — no action needed from you.',
        steps: [
            submitted,
            { title: 'Under review', time: 'A reviewer is checking your submission', state: 'current' },
            { title: 'Decision', time: 'Estimated within 24–48 hours', state: 'todo' },
        ],
        action: null,
    }
}

const StepIcon = ({ state }: { state: StepState }) =>
    state === 'done' ? <Check aria-hidden='true' />
        : state === 'rejected' ? <X aria-hidden='true' />
            : state === 'todo' ? null
                : <Clock aria-hidden='true' />

type Props = {
    kyc: KycStatus | null
    loading: boolean
    error: boolean
    /** Date.now() when `kyc` was fetched, so "Expiring" is judged against a real clock. */
    checkedAt: number
}

/**
 * The Settings "Identity verification" card: where verification stands, when
 * it expires, and the on-chain credit identity it registered.
 */
export default function IdentityCard({ kyc, loading, error, checkedAt }: Props) {
    const navigate = useNavigate()
    const toast = useToast()
    const [tick, setTick] = useState(0)
    const [copied, setCopied] = useState(false)
    const copyTimer = useRef<number | undefined>(undefined)

    const r = kyc?.registry
    const hash = r?.member_hash ?? null
    const soonAt = r?.current && !r.pending && r.revision && r.expires_at != null
        ? expiringFrom(r.expires_at, kyc?.submitted_at ?? null)
        : null
    const expiring = soonAt != null && Math.max(checkedAt, tick) >= soonAt * 1000

    // Turn "Verified" into "Expiring" when the window opens. Expiry itself
    // comes from Settings refetching /kyc/status at expires_at.
    useEffect(() => {
        if (soonAt == null || expiring) return
        const delay = Math.max(0, soonAt * 1000 - Date.now()) + 250
        const timer = window.setTimeout(() => setTick(Date.now()), Math.min(2_147_483_647, delay))
        return () => window.clearTimeout(timer)
    }, [soonAt, expiring])

    const copyHash = (value: string) => {
        const fail = () => toast.error('Couldn’t copy your credit identity')
        if (!navigator.clipboard) return fail()
        navigator.clipboard.writeText(value).then(() => {
            setCopied(true)
            window.clearTimeout(copyTimer.current)
            copyTimer.current = window.setTimeout(() => setCopied(false), 1600)
        }, fail)
    }

    const view = kyc && kyc.status !== 'none' ? identityView(kyc, expiring) : null
    const tone = TONE[view?.tone ?? 'accent']

    return (
        <section className='settings-card settings-card-identity'>
            <div className='settings-card-head'>
                <span className={`settings-card-icon ${tone.icon}`}><ShieldCheck /></span>
                <h2>Identity verification</h2>
                {view && <span className={`settings-pill ${tone.pill}`}>{view.pill}</span>}
            </div>

            {loading ? (
                <IdentityTimelineSkeleton />
            ) : error || !kyc ? (
                <p className='settings-muted'>Couldn’t load your verification status. Please try again later.</p>
            ) : !view ? (
                <div className='settings-kyc-empty'>
                    <p className='settings-muted'>You haven’t submitted identity verification yet.</p>
                    <button type='button' className='settings-btn-primary' onClick={() => navigate('/verification')}>
                        Verify your identity
                    </button>
                </div>
            ) : (
                <>
                    {view.lead && <p className='settings-identity-lead'>{view.lead}</p>}

                    <ol className='settings-timeline'>
                        {view.steps.map(step => (
                            <li key={step.title} className={`is-${step.state}`}>
                                <span className='settings-timeline-dot'><StepIcon state={step.state} /></span>
                                <div className='settings-timeline-body'>
                                    <p className='settings-timeline-title'>{step.title}</p>
                                    {step.time && <p className='settings-timeline-time'>{step.time}</p>}
                                </div>
                            </li>
                        ))}
                    </ol>

                    {kyc.status === 'rejected' && kyc.rejection_reason && (
                        <p className='settings-kyc-reason'>Reason: {kyc.rejection_reason}</p>
                    )}

                    {r && hash && (
                        <div className='settings-identity-record'>
                            <div className='settings-identity-record-head'>
                                <span className='settings-identity-record-label'>Credit identity</span>
                                <span className='settings-identity-rev'>Rev {r.revision}</span>
                                <span className='settings-identity-net'><i aria-hidden='true' />Stellar Testnet</span>
                            </div>
                            <div className='settings-identity-hash'>
                                <code title={hash}>{shortHash(hash)}</code>
                                <button
                                    type='button'
                                    className={`settings-identity-copy${copied ? ' is-done' : ''}`}
                                    aria-label={copied ? 'Copied' : 'Copy credit identity'}
                                    title={copied ? 'Copied' : 'Copy credit identity'}
                                    onClick={() => copyHash(hash)}
                                >
                                    {copied ? <Check aria-hidden='true' /> : <Copy aria-hidden='true' />}
                                </button>
                            </div>
                            {/* The explorer links are pinned to testnet rather than explorer.ts's
                                VITE_STELLAR_NETWORK: the registry lives on testnet whatever network
                                the app's other links use. */}
                            <div className='settings-identity-links'>
                                <a href={publicIdentityPath(hash)} target='_blank' rel='noreferrer'
                                    aria-label='View the public page for this credit identity'>
                                    <span>Public page</span><ExternalLink aria-hidden='true' />
                                </a>
                                {r.tx_hash && (
                                    <a href={`https://stellar.expert/explorer/testnet/tx/${r.tx_hash}`} target='_blank' rel='noreferrer'
                                        aria-label='View confirmation on Stellar Testnet'>
                                        <span>Confirmation</span><ExternalLink aria-hidden='true' />
                                    </a>
                                )}
                                {r.contract_id && (
                                    <a href={`https://stellar.expert/explorer/testnet/contract/${r.contract_id}`} target='_blank' rel='noreferrer'
                                        aria-label='View registry contract on Stellar Testnet'>
                                        <span>Registry contract</span><ExternalLink aria-hidden='true' />
                                    </a>
                                )}
                            </div>
                        </div>
                    )}

                    {view.action && (
                        <button type='button' className='settings-btn-primary settings-identity-btn' onClick={() => navigate('/verification')}>
                            {view.action}
                        </button>
                    )}
                </>
            )}
        </section>
    )
}
