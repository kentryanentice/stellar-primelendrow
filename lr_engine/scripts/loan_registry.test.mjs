import { test } from 'node:test'
import assert from 'node:assert/strict'
import * as sdk from '@stellar/stellar-sdk'
import { invocation, outcome, processJob, struct } from './loan_registry.mjs'
import { mock } from './loan_registry.fixture.mjs'

const key = sdk.Keypair.random()
const pinned = sdk.StrKey.encodeContract(Buffer.alloc(32, 3))
const vault = sdk.StrKey.encodeContract(Buffer.alloc(32, 4))
const wallet = sdk.Keypair.random().publicKey()
const at = 1800000000
const window = { valid_until: at + 300, created_at: at, min_ledger: 90 }
const terms = { product: 'xlm_collateral', principal: 500000, rate_bps: 200, term_months: 3, policy_version: 7 }
const call = (name, args) => ({
    network: 'testnet', contract: pinned, loan_id: '0a1b2c3d-0000-4000-8000-00000000ff01', step: 0,
    action: args ? { name, args } : { name },
})
const reserve = call('reserve', { member_hash: 'ab'.repeat(32), terms, collateral: { vault, wallet } })
const run = (rpc, job, now = at) => processJob({ call: reserve, ...window, ...job }, rpc, key, pinned, now)
const landed = (signed, change) => ({ status: 'SUCCESS', ledger: 96, txHash: signed.tx_hash, createdAt: at + 10,
    envelopeXdr: sdk.xdr.TransactionEnvelope.fromXDR(signed.envelope, 'base64'), ...change })

test('each update is encoded the way the contract declares it', () => {
    const read = v => {
        const fn = invocation(v).body().invokeHostFunctionOp().hostFunction().invokeContract()
        const [id, ...args] = fn.args().map(sdk.scValToNative)
        assert.equal(id.toString('hex'), '0a1b2c3d00004000800000000000ff01')
        return [fn.functionName().toString(), ...args]
    }
    const [name, member, sent, collateral] = read(reserve)
    assert.equal(name, 'reserve')
    assert.equal(member.toString('hex'), 'ab'.repeat(32))
    assert.deepEqual(sent, { policy_version: 7n, principal: 500000n, product: ['XlmCollateral'], rate_bps: 200, term_months: 3 })
    assert.deepEqual(collateral, ['Xlm', { vault, wallet }])
    const plain = { ...reserve.action.args, terms: { ...terms, product: 'deposit_backed' }, collateral: null }
    assert.deepEqual(read(call('reserve', plain))[3], ['None'])
    for (const [action, args, expected] of [
        ['activate', { disbursed_at: at }, [BigInt(at)]],
        ['reduce_principal', { outstanding: 500000, amount: 200000 }, [500000n, 200000n]],
        ['close', { closed_at: at }, [BigInt(at)]],
        ['decline', undefined, []],
        ['cancel', undefined, []],
        ['mark_defaulted', { defaulted_at: at }, [BigInt(at)]],
        ['reopen', { unsettled: 0 }, [0n]],
        ['settle', { unsettled: 90000, amount: 40000 }, [90000n, 40000n]],
        ['reconcile', { closed_at: at }, [BigInt(at)]],
    ]) assert.deepEqual(read(call(action, args)), [action, ...expected])
    for (const bad of [call('open', { imported: 0 }), call('constructor'), call('reopen', { unsettled: 2 ** 53 }),
        call('reserve', { ...plain, terms: { ...terms, product: 'toString' } }), { ...call('cancel'), loan_id: 'zz' }])
        assert.throws(() => invocation(bad))
})

