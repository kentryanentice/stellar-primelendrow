import { usePublicRead } from './Lending/publicLoans'

/** One confirmed record in the registry: revision 1 is the first verification,
 *  and each one after it is a renewal. */
export type PublicConfirmation = {
    revision: number
    verified_at: number
    expires_at: number
    tx_hash: string
}

export type PublicVerification = {
    status: 'verified' | 'expired'
    expires_at: number
    renewals: number
    /** Oldest first. */
    history: PublicConfirmation[]
}

/** One loan, and the confirmed Stellar transactions that moved its XLM. A return
 *  or seizure that is still waiting is null. */
export type PublicLoanXlm = {
    /** Opens its public record. Missing on an engine from before it was added. */
    loan_id?: string
    status: 'unpaid' | 'paid'
    lock_tx_hash: string | null
    return_tx_hash: string | null
    seizure_tx_hash: string | null
}

/** This member's loans that the wallet backed with XLM. */
export type PublicWalletLoans = {
    unpaid: number
    paid: number
    /** The same loans, oldest first. Missing on an engine from before it was added. */
    xlm?: PublicLoanXlm[]
}

export type PublicWallet = {
    address: string
    /** Null when the wallet signed a listing that didn't cover its loans. */
    loans: PublicWalletLoans | null
}

/**
 * GET /public/credit-identities/{member_hash}/wallets (engine
 * `wallets::public`): a member's verification, and the addresses they chose to
 * list. The engine answers an unknown reference and an unconfirmed member the
 * same way. The optional fields are missing on an engine from before they were
 * added.
 */
export type PublicIdentity = {
    member_hash: string
    /** The registry contract. */
    registry?: string | null
    verification?: PublicVerification | null
    addresses: string[]
    wallets?: PublicWallet[]
}

// Pinned to testnet, like the Settings identity card: the registry and the
// wallets linked to it live there whatever VITE_STELLAR_NETWORK says.
const EXPLORER = 'https://stellar.expert/explorer/testnet'
export const testnetAccountLink = (address: string) => `${EXPLORER}/account/${address}`
export const testnetContractLink = (id: string) => `${EXPLORER}/contract/${id}`
export const testnetTxLink = (hash: string) => `${EXPLORER}/tx/${hash}`

/** Where anyone can see a credit identity's verification and public wallets. */
export const publicIdentityPath = (memberHash: string) => `/identity/${memberHash}`

export function usePublicIdentity(memberHash: string) {
    // A malformed reference can't name a member; don't ask the engine about it.
    const valid = /^[0-9a-f]{64}$/.test(memberHash)
    const read = usePublicRead<PublicIdentity>(valid ? `/public/credit-identities/${memberHash}/wallets` : null)
    const wallets: PublicWallet[] = read.data?.wallets
        ?? read.data?.addresses.map(address => ({ address, loans: null })) ?? []
    return { ...read, wallets, valid }
}
