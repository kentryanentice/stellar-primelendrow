import { useState } from 'react'
import { Wallet as WalletIcon, ShieldCheck, Unlink, Plus, Loader2, Globe, Lock, Repeat } from 'lucide-react'
import useWallets, { type Wallet } from '../../functions/Wallet/useWallets'
import { truncateAddress } from '../../functions/Wallet/wallet'
import { WalletsCardBody } from './Skeleton'

// connected_at is unix seconds (Utc::now().timestamp() server-side), same
// convention as Settings.tsx's own formatDate/formatMemberSince.
const formatConnected = (secs: number) =>
    new Date(secs * 1000).toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' })

/**
 * The Settings "Wallets" card: shows every wallet on file (the KYC-reviewed
 * one included, badged), lets the caller connect another, choose which
 * addresses are listed publicly, and disconnect any but the last. The last
 * one is replaced instead: the new wallet is linked first, then the old one
 * signs its removal (see lr_engine's wallets::disconnect). Each change is
 * signed by the wallet it changes. Lazy-loaded from Settings.tsx — the
 * wallet-connect SDKs this pulls in via useWallets/wallet shouldn't add
 * weight to every Settings visit.
 */
export default function WalletsCard() {
    const {
        wallets, memberHash, loading, error, connecting, disconnectingId, listingId,
        connectNewWallet, disconnectWallet, setListing,
    } = useWallets()
    const [label, setLabel] = useState('')
    const [publish, setPublish] = useState(false)
    const [confirmingId, setConfirmingId] = useState<string | null>(null)
    const [replacingId, setReplacingId] = useState<string | null>(null)

    const active = wallets.filter(w => w.status === 'active')
    const disconnected = wallets.filter(w => w.status !== 'active')
    const busy = connecting || disconnectingId !== null || listingId !== null
    // Listing only means something once the member hash is confirmed.
    const canList = memberHash !== null
    // The list itself says which step a replacement is on, so a cancelled
    // signature or a lost reply leaves nothing out of step.
    const replacing = active.find(w => w.id === replacingId)
    const readyToRemove = replacing !== undefined && active.length > 1

    const handleConnect = async () => {
        // A finished replacement must not reopen if that address returns.
        if (!replacing) setReplacingId(null)
        if (await connectNewWallet(label, canList && publish)) {
            setLabel('')
            setPublish(false)
        }
    }

    const handleDisconnect = async (wallet: Wallet) => {
        setConfirmingId(null)
        await disconnectWallet(wallet)
    }

    return (
        <section className='settings-card settings-card-wallets'>
            <div className='settings-card-head'>
                <span className='settings-card-icon is-accent'><WalletIcon /></span>
                <h2>Wallets</h2>
                <span className='settings-pill is-muted'>{active.length} connected</span>
            </div>

            {loading ? (
                <WalletsCardBody />
            ) : error ? (
                <p className='settings-muted'>Couldn’t load your wallets. Please try again later.</p>
            ) : (
                <>
                    {active.length === 0 ? (
                        <p className='settings-muted'>No wallets connected yet.</p>
                    ) : (
                        <ul className='settings-wallet-list'>
                            {active.map(w => (
                                <li key={w.id} className='settings-wallet-row'>
                                    <div className='settings-wallet-info'>
                                        <div className='settings-wallet-info-top'>
                                            <span className='settings-wallet-address' title={w.address}>{truncateAddress(w.address)}</span>
                                        </div>
                                        <div className='settings-wallet-meta-row'>
                                            {w.source === 'kyc_verified' && (
                                                <span className='settings-wallet-badge'><ShieldCheck /> KYC verified</span>
                                            )}
                                            {w.public && (
                                                <span className='settings-wallet-badge'><Globe /> Public</span>
                                            )}
                                            <span className='settings-wallet-meta'>
                                                {w.label ? `${w.label} · ` : ''}Connected {formatConnected(w.connected_at)}
                                            </span>
                                        </div>
                                    </div>
                                    {confirmingId === w.id ? (
                                        <div className='settings-wallet-confirm'>
                                            <span>Disconnect? Your wallet will ask you to sign.</span>
                                            <button type='button' onClick={() => handleDisconnect(w)} disabled={busy}>
                                                Yes
                                            </button>
                                            <button type='button' onClick={() => setConfirmingId(null)}>Cancel</button>
                                        </div>
                                    ) : (
                                        <div className='settings-wallet-actions'>
                                            {canList && (
                                                <button
                                                    type='button'
                                                    className='settings-wallet-action'
                                                    onClick={() => setListing(w, !w.public)}
                                                    disabled={busy}
                                                >
                                                    {listingId === w.id
                                                        ? <Loader2 className='settings-wallet-spin' />
                                                        : w.public ? <Lock /> : <Globe />}
                                                    {w.public ? 'Make private' : 'Make public'}
                                                </button>
                                            )}
                                            {active.length > 1 ? (
                                                <button
                                                    type='button'
                                                    className='settings-wallet-disconnect'
                                                    onClick={() => setConfirmingId(w.id)}
                                                    disabled={busy}
                                                >
                                                    {disconnectingId === w.id ? <Loader2 className='settings-wallet-spin' /> : <Unlink />}
                                                    Disconnect
                                                </button>
                                            ) : (
                                                <button
                                                    type='button'
                                                    className='settings-wallet-action'
                                                    onClick={() => setReplacingId(w.id)}
                                                    disabled={busy || replacing !== undefined}
                                                >
                                                    <Repeat /> Replace
                                                </button>
                                            )}
                                        </div>
                                    )}
                                </li>
                            ))}
                        </ul>
                    )}

                    {replacing && (
                        <div className='settings-wallet-replace' role='status'>
                            {readyToRemove ? (
                                <p>
                                    New wallet linked. To remove <b>{truncateAddress(replacing.address)}</b>, switch your
                                    wallet app back to it and sign. Your loans and collateral don’t change.
                                </p>
                            ) : (
                                <p>
                                    You need a linked wallet to renew your verification, so link the new one first. Switch
                                    your wallet app to it, then choose <b>Link wallet</b>.
                                </p>
                            )}
                            <div className='settings-wallet-actions'>
                                {readyToRemove && (
                                    <button
                                        type='button'
                                        className='settings-btn-primary'
                                        onClick={() => disconnectWallet(replacing)}
                                        disabled={busy}
                                    >
                                        {disconnectingId === replacing.id ? <Loader2 className='settings-wallet-spin' /> : <Unlink />}
                                        Sign removal
                                    </button>
                                )}
                                <button
                                    type='button'
                                    className='settings-wallet-action'
                                    onClick={() => setReplacingId(null)}
                                    disabled={busy}
                                >
                                    {readyToRemove ? 'Keep both' : 'Cancel'}
                                </button>
                            </div>
                        </div>
                    )}

                    {!readyToRemove && (
                        <>
                            <div className='settings-wallet-add'>
                                <input
                                    type='text'
                                    className='settings-wallet-label-input'
                                    placeholder='Label (optional)'
                                    value={label}
                                    onChange={e => setLabel(e.target.value)}
                                    maxLength={50}
                                    disabled={busy}
                                />
                                <button type='button' className='settings-btn-primary' onClick={handleConnect} disabled={busy}>
                                    {connecting ? <Loader2 className='settings-wallet-spin' /> : <Plus />}
                                    {connecting ? 'Connecting…' : replacing ? 'Link wallet' : 'Add wallet'}
                                </button>
                            </div>
                            {canList && (
                                <label className='settings-wallet-consent'>
                                    <input
                                        type='checkbox'
                                        checked={publish}
                                        onChange={e => setPublish(e.target.checked)}
                                        disabled={busy}
                                    />
                                    <span>
                                        List the new address publicly. Anyone can look it up under your public member hash,
                                        with how many paid and unpaid loans it backed and the Stellar transactions that
                                        locked, returned or seized its XLM. The public loan records show the same
                                        transactions with each loan’s amount and payments. You can make it private again at
                                        any time.
                                    </span>
                                </label>
                            )}
                        </>
                    )}

                    {disconnected.length > 0 && (
                        <details className='settings-wallet-history'>
                            <summary>Previously connected ({disconnected.length})</summary>
                            <ul className='settings-wallet-list is-history'>
                                {disconnected.map(w => (
                                    <li key={w.id} className='settings-wallet-row is-disconnected'>
                                        <div className='settings-wallet-info'>
                                            <div className='settings-wallet-info-top'>
                                                <span className='settings-wallet-address' title={w.address}>{truncateAddress(w.address)}</span>
                                            </div>
                                            <div className='settings-wallet-meta-row'>
                                                {w.source === 'kyc_verified' && (
                                                    <span className='settings-wallet-badge'><ShieldCheck /> KYC verified</span>
                                                )}
                                                <span className='settings-wallet-meta'>
                                                    {w.label ? `${w.label} · ` : ''}Disconnected {w.disconnected_at ? formatConnected(w.disconnected_at) : ''}
                                                </span>
                                            </div>
                                        </div>
                                    </li>
                                ))}
                            </ul>
                        </details>
                    )}
                </>
            )}
        </section>
    )
}
