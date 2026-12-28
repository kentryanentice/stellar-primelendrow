import { signTransactionXdr } from '../Wallet/wallet'
import { apiFetch } from '../apiFetch'
import { NETWORK_PASSPHRASE, RPC_URL, contractError, hexToBytes, sleep, uuidTo16Bytes } from './stellarLock'

/**
 * Brings a settled loan's XLM home. The wallet that locked the coins signs the
 * vault's `claim` once, and that one transaction records the repayment and
 * returns them.
 *
 * The engine signs a note saying this loan owes nothing, and the vault checks
 * it, so nothing here can take coins out early. The vault also pays the wallet
 * that locked and no other, whoever sends the call.
 */

const API = import.meta.env.VITE_API_URL ?? ''

/** The vault has nothing under this loan: an earlier return already landed. */
const LOCK_NOT_FOUND = 5

const REFUSALS: Record<number, string> = {
    13: 'The vault has this loan recorded as defaulted, so its XLM can’t be returned',
    15: 'This vault isn’t set up for returns yet. An administrator can return your XLM',
}

const WAITING = 'Your return was sent and the network is still confirming it. Try again in a minute'

export type ClaimResult = { message: string } | { error: string }

/** A return that was signed and sent, and when the network stops accepting it. */
type Sent = { hash: string; until: number }

const sentKey = (loanId: string) => `plr:claim:${NETWORK_PASSPHRASE}:${loanId}`

function savedClaim(loanId: string): Sent | null {
    try {
        const sent = JSON.parse(localStorage.getItem(sentKey(loanId)) ?? 'null') as Partial<Sent> | null
        return typeof sent?.hash === 'string' && typeof sent.until === 'number' ? { hash: sent.hash, until: sent.until } : null
    } catch { return null }
}

/** Without storage the return still works: the engine can find it on chain. */
function saveClaim(loanId: string, sent: Sent) {
    try { localStorage.setItem(sentKey(loanId), JSON.stringify(sent)) } catch { /* private mode */ }
}

function forgetClaim(loanId: string) {
    try { localStorage.removeItem(sentKey(loanId)) } catch { /* private mode */ }
}

const post = (path: string, body: object, csrfToken: string | null) => apiFetch(`${API}${path}`, {
    method: 'POST',
    credentials: 'include',
    headers: {
        'Content-Type': 'application/json',
        ...(csrfToken ? { 'x-csrf-token': csrfToken } : {}),
    },
    body: JSON.stringify(body),
})

/**
 * Has the engine record a return the chain already made. The engine reads the
 * transaction from Horizon, which can be a few seconds behind the network, so
 * "not proven yet" is asked again. Without a hash it searches the vault itself.
 */
async function confirmClaim(loanId: string, hash: string | undefined, csrfToken: string | null): Promise<ClaimResult> {
    let problem = ''
    for (let attempt = 0; attempt < 5; attempt++) {
        if (attempt > 0) await sleep(3000)
        try {
            const res = await post('/collateral/claim/confirm', { loan_id: loanId, tx_hash: hash }, csrfToken)
            if (res.ok) {
                forgetClaim(loanId)
                return await res.json() as { message: string }
            }
            problem = await res.text()
            if (res.status !== 422) break
        } catch (err) {
            problem = err instanceof Error ? err.message : ''
        }
    }
    return { error: `Your XLM has left the vault, but it couldn’t be recorded here yet. Try again in a minute.${problem ? ` (${problem})` : ''}` }
}

/** Signs and sends the return, or finishes one that was already sent. */
export async function claimCollateral(loanId: string, csrfToken: string | null): Promise<ClaimResult> {
    try {
        const sdk = await import('@stellar/stellar-sdk')
        const server = new sdk.rpc.Server(RPC_URL)

        // The page may have closed on an earlier one before hearing back.
        let earlier = savedClaim(loanId)
        if (earlier) {
            const { status } = await server.getTransaction(earlier.hash)
            if (status === 'SUCCESS') return await confirmClaim(loanId, earlier.hash, csrfToken)
            if (status === 'FAILED') {
                forgetClaim(loanId)
                earlier = null
            } else if (Date.now() < earlier.until) {
                return { error: WAITING }
            }
        }

        const res = await post('/collateral/claim', { loan_id: loanId }, csrfToken)
        if (!res.ok) return { error: await res.text() || 'Unable to return your XLM' }
        const note = await res.json() as { contract_id: string; wallet_address: string; signature: string }

        const account = await server.getAccount(note.wallet_address)
        const built = new sdk.TransactionBuilder(account, { fee: sdk.BASE_FEE, networkPassphrase: NETWORK_PASSPHRASE })
            .addOperation(new sdk.Contract(note.contract_id).call(
                'claim',
                sdk.nativeToScVal(uuidTo16Bytes(loanId), { type: 'bytes' }),
                sdk.nativeToScVal(hexToBytes(note.signature), { type: 'bytes' }),
            ))
            .setTimeout(180)
            .build()

        // The vault checks the note here, before the borrower is asked to sign.
        let prepared
        try {
            prepared = await server.prepareTransaction(built)
        } catch (err) {
            if (contractError(err) !== LOCK_NOT_FOUND) throw err
            // Returned from another device, or longer ago than the engine can
            // search, when the hash kept here is the only trace of it.
            const found = await confirmClaim(loanId, undefined, csrfToken)
            return 'error' in found && earlier ? await confirmClaim(loanId, earlier.hash, csrfToken) : found
        }

        const signed = await signTransactionXdr(prepared.toXDR(), note.wallet_address, NETWORK_PASSPHRASE)
        if ('error' in signed) return { error: signed.error }

        const transaction = sdk.TransactionBuilder.fromXDR(signed.signedTxXdr, NETWORK_PASSPHRASE)
        const hash = transaction.hash().toString('hex')
        // Kept before sending: a missing reply can still mean it went through.
        // The half minute covers a last-moment ledger.
        saveClaim(loanId, { hash, until: Number(prepared.timeBounds?.maxTime ?? 0) * 1000 + 30_000 })
        const sent = await server.sendTransaction(transaction)
        if (sent.status === 'ERROR' || sent.status === 'TRY_AGAIN_LATER') {
            forgetClaim(loanId)
            return { error: sent.status === 'ERROR' ? 'The network rejected the return. Try again' : 'The network is busy. Try again in a moment' }
        }

        for (let attempt = 0; attempt < 30; attempt++) {
            await sleep(2000)
            const { status } = await server.getTransaction(hash)
            if (status === 'SUCCESS') return await confirmClaim(loanId, hash, csrfToken)
            if (status === 'FAILED') {
                forgetClaim(loanId)
                return { error: 'The return failed on chain, so your XLM is still in the vault. Try again' }
            }
        }
        return { error: WAITING }
    } catch (err) {
        const code = contractError(err)
        if (code !== null && REFUSALS[code]) return { error: REFUSALS[code] }
        const text = err instanceof Error ? err.message : ''
        // The vault could not match the note to its key, this loan and itself.
        if (/Error\(Crypto,/.test(text)) return { error: 'The vault didn’t accept this loan’s repayment note. Please contact support' }
        return { error: text || 'Unable to return your XLM' }
    }
}
