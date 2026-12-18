// Assertions for synthetic, disposable integration data only.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const raw = readFileSync(0, 'utf8')
assert.doesNotMatch(raw, /"(attempt_id|user|wallet|subject_hash|document_index|receipt|envelope|score|session_hash|id_number|member_reference)"|0000000000000000|synthetic-owner/)
const result = JSON.parse(raw)
assert.equal(result.network, 'testnet')
assert.equal(result.verifier, 'testnet')
assert.equal(result.issuer_verified, false)
assert.equal(result.confirmed_members, 1)
assert.equal(result.active_wallets, 1)
assert.equal(result.jobs.length, 2)
const [first, second] = result.jobs
assert.equal(first.confirmation.revision, 1)
assert.equal(second.confirmation.revision, 2)
assert.equal(first.confirmation.member_hash, second.confirmation.member_hash)
assert.notEqual(first.confirmation.tx_hash, second.confirmation.tx_hash)
assert.ok(second.verified_at >= first.expires_at)
assert.ok(second.expires_at > first.expires_at)
for (const job of result.jobs) {
    assert.equal(job.state, 'confirmed')
    assert.equal(job.id_type, 'philsys')
    assert.equal(job.face_threshold, 0.5)
    assert.ok(job.confirmation.ledger > 0)
}
const events = result.rejections
for (const reason of ['FACE_NOT_DETECTED', 'FACE_MISMATCH', 'LIVENESS_FAILED', 'PRESENTATION_REJECTED',
    'DOCUMENT_DUPLICATE', 'SESSION_EXPIRED', 'SESSION_REUSED', 'WALLET_SIGNATURE_INVALID']) {
    assert.ok(events.some(e => e.reason === reason && e.face_threshold === 0.5
        && e.id_type === 'philsys' && !e.attempt_has_registry_job), reason)
}
const mismatch = events.find(e => e.reason === 'FACE_MISMATCH')
assert.equal(mismatch.confirmed_revision_at_rejection, 1)
assert.equal(mismatch.confirmed_expiry_at_rejection, first.expires_at)
assert.deepEqual(events.filter(e => e.attempt_has_registry_job).map(e => e.reason), ['SESSION_REUSED'])
console.log('Testnet report passed redaction and synthetic rejection checks')
