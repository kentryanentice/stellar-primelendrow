import { lazy, Suspense, useCallback, useEffect, useState } from 'react'
import {
    ShieldCheck, ShieldQuestion, LogOut, SunMedium, Monitor,
    BadgeCheck, CircleAlert, Gauge, Hourglass, Clock, type LucideIcon,
} from 'lucide-react'

import { useSession } from '../providers/useSession'
import { useToast } from '../providers/useToast'
import { THEMES, useTheme } from '../providers/useTheme'
import { useCreditScore, CREDIT_SCORE_MAX } from '../functions/useCreditScore'
import { CreditScoreSkeleton, WalletsCardSkeleton } from '../elements/Settings/Skeleton'
// Not lazy like WalletsCard: there's no SDK behind either of them, just a
// fetch and a redirect.
import PaypalCard from '../elements/Settings/PaypalCard'
import StripeCard from '../elements/Settings/StripeCard'
import IdentityCard from '../elements/Settings/IdentityCard'
import { apiFetch } from '../functions/apiFetch'
import type { KycStatus } from '../functions/creditIdentity'
import { clearKycDraft } from '../functions/draftCleanup'

// The wallet-connect SDKs (Varial/WalletConnect) this pulls in shouldn't
// add weight to every Settings visit — same rationale as the KYC page's own
// lazy-load in RoutesProvider.
const WalletsCard = lazy(() => import('../elements/Settings/WalletsCard'))

const API = import.meta.env.VITE_API_URL ?? ''
const LOGO = '/pictures/primelendrow.webp'
/** Keeps the sign-out overlay on screen at least this long, so a fast response doesn't just flash. */
const LOGOUT_MIN_DISPLAY_MS = 550

const initialsOf = (name: string) => {
    const parts = name.trim().split(/\s+/).filter(Boolean)
    if (!parts.length) return '?'
    const first = parts[0][0]
    const last = parts.length > 1 ? parts[parts.length - 1][0] : parts[0][1]
    return `${first}${last ?? ''}`.toUpperCase()
}

/** 'User' is a KYC-passed member — surface it as "Verified" like the sidebar pip does. */
const ROLE_LABEL: Record<string, string> = { Admin: 'Admin', User: 'Verified', Pending: 'Pending', Verifying: 'Verifying' }

/** Same mapping as the sidebar's avatar pip — reused here so the hero avatar's
 *  corner badge means the same thing in both places. */
const AVATAR_BADGE: Record<string, { icon: LucideIcon; cls: string; label: string }> = {
    Admin: { icon: ShieldCheck, cls: 'is-admin', label: 'Admin' },
    User: { icon: BadgeCheck, cls: 'is-verified', label: 'Verified' },
    Pending: { icon: Hourglass, cls: 'is-pending', label: 'Pending' },
    Verifying: { icon: ShieldQuestion, cls: 'is-verifying', label: 'Verifying' },
}

/** Keyed by whatever the backend actually sends — a fallback (below) covers
 *  anything not in this map, so a stale/legacy status string (e.g. this
 *  account's row predating the "verifying" rename) never renders a blank
 *  label, just the closest honest meaning: "still under review". */
const KYC_STATUS_META: Record<string, { label: string; icon: LucideIcon; cls: string }> = {
    registering: { label: 'Confirming', icon: Clock, cls: 'is-verifying' },
    expired: { label: 'Renew verification', icon: Hourglass, cls: 'is-verifying' },
    verifying: { label: 'Under review', icon: ShieldQuestion, cls: 'is-verifying' },
    approved: { label: 'Approved', icon: BadgeCheck, cls: 'is-approved' },
    rejected: { label: 'Rejected', icon: CircleAlert, cls: 'is-rejected' },
}
const kycStatusMeta = ({ status, registry }: KycStatus) => {
    if (registry?.pending) return KYC_STATUS_META.registering
    if (registry && !registry.current) return KYC_STATUS_META.expired
    return KYC_STATUS_META[status] ?? KYC_STATUS_META.verifying
}