test('a copied loan is encoded as the contract itself stores it', async () => {
    // The real contract's record of this loan, copied in at 1700000000. The
    // engine's own reader is tested on the same one (registry/import.rs).
    const stored = 'AAAAEQAAAAEAAAAMAAAADwAAAAljbG9zZWRfYXQAAAAAAAABAAAADwAAAApjb2xsYXRlcmFsAAAAAAAQAAAAAQAAAAIAAAAPAAAAA1hsbQAAAAARAAAAAQAAAAIAAAAPAAAABXZhdWx0AAAAAAAAEgAAAAEZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGQAAAA8AAAAGd2FsbGV0AAAAAAASAAAAAAAAAAAGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgAAAA8AAAAKY3JlYXRlZF9hdAAAAAAABQAAAABlU83YAAAADwAAAAxkZWZhdWx0ZWRfYXQAAAAFAAAAAGVT3XgAAAAPAAAADGRpc2J1cnNlZF9hdAAAAAUAAAAAZVPRwAAAAA8AAAALaW1wb3J0ZWRfYXQAAAAABQAAAABlU/EAAAAADwAAAAttZW1iZXJfaGFzaAAAAAANAAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAAAADwAAABVwcmluY2lwYWxfb3V0c3RhbmRpbmcAAAAAAAAKAAAAAAAAAAAAAAAAAAAAAAAAAA8AAAAGc3RhdHVzAAAAAAAQAAAAAQAAAAEAAAAPAAAAC1JlY29uY2lsaW5nAAAAAA8AAAAFdGVybXMAAAAAAAARAAAAAQAAAAUAAAAPAAAADnBvbGljeV92ZXJzaW9uAAAAAAAFAAAAAAAAAAEAAAAPAAAACXByaW5jaXBhbAAAAAAAAAoAAAAAAAAAAAAAAAAAB6EgAAAADwAAAAdwcm9kdWN0AAAAABAAAAABAAAAAQAAAA8AAAANWGxtQ29sbGF0ZXJhbAAAAAAAAA8AAAAIcmF0ZV9icHMAAAADAAAAyAAAAA8AAAALdGVybV9tb250aHMAAAAAAwAAAAMAAAAPAAAACXVuc2V0dGxlZAAAAAAAAAoAAAAAAAAAAAAAAAAAAC7gAAAADwAAAAp1cGRhdGVkX2F0AAAAAAAFAAAAAGVT8QA='
    const loan = {
        member_hash: '01'.repeat(32), terms: { ...terms, policy_version: 1 },
        collateral: { vault: sdk.StrKey.encodeContract(Buffer.alloc(32, 25)), wallet: sdk.StrKey.encodeEd25519PublicKey(Buffer.alloc(32, 6)) },
        status: 'reconciling', principal_outstanding: 0, unsettled: 12000,
        created_at: 1699991000, disbursed_at: 1699992000, defaulted_at: 1699995000, closed_at: null,
    }
    const copy = call('import_loan', loan)
    const imported = sdk.nativeToScVal(1700000000n, { type: 'u64' })
    assert.equal(struct({ ...outcome(copy), imported_at: imported, updated_at: imported }).toXDR('base64'), stored)
    // What is sent has the same fields, and leaves those two to the contract.
    const sent = invocation(copy).body().invokeHostFunctionOp().hostFunction().invokeContract().args()
    assert.equal(sent.length, 2)
    assert.equal(sent[1].toXDR('base64'),
        struct({ ...outcome(copy), imported_at: sdk.xdr.ScVal.scvVoid(), updated_at: sdk.nativeToScVal(0n, { type: 'u64' }) }).toXDR('base64'))

    // Confirmed only if every field arrived as it was sent.
    const rpc = mock(key, at)
    const signed = await run(rpc, { call: copy })
    rpc.getTransaction = async () => landed(signed)
    const stands = sdk.xdr.ScVal.fromXDR(stored, 'base64')
    rpc.loan = stands
    assert.equal((await run(rpc, { ...signed, call: copy })).state, 'confirmed')
    for (const [field, value] of Object.entries(outcome(call('import_loan', {
        member_hash: '02'.repeat(32), terms, collateral: null, status: 'active', principal_outstanding: 1, unsettled: 1,
        created_at: 1, disbursed_at: 1, defaulted_at: null, closed_at: 1,
    })))) {
        rpc.loan = struct({ ...outcome(copy), [field]: value })
        await assert.rejects(run(rpc, { ...signed, call: copy }), /loan mismatch/, field)
    }
    // Loans that are over, or were never paid out, aren't copied.
    for (const status of ['closed', 'pending', 'toString'])
        assert.throws(() => invocation(call('import_loan', { ...loan, status })))
    assert.throws(() => invocation(call('import_loan', { ...loan, unsettled: 2 ** 53 })))
})

test('stored before sent, retried with the same bytes, confirmed only when the contract agrees', async () => {
    const rpc = mock(key, at)
    const signed = await run(rpc, {})
    assert.equal(signed.state, 'prepared')
    assert.equal(rpc.sent.length, 0)
    assert.equal((await run(rpc, signed)).state, 'pending')
    await run(rpc, signed)
    assert.deepEqual(rpc.sent, [signed.envelope, signed.envelope])

    rpc.getTransaction = async () => landed(signed)
    await assert.rejects(run(rpc, signed), /mismatch/) // no such loan on the contract
    const other = { member_hash: 'cd'.repeat(32) }
    rpc.loan = struct(outcome(call('reserve', { ...reserve.action.args, ...other })))
    await assert.rejects(run(rpc, signed), /mismatch/)
    rpc.loan = struct(outcome(reserve))
    assert.deepEqual(await run(rpc, signed, at + 900), { state: 'confirmed', tx_hash: signed.tx_hash, ledger: 96 })
    rpc.getTransaction = async () => landed(signed, { ledger: 98 }) // the node read from is behind
    await assert.rejects(run(rpc, signed))
    const another = await run(mock(key, at), { call: call('cancel') })
    for (const change of [{ txHash: 'other' }, { envelopeXdr: landed(another).envelopeXdr }]) {
        rpc.getTransaction = async () => landed(signed, change)
        await assert.rejects(run(rpc, signed), /wrong transaction/)
    }
    assert.equal(rpc.sent.length, 2)
})

