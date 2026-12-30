// Invoked only by the private loan queue (src/api/lending/registry/worker.rs).
// Signs one loan update, or finds out what became of one signed earlier.
import * as sdk from '@stellar/stellar-sdk'
import { isDeepStrictEqual } from 'node:util'
import { pathToFileURL } from 'node:url'
import { readFileSync } from 'node:fs'
import { bytes, checkTransaction, hash, network, read, u64, xdr } from './identity_registry.mjs'

const { ScVal, ScMapEntry } = sdk.xdr
// This contract stores more than the identity registry does, and now and then a
// transaction also pays to keep the contract itself stored.
const MAX_FEE = 100000000n // 10 Testnet XLM
const PRODUCTS = { deposit_backed: 'DepositBacked', xlm_collateral: 'XlmCollateral', guarantor: 'Guarantor' }

const i128 = n => sdk.nativeToScVal(BigInt(n), { type: 'i128' })
const address = a => sdk.Address.fromString(a).toScVal()
const variant = (name, ...values) => ScVal.scvVec([ScVal.scvSymbol(name), ...values])
// A contract struct is a map with its field names in order.
export const struct = fields => ScVal.scvMap(Object.keys(fields).sort().map(field =>
    new ScMapEntry({ key: ScVal.scvSymbol(field), val: fields[field] })))
const loanId = uuid => {
    const hex = uuid.replaceAll('-', '')
    if (!/^[a-f0-9]{32}$/.test(hex)) throw Error('invalid loan ID')
    return ScVal.scvBytes(Buffer.from(hex, 'hex'))
}
const terms = t => {
    if (!Object.hasOwn(PRODUCTS, t.product)) throw Error('unknown product')
    return struct({
        product: variant(PRODUCTS[t.product]), principal: i128(t.principal), rate_bps: ScVal.scvU32(t.rate_bps),
        term_months: ScVal.scvU32(t.term_months), policy_version: u64(t.policy_version),
    })
}
const collateral = c => c === null ? variant('None')
    : variant('Xlm', struct({ vault: address(c.vault), wallet: address(c.wallet) }))
const date = t => t === null ? ScVal.scvVoid() : u64(t)
// Only loans that aren't over are copied in.
const COPIED = { active: 'Active', defaulted: 'Defaulted', reconciling: 'Reconciling' }
const copy = l => {
    if (!Object.hasOwn(COPIED, l.status)) throw Error('unknown status')
    return {
        member_hash: bytes(l.member_hash), terms: terms(l.terms), collateral: collateral(l.collateral),
        status: variant(COPIED[l.status]), principal_outstanding: i128(l.principal_outstanding), unsettled: i128(l.unsettled),
        created_at: u64(l.created_at), disbursed_at: date(l.disbursed_at), defaulted_at: date(l.defaulted_at), closed_at: date(l.closed_at),
    }
}

// What each update passes after the loan ID, and what the contract's own record
// has to say once it is confirmed.
const ACTIONS = {
    // The contract sets the last two itself.
    import_loan: a => [[struct({ ...copy(a), imported_at: ScVal.scvVoid(), updated_at: u64(0) })], copy(a)],
    reserve: a => [[bytes(a.member_hash), terms(a.terms), collateral(a.collateral)], {
        status: variant('Pending'), member_hash: bytes(a.member_hash), terms: terms(a.terms), collateral: collateral(a.collateral),
    }],
    activate: a => [[u64(a.disbursed_at)], { status: variant('Active'), disbursed_at: u64(a.disbursed_at) }],
    reduce_principal: a => [[i128(a.outstanding), i128(a.amount)], { principal_outstanding: i128(a.outstanding - a.amount) }],
    close: a => [[u64(a.closed_at)], { status: variant('Closed'), closed_at: u64(a.closed_at) }],
    decline: () => [[], { status: variant('Declined') }],
    cancel: () => [[], { status: variant('Cancelled') }],
    mark_defaulted: a => [[u64(a.defaulted_at)], { status: variant('Defaulted'), defaulted_at: u64(a.defaulted_at) }],
    reopen: a => [[i128(a.unsettled)], { status: variant('Reconciling'), unsettled: i128(a.unsettled) }],
    settle: a => [[i128(a.unsettled), i128(a.amount)], { unsettled: i128(a.unsettled - a.amount) }],
    reconcile: a => [[u64(a.closed_at)], { status: variant('Reconciled'), closed_at: u64(a.closed_at) }],
}
function action({ name, args = {} }) {
    if (!Object.hasOwn(ACTIONS, name)) throw Error('unknown action')
    // Centavos and dates are exact in JavaScript only up to 2^53.
    if (Object.values({ ...args, ...args.terms }).some(v => typeof v === 'number' && !Number.isSafeInteger(v)))
        throw Error('inexact number')
    return ACTIONS[name](args)
}

