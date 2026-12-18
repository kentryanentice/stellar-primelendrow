import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { processJob, invocation } from './identity_registry.mjs'
const sdk = createRequire(new URL('../../lr_frontend/package.json', import.meta.url))('@stellar/stellar-sdk')
const key = sdk.Keypair.random()
const pinned = sdk.StrKey.encodeContract(Buffer.alloc(32, 2))
const at = 1800000000
const v = {
    network: 'testnet', contract: pinned, expected_revision: 0,
    verified_at: at, valid_until: at + 300, expires_at: at + 86400,
    member_hash: 'aa'.repeat(32), session_hash: 'bb'.repeat(32),
}
const call = (rpc, job, now = at) => processJob({ invocation: v, ...job }, rpc, key, pinned, now)
import { mock as buildMock } from './identity_registry.fixture.mjs'
const mock = () => buildMock(key, v)
test('SDK encodes exact Soroban methods and public arguments', () => {
    const read = input => invocation(input).body().invokeHostFunctionOp().hostFunction().invokeContract()
    const first = read(v)
    assert.equal(first.functionName().toString(), 'record_identity')
    assert.equal(first.args().length, 2)
    assert.equal(sdk.scValToNative(first.args()[0]).toString('hex'), v.member_hash)
    const fields = sdk.scValToNative(first.args()[1])
    assert.deepEqual(Object.keys(fields), ['expires_at', 'session_hash', 'valid_until', 'verified_at'])
    assert.equal(fields.session_hash.toString('hex'), v.session_hash)
    const renew = read({ ...v, expected_revision: 1 })
    assert.equal(renew.functionName().toString(), 'renew_identity')
    assert.equal(sdk.scValToNative(renew.args()[1]), 1)
})
test('prepare before send, retry identical signed bytes and require the confirmed ledger and matching state', async () => {
    const rpc = mock()
    const signed = await call(rpc, {})
    assert.equal(rpc.sent.length, 0)
    assert.equal((await call(rpc, signed)).state, 'pending')
    await call(rpc, signed)
    assert.deepEqual(rpc.sent, [signed.envelope, signed.envelope])
    const success = { status: 'SUCCESS', ledger: 96, txHash: signed.tx_hash, createdAt: at + 10,
        envelopeXdr: sdk.xdr.TransactionEnvelope.fromXDR(signed.envelope, 'base64') }
    rpc.getTransaction = async () => success
    assert.equal((await call(rpc, signed, at + 301)).state, 'confirmed')
    assert.equal(rpc.sent.length, 2)
    rpc.getTransaction = async () => ({ ...success, ledger: 98 })
    await assert.rejects(call(rpc, signed))
    rpc.getTransaction = async () => ({ ...success, txHash: 'wrong' })
    await assert.rejects(call(rpc, signed))
})
test('deny altered session, member, network, contract, signer and expired decisions', async () => {
    const rpc = mock()
    const signed = await call(rpc, {})
    for (const change of [{ session_hash: v.member_hash }, { member_hash: v.session_hash }, { network: 'public' },
        { contract: sdk.StrKey.encodeContract(Buffer.alloc(32, 4)) }, { expires_at: at + 999 }]) {
        await assert.rejects(call(rpc, { ...signed, invocation: { ...v, ...change } }))
    }
    await assert.rejects(processJob({ invocation: v }, rpc, sdk.Keypair.random(), pinned, at))
    await assert.rejects(call(rpc, {}, v.valid_until))
    rpc.getNetwork = async () => ({ passphrase: sdk.Networks.PUBLIC })
    await assert.rejects(call(rpc, signed))
    assert.equal(rpc.sent.length, 0)
})
test('only fail a missing transaction if the RPC history spans its submission window', async () => {
    const rpc = mock()
    const signed = await call(rpc, {})
    for (const [start, state] of [[at + 1, 'pending'], [at, 'failed']]) {
        rpc.getTransaction = async () => ({ status: 'NOT_FOUND', latestLedgerCloseTime: v.valid_until, oldestLedgerCloseTime: start })
        assert.equal((await call(rpc, signed, v.valid_until)).state, state)
    }
    assert.equal(rpc.sent.length, 0)
})