test('a payment is confirmed by the balance it leaves', async () => {
    const payment = call('reduce_principal', { outstanding: 500000, amount: 200000 })
    const rpc = mock(key, at)
    const signed = await run(rpc, { call: payment })
    rpc.getTransaction = async () => landed(signed)
    for (const [left, agrees] of [[300000n, true], [500000n, false]]) {
        rpc.loan = struct({ principal_outstanding: sdk.nativeToScVal(left, { type: 'i128' }) })
        const result = run(rpc, { ...signed, call: payment })
        if (agrees) assert.equal((await result).state, 'confirmed')
        else await assert.rejects(result)
    }
})

test('only a node that has caught up can refuse for the contract', async () => {
    const refusal = 'HostError: Error(Contract, #7)\n\nEvent log'
    assert.deepEqual(await run(mock(key, at, { refusal }), {}), { state: 'refused', code: 7 })
    // Before the update was queued, or behind a ledger already confirmed.
    await assert.rejects(run(mock(key, at - 1, { refusal }), {}))
    await assert.rejects(run(mock(key, at, { refusal }), { min_ledger: 98 }))
    await assert.rejects(run(Object.assign(mock(key, at, { refusal }), { ledger: 96 }), {}))
    // Anything that isn't the contract's own error is no answer.
    for (const error of ['HostError: Error(Budget, ExceededLimit)', 'HostError: Error(Storage, MissingValue)\nError(Contract, #7)'])
        await assert.rejects(run(mock(key, at, { refusal: error }), {}))
    // It knew by the time it was asked again.
    const rpc = mock(key, at, { refusal })
    rpc.getTransaction = async () => { rpc.refusal = null; return { latestLedger: 97, latestLedgerCloseTime: at } }
    await assert.rejects(run(rpc, {}))
    assert.equal((await run(rpc, {})).state, 'prepared')
})

test('signed again only when it is certain that it changed nothing', async () => {
    const rpc = mock(key, at)
    const signed = await run(rpc, {})
    // The time is up here, but not yet on the node: too late to send, too early to tell.
    assert.equal((await run(rpc, signed, at + 300)).state, 'pending')
    for (const [oldest, state] of [[at + 1, 'pending'], [at, 'lost']]) {
        rpc.getTransaction = async () => ({ status: 'NOT_FOUND', latestLedgerCloseTime: at + 300, oldestLedgerCloseTime: oldest })
        assert.equal((await run(rpc, signed, at + 300)).state, state)
    }
    rpc.getTransaction = async () => landed(signed, { status: 'FAILED' })
    assert.equal((await run(rpc, signed)).state, 'lost')
    assert.equal(rpc.sent.length, 0)
})

test('deny an altered update, another contract, network or signer, a late start and a high fee', async () => {
    const rpc = mock(key, at)
    const signed = await run(rpc, {})
    const args = reserve.action.args
    for (const changed of [
        { ...reserve, network: 'public' }, { ...reserve, contract: vault }, call('cancel'),
        { ...reserve, loan_id: '0a1b2c3d-0000-4000-8000-00000000ff02' },
        call('reserve', { ...args, terms: { ...terms, principal: 500001 } }),
        call('reserve', { ...args, collateral: { vault, wallet: key.publicKey() } }),
    ]) await assert.rejects(run(rpc, { ...signed, call: changed }))
    await assert.rejects(run(rpc, { ...signed, valid_until: at + 600 }))
    await assert.rejects(run(rpc, {}, at + 300))
    await assert.rejects(run(rpc, { call: { ...reserve, contract: vault } }), /registry mismatch/)
    await assert.rejects(run(rpc, { ...signed, tx_hash: '0'.repeat(64) }), /transaction mismatch/)
    const stranger = sdk.Keypair.random()
    const forged = sdk.TransactionBuilder.fromXDR(signed.envelope, sdk.Networks.TESTNET)
    forged.signatures.splice(0)
    forged.sign(stranger)
    await assert.rejects(run(rpc, { ...signed, envelope: forged.toXDR() }), /transaction mismatch/)
    await assert.rejects(processJob({ call: reserve, ...window }, rpc, stranger, pinned, at))
    // The contract has another admin.
    await assert.rejects(run({ ...mock(stranger, at), getAccount: rpc.getAccount }, {}), /wrong signer/)
    const costly = mock(key, at)
    const simulate = costly.simulateTransaction
    costly.simulateTransaction = async function (tx) {
        return { ...await simulate.call(this, tx), transactionData: new sdk.SorobanDataBuilder().setResourceFee(fee) }
    }
    let fee = 100000000 // plus the base fee
    await assert.rejects(run(costly, {}), /unexpected/)
    fee = 90000000
    assert.equal((await run(costly, {})).state, 'prepared')
    rpc.getNetwork = async () => ({ passphrase: sdk.Networks.PUBLIC })
    await assert.rejects(run(rpc, signed))
    assert.equal(rpc.sent.length, 0)
})
