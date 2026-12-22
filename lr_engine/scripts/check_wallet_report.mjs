// Assertions for synthetic, disposable integration data only.
// Usage: check_wallet_report.mjs <every member> <A removed> <A linked again>
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const raw = process.argv.slice(2).map(file => readFileSync(file, 'utf8'))
for (const text of raw) {
    assert.doesNotMatch(text, /@|G[A-Z2-7]{55}|sim:|"(user|user_id|email|username|label|score|rail_ref|tx_hash)"/)
}
const [all, removed, linked] = raw.map(text => JSON.parse(text))

// Counts for every member, and nothing about anyone's loans.
assert.deepEqual(Object.keys(all).sort(), ['exported_at', 'members', 'network', 'source'])
assert.equal(new Set(all.members.map(m => m.member_hash)).size, all.members.length)
assert.equal(all.members.filter(m => m.wallets.linked === 7).length, 1)
assert.ok(all.members.some(m => m.wallets.public === 1))

// One member, whose open loan is backed by a wallet they have removed.
assert.deepEqual(removed.members.map(m => m.wallets), [{ linked: 1, public: 0, removed: 1 }])
assert.ok(all.members.some(m => m.member_hash === removed.members[0].member_hash))
const [closed, open] = ['closed', 'active'].map(status => removed.loans.find(l => l.status === status))
assert.equal(removed.loans.length, 2)
assert.equal(closed.collateral, undefined)
assert.deepEqual([open.principal_centavos, open.outstanding_centavos], [90000, 60000])
assert.match(open.collateral.wallet, /^G[A-Z2-7]{4}\.\.\.[A-Z2-7]{4}$/)
assert.deepEqual({ ...open.collateral, wallet: null },
    { wallet: null, linked: false, linked_to_another_account: false, status: 'locked', locked_stroops: 1000000000 })
assert.deepEqual([closed, open].map(l => l.payments.map(p => [p.amount_centavos, p.principal_centavos, p.interest_centavos])),
    [[[61200, 60000, 1200]], [[31800, 30000, 1800]]])
assert.ok(removed.credit_history.changes >= 1)

// Linking that wallet again shows up in the links and nowhere else.
open.collateral.linked = true
removed.members[0].wallets = { linked: 2, public: 0, removed: 0 }
removed.exported_at = linked.exported_at
assert.deepEqual(linked, removed)
console.log('Wallet report passed redaction, per-member count and comparison checks')