// created_at is unix seconds (Utc::now().timestamp() server-side)
const formatMemberSince = (secs: number) =>
    new Date(secs * 1000).toLocaleDateString(undefined, { month: 'short', year: 'numeric' })

/** Derived from the account's own UUID — no separate backend field, and stable
 *  for the life of the account. Not a security identifier, purely cosmetic. */
const shortUserId = (id: string) => `PLR-${id.replace(/-/g, '').slice(0, 6).toUpperCase()}`

const creditTier = (score: number) =>
    score < 60 ? 'Building credit' : score < 110 ? 'Fair credit' : 'Strong credit'

function Settings() {
    const { user, setUser, csrfToken } = useSession()
    const { theme, setTheme } = useTheme()
    const { score: creditScore, loading: creditLoading, error: creditError } = useCreditScore()
    const toast = useToast()

    const [kyc, setKyc] = useState<KycStatus | null>(null)
    const [kycCheckedAt, setKycCheckedAt] = useState(0)
    const [kycLoading, setKycLoading] = useState(true)
    const [kycError, setKycError] = useState(false)

    const [confirming, setConfirming] = useState(false)
    const [loggingOut, setLoggingOut] = useState(false)

    // the owner's own KYC status — no PII, just where the submission stands.
    useEffect(() => {
        let aborted = false
        let timer: number
        let pending = false
        let retries = 0
        const refresh = () => apiFetch(`${API}/kyc/status`, { credentials: 'include', cache: 'no-store' })
            .then(async res => {
                if (!res.ok) throw new Error()
                return res.json() as Promise<KycStatus>
            })
            .then(data => {
                if (aborted) return
                setKyc(data)
                setKycCheckedAt(Date.now())
                setKycError(false)
                retries = 0
                if (data.registry?.pending) {
                    pending = true
                    timer = window.setTimeout(refresh, 5000)
                } else {
                    if ((pending || user?.role === 'Pending') && data.status === 'approved' && data.registry?.revision) {
                        window.dispatchEvent(new Event('session:refresh'))
                    }
                    pending = false
                    if (data.registry?.current && data.registry.expires_at) {
                        const delay = data.registry.expires_at * 1000 - Date.now()
                        timer = window.setTimeout(refresh, Math.min(2_147_483_647, Math.max(5000, delay + 1000)))
                    }
                }
            })
            .catch(() => {
                if (aborted) return
                if (pending && ++retries <= 3) timer = window.setTimeout(refresh, 5000)
                else setKycError(true)
            })
            .finally(() => { if (!aborted) setKycLoading(false) })
        void refresh()
        return () => { aborted = true; window.clearTimeout(timer) }
    }, [user?.id, user?.role])

    // lock the page behind the sign-out confirm so it can't be scrolled or clicked
    useEffect(() => {
        if (!confirming) return
        const prev = document.body.style.overflow
        document.body.style.overflow = 'hidden'
        return () => { document.body.style.overflow = prev }
    }, [confirming])

    const performLogout = useCallback(async () => {
        setConfirming(false)
        setLoggingOut(true)
        try {
            const minDisplay = new Promise(resolve => window.setTimeout(resolve, LOGOUT_MIN_DISPLAY_MS))
            const [res] = await Promise.all([
                apiFetch(`${API}/auth/logout`, {
                    method: 'POST',
                    credentials: 'include',
                    headers: csrfToken ? { 'x-csrf-token': csrfToken } : undefined,
                }),
                minDisplay,
            ])
            if (!res.ok) throw new Error((await res.text()) || 'Unable to log out')
            // An unfinished KYC draft holds an ID photo and a selfie; it does
            // not outlive the session that made it.
            await clearKycDraft()
            // AccessProvider redirects to /auth as soon as user is cleared
            setUser(null)
        } catch (err) {
            setLoggingOut(false)
            toast.error(err instanceof Error ? err.message : 'Unable to log out')
        }
    }, [csrfToken, setUser, toast])

    const needsVerification = user?.role === 'User' && kyc?.registry?.current === false
    const roleLabel = needsVerification ? 'Member' : user ? (ROLE_LABEL[user.role] ?? user.role) : ''
    const avatarBadge = needsVerification
        ? { icon: Hourglass, cls: 'is-verifying', label: 'Verification required' }
        : user ? AVATAR_BADGE[user.role] : undefined
    const scoreEligible = user?.role !== 'Pending' && user?.role !== 'Verifying'

    return (
        <main className='settings-page'>
            <header className='settings-head'>
                <h1>Settings</h1>
                <p>Manage your profile, verification, and appearance.</p>
            </header>

            {/* ---- profile hero ---- */}
            <section className='settings-hero'>
                <div className='settings-hero-avatar'>
                    {initialsOf(user?.username ?? '')}
                    {avatarBadge && (
                        <span className={`settings-hero-avatar-badge ${avatarBadge.cls}`} title={avatarBadge.label} aria-label={avatarBadge.label}>
                            <avatarBadge.icon aria-hidden='true' />
                        </span>
                    )}
                </div>
                <div className='settings-hero-body'>
                    <div className='settings-hero-name-row'>
                        <h2>{user?.username}</h2>
                        <span className={`settings-role-chip is-${(user?.role ?? '').toLowerCase()}`}>{roleLabel}</span>
                        {kyc && kyc.status !== 'none' && (() => {
                            const meta = kycStatusMeta(kyc)
                            const Icon = meta.icon
                            return (
                                <span className={`settings-kyc-badge ${meta.cls}`}>
                                    <Icon /> {meta.label}
                                </span>
                            )
                        })()}
                    </div>
                    <p className='settings-hero-email'>{user?.email}</p>
                    <div className='settings-hero-stats'>
                        <div>
                            <span className='settings-hero-stat-label'>Member since</span>
                            <span className='settings-hero-stat-value'>{user ? formatMemberSince(user.created_at) : '—'}</span>
                        </div>
                        <div className='settings-hero-stat-divider' />
                        <div>
                            <span className='settings-hero-stat-label'>Credit score</span>
                            <span className='settings-hero-stat-value'>
                                {scoreEligible && creditScore ? <>{creditScore.score}<i>/{CREDIT_SCORE_MAX}</i></> : '—'}
                            </span>
                        </div>
                        <div className='settings-hero-stat-divider' />
                        <div>
                            <span className='settings-hero-stat-label'>User ID</span>
                            <span className='settings-hero-stat-value'>{user ? shortUserId(user.id) : '—'}</span>
                        </div>
                    </div>
                </div>

            </section>

            <section className='settings-card settings-card-appearance'>
                <div className='settings-card-head'>
                    <span className='settings-card-icon is-accent'><SunMedium /></span>
                    <h2>Appearance</h2>
                </div>
                <div className='settings-theme-grid' role='radiogroup' aria-label='Theme'>
                    {THEMES.map(opt => (
                        <button
                            key={opt.key}
                            type='button'
                            role='radio'
                            className={`settings-theme-opt${theme === opt.key ? ' is-on' : ''}`}
                            aria-checked={theme === opt.key}
                            onClick={() => setTheme(opt.key)}
                        >
                            <span className={`settings-theme-prev is-${opt.key}`} aria-hidden='true'><i /><b /></span>
                            <span className='settings-theme-name'>{opt.label}</span>
                        </button>
                    ))}
                </div>
            </section>

            {/*
                Four cards in DOM order — Credit, Identity, Wallets, Account —
                laid out by `.settings-grid`'s auto-fit columns, same order the
                mockup uses. Wallets only renders once scoreEligible; when it's
                absent, Account simply auto-places into the row behind it
                instead of leaving a hole. `align-items: stretch` (the grid
                default) makes Credit/Identity/Wallets — the three cards that
                land in row 1 — match the row's tallest card.
            */}
            <div className='settings-grid'>
                <section className='settings-card settings-card-credit'>
                    <div className='settings-card-head'>
                        <span className='settings-card-icon is-accent'><Gauge /></span>
                        <h2>Credit score</h2>
                        {scoreEligible && creditScore && (
                            <span className='settings-pill is-accent'>{creditTier(creditScore.score)}</span>
                        )}
                    </div>
                    {!scoreEligible ? (
                        <p className='settings-muted'>Your credit score becomes available once your identity is verified.</p>
                    ) : creditLoading ? (
                        <CreditScoreSkeleton />
                    ) : creditError || !creditScore ? (
                        <p className='settings-muted'>Couldn’t load your credit score. Please try again later.</p>
                    ) : (
                        <div className='settings-score'>
                            <div className='settings-score-arc'>
                                <svg viewBox='0 0 220 124' width='100%'>
                                    <path d='M14,114 A96,96 0 0 1 206,114' fill='none' stroke='rgba(255,255,255,.08)' strokeWidth='15' strokeLinecap='round' />
                                    <path
                                        d='M14,114 A96,96 0 0 1 206,114'
                                        fill='none'
                                        stroke='var(--auth-primary)'
                                        strokeWidth='15'
                                        strokeLinecap='round'
                                        pathLength={100}
                                        strokeDasharray={`${(creditScore.score / CREDIT_SCORE_MAX) * 100} 100`}
                                    />
                                </svg>
                                <div className='settings-score-arc-value'>
                                    {creditScore.score}<span>/{CREDIT_SCORE_MAX}</span>
                                    <p>{creditTier(creditScore.score).toUpperCase()}</p>
                                </div>
                            </div>
                            <div className='settings-score-axis'>
                                <span>0</span><span>Fair</span><span>Strong</span><span>{CREDIT_SCORE_MAX}</span>
                            </div>
                            <p className='settings-muted'>Every account starts at 50. This will move as your borrowing and repayment history grows.</p>
                        </div>
                    )}
                </section>

                <IdentityCard kyc={kyc} loading={kycLoading} error={kycError} checkedAt={kycCheckedAt} />

                {scoreEligible && (
                    <Suspense fallback={<WalletsCardSkeleton />}>
                        <WalletsCard />
                    </Suspense>
                )}

                {/* Not gated on score: connecting a payout account is
                    something a member should be able to do before they ever
                    qualify to borrow, not a step wedged into the withdrawal.
                    Both rails are offered — a member needs only one, and the
                    engine pays out over whichever they connected. */}
                <PaypalCard />
                <StripeCard />

                <section className='settings-card settings-card-account'>
                    <div className='settings-card-head'>
                        <span className='settings-card-icon is-muted'><LogOut /></span>
                        <h2>Account</h2>
                    </div>

                    <div className='settings-device-row'>
                        <span className='settings-device-icon'><Monitor /></span>
                        <div className='settings-device-body'>
                            <p className='settings-device-title'>This device</p>
                            <p className='settings-device-meta'>Signed in · Active now</p>
                        </div>
                        <span className='settings-device-dot' aria-hidden='true' />
                    </div>

                    <p className='settings-muted'>Sign out of PrimeLendRow on this device. Your connected wallets stay linked.</p>
                    <button type='button' className='settings-signout' onClick={() => setConfirming(true)}>
                        <LogOut /> Sign out
                    </button>
                </section>
            </div>

            {confirming && (
                <div className='logout-confirm-overlay'>
                    <div className='sidebar-logout-confirm' role='dialog' aria-label='Confirm log out'>
                        <p>Sign out of PrimeLendRow?</p>
                        <div className='sidebar-logout-confirm-actions'>
                            <button type='button' className='sidebar-logout-cancel' onClick={() => setConfirming(false)}>
                                Cancel
                            </button>
                            <button type='button' className='sidebar-logout-confirm-btn' onClick={performLogout}>
                                Sign out
                            </button>
                        </div>
                    </div>
                </div>
            )}

            {loggingOut && (
                <div className='logout-overlay' role='status' aria-live='polite'>
                    <div className='logout-overlay-mark'><img src={LOGO} alt='' /></div>
                    <div className='logout-spinner' aria-hidden='true' />
                    <p>Signing you out…</p>
                </div>
            )}
        </main>
    )
}

export default Settings
