// Invoked only by the private outbox worker. No raw KYC evidence or wallet data enters this process.
import { createRequire } from 'node:module'
import { pathToFileURL } from 'node:url'
import { readFileSync } from 'node:fs'
const require = createRequire(new URL('../../lr_frontend/package.json', import.meta.url))
const sdk = require('@stellar/stellar-sdk')
const network = sdk.Networks.TESTNET
const xdr = v => v.toXDR('base64')
const hash = tx => tx.hash().toString('hex')
const bytes = hex => {
    if (!/^[a-f0-9]{64}$/.test(hex)) throw Error('invalid digest')
    return sdk.xdr.ScVal.scvBytes(Buffer.from(hex, 'hex'))
}
const u64 = n => sdk.nativeToScVal(BigInt(n), { type: 'u64' })

export function invocation(v) {
    const result = sdk.xdr.ScVal.scvMap(['expires_at', 'session_hash', 'valid_until', 'verified_at'].map(field =>
        new sdk.xdr.ScMapEntry({
            key: sdk.xdr.ScVal.scvSymbol(field),
            val: field === 'session_hash' ? bytes(v[field]) : u64(v[field]),
        })))
    const contract = new sdk.Contract(v.contract)
    const member = bytes(v.member_hash)
    return v.expected_revision === 0
        ? contract.call('record_identity', member, result)
        : contract.call('renew_identity', member, sdk.xdr.ScVal.scvU32(v.expected_revision), result)
}

async function read(rpc, account, operation, minLedger = 0) {
    const tx = new sdk.TransactionBuilder(new sdk.Account(account.accountId(), account.sequenceNumber()),
        { networkPassphrase: network, fee: sdk.BASE_FEE }).addOperation(operation).setTimeout(60).build()
    const response = await rpc.simulateTransaction(tx)
    if (!sdk.rpc.Api.isSimulationSuccess(response) || sdk.rpc.Api.isSimulationRestore(response)
        || !response.result || !(response.latestLedger >= minLedger)) throw Error('read unavailable')
    return sdk.scValToNative(response.result.retval)
}

function checkTransaction(tx, op, v, key) {
    const [actual] = tx.operations
    const fn = op.body().invokeHostFunctionOp().hostFunction()
    const root = actual.auth?.[0]?.rootInvocation()
    if (tx.source !== key.publicKey() || tx.operations.length !== 1 || actual.source
        || actual.type !== 'invokeHostFunction' || xdr(actual.func) !== xdr(fn)
        || actual.auth?.length !== 1 || actual.auth[0].credentials().switch().name !== 'sorobanCredentialsSourceAccount'
        || root.subInvocations().length || xdr(root.function().contractFn()) !== xdr(fn.invokeContract())
        || Number(tx.timeBounds?.maxTime) !== v.valid_until || BigInt(tx.fee) > 10000000n) {
        throw Error('unexpected signed transaction')
    }
}

export async function processJob({ invocation: v, envelope, tx_hash }, rpc, key, pinned, now) {
    if (v.network !== 'testnet' || v.contract !== pinned || (await rpc.getNetwork()).passphrase !== network)
        throw Error('registry mismatch')
    const op = invocation(v)
    const c = new sdk.Contract(pinned)
    const account = await rpc.getAccount(key.publicKey())
    if (await read(rpc, account, c.call('get_admin')) !== key.publicKey()) throw Error('wrong signer')
    if (!envelope) {
        if (tx_hash || now < v.verified_at || now >= v.valid_until) throw Error('outside signing window')
        const tx = new sdk.TransactionBuilder(account, { networkPassphrase: network, fee: sdk.BASE_FEE })
            .addOperation(op).setTimebounds(0, v.valid_until).build()
        // prepareTransaction simulates and assembles the resource footprint and fee before signing.
        const prepared = await rpc.prepareTransaction(tx)
        checkTransaction(prepared, op, v, key)
        prepared.sign(key)
        return { state: 'prepared', tx_hash: hash(prepared), envelope: prepared.toXDR() }
    }
    const tx = sdk.TransactionBuilder.fromXDR(envelope, network)
    checkTransaction(tx, op, v, key)
    if (hash(tx) !== tx_hash || tx.signatures.length !== 1
        || !key.verify(tx.hash(), tx.signatures[0].signature())) throw Error('transaction mismatch')
    const receipt = await rpc.getTransaction(tx_hash)
    if (receipt.status === 'NOT_FOUND') {
        if (Number(receipt.latestLedgerCloseTime) >= v.valid_until) {
            // Only declare failure when RPC history covers the entire submission window.
            return { state: Number(receipt.oldestLedgerCloseTime) <= v.verified_at ? 'failed' : 'pending' }
        }
        if (now < v.valid_until) {
            const sent = await rpc.sendTransaction(tx)
            if (sent.hash !== tx_hash) throw Error('submission hash mismatch')
        }
        return { state: 'pending' }
    }
    if (receipt.txHash !== tx_hash || receipt.feeBump || xdr(receipt.envelopeXdr) !== envelope)
        throw Error('wrong transaction')
    if (receipt.status === 'FAILED') return { state: 'failed' }
    if (receipt.status !== 'SUCCESS' || !Number.isSafeInteger(receipt.ledger) || receipt.ledger <= 0
        || !(receipt.createdAt >= v.verified_at && receipt.createdAt < v.valid_until)) throw Error('unconfirmed')
    const stored = await read(rpc, account, c.call('get_identity', bytes(v.member_hash)), receipt.ledger)
    if (stored?.revision !== v.expected_revision + 1 || stored.verified_at !== BigInt(v.verified_at)
        || stored.expires_at !== BigInt(v.expires_at)) throw Error('identity mismatch')
    return { state: 'confirmed', tx_hash, ledger: receipt.ledger }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    try {
        const url = process.env.SOROBAN_RPC_URL || 'https://soroban-testnet.stellar.org'
        if (new URL(url).protocol !== 'https:') throw Error('HTTPS required')
        const rpc = new sdk.rpc.Server(url, { timeout: 8000 })
        const key = sdk.Keypair.fromSecret(process.env.CREDIT_IDENTITY_SIGNER_SECRET)
        const result = await processJob(JSON.parse(readFileSync(0, 'utf8')), rpc, key,
            process.env.CREDIT_IDENTITY_CONTRACT_ID, Math.floor(Date.now()/1000))
        process.stdout.write(JSON.stringify(result))
    } catch {
        // SDK and RPC errors may contain transaction bodies.
        process.exitCode = 1
    }
}
