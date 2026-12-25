import { usePublicRead } from './Lending/publicLoans'

/**
 * GET /public/credit-identities/{member_hash}/wallets (engine
 * `wallets::public`): the addresses a member chose to list. The engine answers
 * an unknown reference and a member with nothing public the same way, so an
 * empty list never says whether the member exists.
 */
export type PublicIdentity = {
    member_hash: string
    /** The registry contract. Missing on an engine from before it was added. */
    registry?: string | null
    addresses: string[]
}

// Pinned to testnet, like the Settings identity card: the registry and the
// wallets linked to it live there whatever VITE_STELLAR_NETWORK says.
const EXPLORER = 'https://stellar.expert/explorer/testnet'
export const testnetAccountLink = (address: string) => `${EXPLORER}/account/${address}`
export const testnetContractLink = (id: string) => `${EXPLORER}/contract/${id}`

/** Where anyone can see a credit identity's public wallets. */
export const publicIdentityPath = (memberHash: string) => `/identity/${memberHash}`

export function usePublicIdentity(memberHash: string) {
    // A malformed reference can't name a member; don't ask the engine about it.
    const valid = /^[0-9a-f]{64}$/.test(memberHash)
    const read = usePublicRead<PublicIdentity>(valid ? `/public/credit-identities/${memberHash}/wallets` : null)
    return { ...read, valid }
}