export const invocation = v =>
    new sdk.Contract(v.contract).call(v.action.name, loanId(v.loan_id), ...action(v.action)[0])
export const outcome = v => action(v.action)[1]
const recorded = (loan, v) => Object.entries(outcome(v)).every(([field, value]) =>
    isDeepStrictEqual(loan?.[field], sdk.scValToNative(value)))

export async function processJob({ call: v, valid_until, created_at, min_ledger, envelope, tx_hash }, rpc, key, pinned, now) {
    if (v.network !== 'testnet' || v.contract !== pinned || (await rpc.getNetwork()).passphrase !== network)
        throw Error('registry mismatch')
    const op = invocation(v)
    const signed_at = valid_until - 300
    const account = await rpc.getAccount(key.publicKey())
    const c = new sdk.Contract(pinned)
    if ((await read(rpc, account, c.call('get_config'))).admin !== key.publicKey()) throw Error('wrong signer')
    if (!envelope) {
        if (tx_hash || now < signed_at || now >= valid_until) throw Error('outside signing window')
        const tx = new sdk.TransactionBuilder(account, { networkPassphrase: network, fee: sdk.BASE_FEE })
            .addOperation(op).setTimebounds(0, valid_until).build()
        let simulated = await rpc.simulateTransaction(tx)
        if (sdk.rpc.Api.isSimulationError(simulated)) {
            // A node that is behind may not know the loan, the verification or
            // the locked XLM yet. Only one that has caught up can refuse.
            const clock = await rpc.getTransaction(hash(tx))
            simulated = await rpc.simulateTransaction(tx)
            const refusal = /^HostError: Error\(Contract, #(\d+)\)/.exec(simulated.error ?? '')
            if (!refusal || !(Number(clock.latestLedgerCloseTime) >= created_at)
                || !(simulated.latestLedger >= Math.max(min_ledger, clock.latestLedger))) throw Error('no usable answer')
            return { state: 'refused', code: Number(refusal[1]) }
        }
        const prepared = sdk.rpc.assembleTransaction(tx, simulated).build()
        checkTransaction(prepared, op, { valid_until }, key, MAX_FEE)
        prepared.sign(key)
        return { state: 'prepared', tx_hash: hash(prepared), envelope: prepared.toXDR() }
    }
    const tx = sdk.TransactionBuilder.fromXDR(envelope, network)
    checkTransaction(tx, op, { valid_until }, key, MAX_FEE)
    if (hash(tx) !== tx_hash || tx.signatures.length !== 1
        || !key.verify(tx.hash(), tx.signatures[0].signature())) throw Error('transaction mismatch')
    const receipt = await rpc.getTransaction(tx_hash)
    if (receipt.status === 'NOT_FOUND') {
        if (Number(receipt.latestLedgerCloseTime) >= valid_until) {
            // It is safe to sign again only when RPC history covers the entire submission window.
            return { state: Number(receipt.oldestLedgerCloseTime) <= signed_at ? 'lost' : 'pending' }
        }
        if (now < valid_until) {
            const sent = await rpc.sendTransaction(tx)
            if (sent.hash !== tx_hash) throw Error('submission hash mismatch')
        }
        return { state: 'pending' }
    }
    if (receipt.txHash !== tx_hash || receipt.feeBump || xdr(receipt.envelopeXdr) !== envelope)
        throw Error('wrong transaction')
    // It changed nothing. Signing again asks the contract for its reason.
    if (receipt.status === 'FAILED') return { state: 'lost' }
    if (receipt.status !== 'SUCCESS' || !Number.isSafeInteger(receipt.ledger) || receipt.ledger <= 0
        || !(receipt.createdAt < valid_until)) throw Error('unconfirmed')
    const loan = await read(rpc, account, c.call('get_loan', loanId(v.loan_id)), receipt.ledger)
    if (!recorded(loan, v)) throw Error('loan mismatch')
    return { state: 'confirmed', tx_hash, ledger: receipt.ledger }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    try {
        const url = process.env.SOROBAN_RPC_URL || 'https://soroban-testnet.stellar.org'
        if (new URL(url).protocol !== 'https:') throw Error('HTTPS required')
        const rpc = new sdk.rpc.Server(url, { timeout: 8000 })
        const key = sdk.Keypair.fromSecret(process.env.LOAN_REGISTRY_SIGNER_SECRET)
        const result = await processJob(JSON.parse(readFileSync(0, 'utf8')), rpc, key,
            process.env.LOAN_REGISTRY_CONTRACT_ID, Math.floor(Date.now()/1000))
        process.stdout.write(JSON.stringify(result))
    } catch {
        // SDK and RPC errors may contain transaction bodies.
        process.exitCode = 1
    }
}
