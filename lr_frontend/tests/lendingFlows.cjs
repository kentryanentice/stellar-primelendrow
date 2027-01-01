// Build the full frontend with VITE_API_URL=/__audit and an empty
// VITE_PAYLOAD_PUBLIC_KEY. Route all traffic locally, including assets.
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const { chromium } = require('playwright')
const { Address, Keypair, Networks, SorobanDataBuilder, StrKey, TransactionBuilder, xdr } = require('@stellar/stellar-sdk')
const { address, simulateWallet } = require('./simulatedWallet.cjs')

const dist = path.resolve(process.argv[2])
const member = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'))
const origin = 'https://plr.invalid'
const vault = StrKey.encodeContract(Buffer.alloc(32, 7))
const linkedWallet = (name, status = 'active') => ({
    id: 'wallet-' + name, address: address(name), label: null, source: 'user_added', status,
    connected_at: 1800000000, disconnected_at: status === 'active' ? null : 1800000100, public: false,
})
// What the vault is asked to lock, and the price pinned to the loan.
const lockTerms = {
    required_stroops: 600000000, priced_centavos_per_xlm: 1200,
    priced_usd_per_xlm_e8: 20000000, priced_usd_php_centavos: 6000,
}

// The Stellar RPC. Every account exists, a simulation succeeds unless the vault
// `refuses` it, and a transaction is on `ledger` as soon as it is sent.
function rpcResult({ method, params }, chain) {
    if (method === 'sendTransaction') {
        const transaction = TransactionBuilder.fromXDR(params.transaction, Networks.TESTNET)
        const hash = transaction.hash().toString('hex')
        chain.ledger.set(hash, transaction)
        return { status: 'PENDING', hash, latestLedger: 1, latestLedgerCloseTime: '1800000000' }
    }
    if (method === 'getTransaction') {
        const transaction = chain.ledger.get(params.hash)
        const known = { latestLedger: 2, latestLedgerCloseTime: '1800000005', oldestLedger: 1, oldestLedgerCloseTime: '1800000000' }
        // All zeroes is a plain success, and an empty record of what changed.
        return transaction ? { ...known, status: 'SUCCESS', ledger: 2, createdAt: '1800000005', applicationOrder: 1, feeBump: false,
            envelopeXdr: transaction.toXDR(), resultXdr: Buffer.alloc(20).toString('base64'),
            resultMetaXdr: Buffer.alloc(8).toString('base64') } : { ...known, status: 'NOT_FOUND' }
    }
    if (method === 'simulateTransaction' && chain.refuses) {
        return { latestLedger: 1, error: `HostError: Error(Contract, #${chain.refuses})` }
    }
    if (method === 'getLedgerEntries') {
        const [key] = params.keys
        const entry = xdr.LedgerEntryData.account(new xdr.AccountEntry({
            accountId: xdr.LedgerKey.fromXDR(key, 'base64').account().accountId(),
            balance: xdr.Int64.fromString('10000000000'), seqNum: xdr.Int64.fromString('1'), numSubEntries: 0,
            inflationDest: null, flags: 0, homeDomain: '', thresholds: Buffer.from([1, 0, 0, 0]), signers: [],
            ext: new xdr.AccountEntryExt(0),
        }))
        return { latestLedger: 1, entries: [{ key, xdr: entry.toXDR('base64'), lastModifiedLedgerSeq: 1 }] }
    }
    if (method === 'simulateTransaction') {
        return { latestLedger: 1, minResourceFee: '100', transactionData: new SorobanDataBuilder().build().toXDR('base64'),
            results: [{ auth: [], xdr: xdr.ScVal.scvVoid().toXDR('base64') }] }
    }
    throw new Error('Unexpected RPC call ' + method)
}

async function check(browser, width) {
    const page = await browser.newPage({ viewport: { width, height: 940 }, serviceWorkers: 'block' })
    page.setDefaultTimeout(6000)
    const wallet = await simulateWallet(page)
    const errors = []
    const requests = []
    const applications = []
    const confirmations = []
    const cardCalls = []
    const chain = { ledger: new Map(), refuses: null }
    // A finished loan's XLM: whether the borrower may sign for it, whether it
    // is back yet, and what the engine was told about that.
    const giveBack = { canClaim: true, done: false, notes: 0, confirmed: [] }
    // An engine with a loan registry: the application, if one was made, and what
    // the engine says when the page asks how it is getting on.
    const registry = { loan: null, answer: null, asked: 0, appliedAt: 0, instead: {} }
    const recorded = { contract_id: StrKey.encodeContract(Buffer.alloc(32, 8)), tx_hash: 'c'.repeat(64) }
    // The same for the one payment made. None without a registry.
    let paymentRecorded
    let publicRecord
    const noteSignature = 'ab'.repeat(64)
    const loanId = member['/loans/history'].items[0].id
    const lockKey = `plr:lock:Test SDF Network ; September 2015:${vault}:${loanId}`
    const lockHash = 'a'.repeat(64)
    let memberHash = null
    // The member's loan list, with the loan backed by XLM from A instead.
    const backedByA = (key, loan, collateral) => {
        const data = structuredClone(member[key])
        Object.assign((data.items ?? data.loans)[0], { product: 'xlm_collateral', member_hash: memberHash, ...loan, collateral: {
            ...lockTerms, wallet_address: address('A'), locked_stroops: 0, lock_tx_hash: null,
            principal_centavos: 60000, health_pct: null, contract_id: vault, return_due: false, can_claim: false, ...collateral,
        } })
        return data
    }
    let links = [linkedWallet('A'), linkedWallet('B')]
    let mode = 'member'
    page.on('pageerror', err => errors.push(err.message))
    await page.route('**/*', async route => {
        const req = route.request()
        const url = new URL(req.url())
        if (url.origin !== origin && req.postData()?.includes('"jsonrpc"')) {
            const call = req.postDataJSON()
            try {
                return await route.fulfill({ json: { jsonrpc: '2.0', id: call.id, result: rpcResult(call, chain) },
                    headers: { 'access-control-allow-origin': '*' } })
            } catch (err) { errors.push(err.message) }
        }
        if (url.origin !== origin) return route.abort()
        if (!url.pathname.startsWith('/__audit/')) {
            const file = path.join(dist, req.isNavigationRequest() ? 'index.html' : url.pathname)
            if (file.startsWith(dist + path.sep) && fs.existsSync(file) && fs.statSync(file).isFile()) {
                return route.fulfill({ path: file })
            }
            return route.fulfill({ status: 404 })
        }
        const key = url.pathname.slice('/__audit'.length)
        const respond = json => route.fulfill({ json, headers: { 'x-csrf-token': 'synthetic' } })
        if (publicRecord && key === '/public/loans/' + loanId) return respond(publicRecord)
        if (mode === 'guest') return route.fulfill({ status: 401 })
        if (key === '/kyc/status') return respond({
            verification_mode: 'signed', enrollment_available: true,
            status: mode === 'pending' ? 'none' : 'approved', registry: null,
        })
        if (mode === 'pending' && key === '/auth/session') return respond({ ...member[key], role: 'Pending' })
        if (mode === 'outage' && key === '/loans') return route.fulfill({ status: 503 })
        // In any mode: a page being left can still ask for this.
        if (key === '/loans/' + loanId + '/collateral') return route.fulfill({ status: 503 })
        if (mode === 'waiting' || mode === 'resume') {
            if (key === '/pool') {
                const pool = structuredClone(member[key])
                pool.params.collateral_contract = vault
                return respond(pool)
            }
            if (key === '/wallets') return respond({ member_hash: null, wallets: [linkedWallet('A', 'disconnected'), linkedWallet('B')] })
            if (key === '/loans' || key === '/loans/history') {
                const status = mode === 'waiting' ? 'pending' : 'cancelled'
                return respond(backedByA(key, { status, schedule: [] }, { status }))
            }
            if (key === '/collateral/confirm') {
                confirmations.push(req.postDataJSON())
                return respond({ message: 'Return queued' })
            }
        }
        // One of three installments paid.
        if (mode === 'repaying') {
            if (key === '/wallets') {
                return links ? respond({ member_hash: null, wallets: links }) : route.fulfill({ status: 503 })
            }
            if (key === '/loans' || key === '/loans/history') {
                const [first, ...rest] = member['/loans'].loans[0].schedule
                const paid = { ...first, principal_paid: first.principal_due, interest_paid: first.interest_due, status: 'paid' }
                return respond(backedByA(key, { principal_outstanding: 40000, schedule: [paid, ...rest] },
                    { status: 'locked', locked_stroops: lockTerms.required_stroops, lock_tx_hash: lockHash, health_pct: 150 }))
            }
            if (key === '/loans/payments') {
                const split = { amount_received: 21200, arrears_paid: 0, interest_paid: 1200, principal_paid: 20000, fee_paid: 0 }
                return respond({ ...member[key], total: 1, totals: split,
                    items: [{ id: 7, loan_id: loanId, product: 'xlm_collateral', excess: 0, paid_at: 1800000000, ...split,
                        recorded: paymentRecorded }] })
            }
        }
        // Fully repaid, with the XLM still in the vault until it is signed for.
        if (mode === 'returning') {
            if (key === '/wallets') return respond({ member_hash: null, wallets: [linkedWallet('A'), linkedWallet('B')] })
            if (key === '/loans' || key === '/loans/history') {
                return respond(backedByA(key, { status: 'closed', principal_outstanding: 0, closed_at: 1800000000, schedule: [] }, {
                    status: giveBack.done ? 'released' : 'locked', locked_stroops: lockTerms.required_stroops, lock_tx_hash: lockHash,
                    return_due: !giveBack.done, can_claim: !giveBack.done && giveBack.canClaim,
                }))
            }
            if (key === '/collateral/claim') {
                giveBack.notes++
                assert.deepEqual(req.postDataJSON(), { loan_id: loanId })
                return respond({ contract_id: vault, wallet_address: address('A'), signature: noteSignature })
            }
            if (key === '/collateral/claim/confirm') {
                giveBack.confirmed.push(req.postDataJSON())
                // Horizon hasn't seen the first one yet.
                if (giveBack.confirmed.length === 1) return route.fulfill({ status: 422, body: 'Transaction not found on Stellar yet' })
                giveBack.done = true
                return respond({ message: 'Your XLM is back in your wallet' })
            }
        }
        if (mode === 'reserving') {
            if (key === '/pool') {
                const pool = structuredClone(member[key])
                pool.params.collateral_contract = vault
                return respond(pool)
            }
            if (key === '/loans' && !registry.loan) return respond({ loans: [] })
            if (key === '/loans/history' && !registry.loan) return respond({ ...member[key], items: [], total: 0 })
            if (key === '/loans' || key === '/loans/history') {
                const data = backedByA(key, { schedule: [], created_at: registry.appliedAt, ...registry.loan }, { status: 'pending' })
                Object.assign((data.items ?? data.loans)[0], registry.instead)
                return respond(data)
            }
            if (key === '/loans/progress') {
                registry.asked++
                assert.deepEqual(req.postDataJSON(), { loan_id: loanId })
                const { status, reservation } = registry.answer
                registry.loan = { status, reservation, recorded: reservation.state === 'reserved' ? recorded : undefined }
                return respond({ waiting: false, ...registry.answer })
            }
        }
        // Stripe switched on. Its page is skipped: the deposit comes straight
        // back cancelled, the repayment comes straight back paid.
        if (mode === 'card') {
            if (key === '/pool') {
                const pool = structuredClone(member[key])
                pool.params.stripe_ready = true
                return respond(pool)
            }
            if (key === '/stripe/account') return respond({ connected: false, onboarding: false, stripe_ready: true })
            if (key === '/stripe/checkout') {
                const asked = req.postDataJSON()
                cardCalls.push([key, asked])
                const back = asked.purpose === 'deposit' ? '/lending?stripe=cancelled'
                    : `/pay?loan=${loanId}&stripe=success&session_id=cs_test_1`
                return respond({ url: origin + back, session_id: 'cs_test_1' })
            }
            if (key === '/stripe/checkout/cancel' || key === '/loans/repay') {
                cardCalls.push([key, req.postDataJSON()])
                return respond(key === '/loans/repay' ? { message: 'Payment applied' } : { cancelled: true })
            }
        }
        if (key === '/credit/score') return respond({ score: 50 })
        if (key === '/config') return respond({})
        if (key === '/pool/withdraw') {
            requests.push(req.postDataJSON())
            if (requests.length === 1) return route.fulfill({ status: 503 })
            if (requests.length === 2) return route.fulfill({ body: 'truncated' })
            return respond({ message: 'Confirmed', payout: { id: 'synthetic', amount: requests.at(-1).amount } })
        }
        if (mode === 'wallets' || mode === 'reserving') {
            if (key === '/loans') return respond({ loans: [] })
            if (key === '/wallets') return respond({ member_hash: null, wallets: [...'ABCDEFG'].map(name => linkedWallet(name)) })
            if (key === '/loans/quote') {
                const q = structuredClone(member[key])
                Object.assign(q, { eligible: true, fx: { ...q.fx, live: true } })
                Object.assign(q.products.find(p => p.product === 'xlm_collateral'),
                    { eligible: true, reason: null, required_stroops: lockTerms.required_stroops })
                return respond(q)
            }
            if (key === '/loans/apply') {
                applications.push(req.postDataJSON())
                if (mode === 'reserving') registry.loan = { status: 'pending', reservation: { state: 'waiting' } }
                return respond({ ...registry.loan, ...lockTerms, loan_id: loanId, status: 'pending', rate_bps: 200, principal: 60000,
                    collateral_principal_centavos: 60000, collateral_contract: vault, priced_at: null, price_method: null,
                    collateral_ratio_bps: 12000, cover_required: null, cover_deposit: null, cover_xlm: null,
                    guarantor_gap: null, message: 'Application recorded' })
            }
        }
        if (mode === 'apply' && key === '/loans') return respond({ loans: [] })
        if (mode === 'apply' && key === '/loans/quote') {
            const q = structuredClone(member[key])
            q.eligible = true
            const product = q.products.find(p => p.product === 'deposit_backed')
            Object.assign(product, { eligible: true, max_amount: 100000, reason: null,
                required_deposit: Math.ceil(Number(url.searchParams.get('amount')) / 0.9) })
            return respond(q)
        }
        if (key in member) return respond(member[key])
        errors.push('Unexpected route ' + key)
        return route.fulfill({ status: 404 })
    })
    const visit = async (route, role = 'member') => {
        mode = role
        await page.goto(origin + route, { waitUntil: 'domcontentloaded' })
    }
    const body = page.locator('body')
    await visit('/auth', 'guest')
    await page.getByLabel('Email', { exact: true }).first().waitFor()
    await page.getByLabel('Password', { exact: true }).first().waitFor()
    await visit('/lending', 'pending')
    await page.waitForURL('**/verification')
    // Narrow screens hide the stepper and show only the current step heading.
    await page.locator(width < 700 ? '.kyc-mobile-heading' : '.kyc-step[aria-current="step"]').waitFor()
    assert.equal(await page.locator('.kyc-step').count(), 5)
    await visit('/dashboard')
    await page.getByText('A payment is late', { exact: true }).waitFor()
    const summary = await page.locator('.dash-tiles').innerText()
    assert.match(summary, /₱600\.00/)
    assert.match(summary, /₱2,000\.00/)
    await visit('/dashboard', 'outage')
    await page.getByText(/Loan balance unavailable/).waitFor()
    assert.doesNotMatch(await body.innerText(), /No open loan/i)
    await visit('/borrow')
    await page.getByText('Overdue installments', { exact: true }).waitFor()
    // No XLM behind this loan, so its wallets have nothing to show.
    const walletsCard = page.locator('.lending-card-wallets')
    assert.equal(await walletsCard.count(), 0)
    await visit('/pay')
    await page.getByText(/Paying early does not change/).waitFor()
    await page.getByText('Repayment schedule', { exact: true }).waitFor()
    assert.equal(await walletsCard.count(), 0)
    // Without a Stripe key on the engine, neither page offers Stripe.
    const withStripe = page.getByRole('button', { name: /^Pay by card/ })
    const cardSummary = page.locator('.lending-stripe-summary')
    assert.equal(await withStripe.count(), 0)
    await visit('/lending')
    await page.getByText('Total deposited', { exact: true }).waitFor()
    assert.equal(await withStripe.count(), 0)
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)

    // With one, both show the whole charge before leaving for Stripe, at 5.4%
    // + ₱20 (060). The engine is only told what the money is for: it works out
    // the charge itself.
    await visit('/lending', 'card')
    await withStripe.waitFor()
    assert.equal(await withStripe.isDisabled(), true)
    await page.getByLabel('Deposit amount').fill('1000')
    await cardSummary.getByText('₱78.22', { exact: true }).waitFor()
    await cardSummary.getByText('₱1,000.00', { exact: true }).waitFor()
    await cardSummary.getByText('₱1,078.22', { exact: true }).waitFor()
    assert.equal(await withStripe.innerText(), 'Pay by card · ₱1,078.22')
    await page.getByText('Secure checkout by Stripe', { exact: true }).waitFor()
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)
    await Promise.all([
        page.waitForResponse(r => r.url().endsWith('/stripe/checkout/cancel')),
        withStripe.click(),
    ])
    await visit('/pay', 'card')
    await cardSummary.getByText('₱33.24', { exact: true }).waitFor()
    await cardSummary.getByText('₱212.00', { exact: true }).waitFor()
    await cardSummary.getByText('₱245.24', { exact: true }).waitFor()
    assert.equal(await withStripe.innerText(), 'Pay by card · ₱245.24')
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)
    await Promise.all([
        page.waitForResponse(r => r.url().endsWith('/loans/repay')),
        withStripe.click(),
    ])
    assert.deepEqual(cardCalls, [
        ['/stripe/checkout', { purpose: 'deposit', amount: 100000 }],
        ['/stripe/checkout/cancel', { purpose: 'deposit' }],
        ['/stripe/checkout', { purpose: 'repay', amount: 21200, loan_id: loanId }],
        ['/loans/repay', { session_id: 'cs_test_1', loan_id: loanId }],
    ])
    // A card only pays in. Withdrawals go to PayPal, so Settings offers no
    // Stripe account to connect, even with Stripe switched on.
    await visit('/settings', 'card')
    await page.locator('.settings-card').getByRole('heading', { name: 'PayPal', exact: true }).waitFor()
    await page.waitForLoadState('networkidle')
    assert.equal(await page.getByText(/Stripe/).count(), 0)
    await visit('/lending')
    await page.getByText('Total deposited', { exact: true }).waitFor()
    for (let i = 0; i < 4; i++) {
        if (i > 0) await page.reload({ waitUntil: 'domcontentloaded' })
        await page.locator('.lending-tab').filter({ hasText: 'Withdraw' }).first().click()
        await page.getByLabel('Withdraw amount').fill('1000')
        const response = page.waitForResponse(r => r.url().endsWith('/pool/withdraw'))
        await page.locator('.lending-btn-withdraw').click()
        await response
        await page.waitForFunction(() => !document.querySelector('[aria-label="Withdraw amount"]')?.disabled)
    }
    assert.equal(requests.length, 4)
    assert.ok(requests[0].request_key)
    assert.equal(requests[0].request_key, requests[1].request_key)
    assert.equal(requests[1].request_key, requests[2].request_key)
    assert.notEqual(requests[2].request_key, requests[3].request_key)
    await visit('/borrow', 'apply')
    const amount = page.locator('#lending-borrow-amount')
    await amount.fill('600')
    const consent = page.locator('.lending-consent input')
    await consent.check()
    assert.match(await page.locator('.lending-consent').innerText(), /666\.67/)
    await amount.fill('700')
    assert.equal(await consent.isChecked(), false)
    await amount.fill('600')
    await page.locator('.lending-consent').filter({ hasText: '666.67' }).waitFor()
    assert.equal(await consent.isChecked(), false)

    // W8-01: any of seven linked wallets can back an XLM loan.
    await visit('/borrow', 'wallets')
    const choice = page.locator('#lending-borrow-wallet')
    const walletChoices = async () => {
        await page.getByRole('radio', { name: /XLM-collateral loan/ }).click()
        await choice.waitFor()
        return choice.locator('option').evaluateAll(options => options.map(o => o.value))
    }
    assert.deepEqual(await walletChoices(), [...'ABCDEFG'].map(name => 'wallet-' + name))
    await choice.selectOption('wallet-C')
    await amount.fill('600')
    await consent.check()
    await page.getByRole('button', { name: 'Apply for this loan' }).click()
    const borrowCard = page.locator('.lending-card-borrow')
    const lock = borrowCard.getByRole('button', { name: /^Lock .+ with Varial$/ })
    await lock.waitFor()
    assert.deepEqual(applications.map(a => a.wallet_id), ['wallet-C'])

    // W9-04: a pending lock stays with the wallet the loan was taken with,
    // though the wallet app is on B. For each transaction put to the app: the
    // account asked to sign, the one paying, and the one whose XLM is locked.
    const lockedFrom = () => wallet.transactions.map(({ xdr: envelope, account }) => {
        const tx = TransactionBuilder.fromXDR(envelope, Networks.TESTNET)
        const [from] = tx.operations[0].func.invokeContract().args()
        return [account, tx.source, Address.fromScVal(from).toString()]
    })
    const refused = page.getByText('Wrong account', { exact: true }).first()
    wallet.provider = 'B'
    await lock.click()
    await refused.waitFor()
    assert.deepEqual(lockedFrom(), [Array(3).fill(address('C'))])
    // The same after a reload, for a loan taken with A, which B has replaced
    // since. A new loan could only use B.
    await visit('/borrow', 'waiting')
    assert.deepEqual(await walletChoices(), ['wallet-B'])
    // The loading placeholder has the same class but isn't a button.
    const loanRow = page.locator('button.lending-loan-summary').first()
    await loanRow.click()
    await page.getByRole('button', { name: /^Lock .+ with Varial$/ }).click()
    await refused.waitFor()
    assert.deepEqual(lockedFrom().slice(1), [Array(3).fill(address('A'))])

    await page.evaluate(([key, hash]) => localStorage.setItem(key, hash), [lockKey, lockHash])
    await visit('/borrow', 'resume')
    await loanRow.click()
    const resume = page.getByRole('button', { name: 'Resume confirmation' })
    await resume.waitFor()
    // Another tab cleared the hash. A cancelled loan may only confirm the
    // earlier transaction, never start a fresh wallet signature.
    await page.evaluate(key => localStorage.removeItem(key), lockKey)
    await Promise.all([
        page.waitForResponse(r => r.url().endsWith('/collateral/confirm')),
        resume.click(),
    ])
    assert.deepEqual(confirmations, [{ loan_id: loanId, tx_hash: lockHash }])

    // An open loan row names the credit identity it was taken under, or says
    // there is none. An engine that doesn't send it yet shows neither.
    const identityLink = page.locator('.lending-loan-detail a[href^="/identity/"]')
    const noIdentity = page.getByText('No credit identity on this loan')
    for (const [hash, links, none] of [['f'.repeat(64), 1, 0], [null, 0, 1], [undefined, 0, 0]]) {
        memberHash = hash
        await visit('/borrow', 'resume')
        await loanRow.click()
        await page.locator('.lending-loan-detail').waitFor()
        assert.deepEqual([await identityLink.count(), await noIdentity.count()], [links, none])
        if (links) {
            assert.equal(await identityLink.getAttribute('href'), '/identity/' + hash)
            assert.equal(await identityLink.innerText(), 'fffff…ffff')
        }
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)
    }

    // W11-01 and W11-02, the browser part: a loan locked from A, with one
    // payment. Its two rows follow the wallet app and the member's links.
    const brief = name => address(name).slice(0, 5) + '…' + address(name).slice(-4)
    const showsWallets = async (connected, collateral) => {
        const expected = ['Connected wallet' + connected, 'Collateral wallet' + collateral]
        const until = Date.now() + 6000
        let rows
        do {
            rows = await walletsCard.locator('.lending-quote-row').allTextContents()
            if (rows.join() === expected.join()) return
            await page.waitForTimeout(50)
        } while (Date.now() < until)
        assert.deepEqual(rows, expected)
    }
    // Everything else the two pages say about the loan and its payments.
    const loanOn = async route => {
        await visit(route, 'repaying')
        const parts = route === '/borrow' ? ['.lending-open-loan', '.lending-loans'] : ['.lending-pay-loan',
            '.lending-card-repay .lending-funds-grid', '.lending-card-payment-summary', '.lending-payment-history']
        await page.locator(route === '/borrow' ? 'button.lending-loan-summary' : '.lending-payment-toggle').first().waitFor()
        if (route === '/pay') await page.locator('.lending-repay-methods').waitFor()
        return Promise.all(['.lending-card-wallets .lending-card-head', ...parts].map(part => page.locator(part).innerText()))
    }
    const goesBack = walletsCard.getByText('Once it’s repaid, the XLM goes back to the collateral wallet.')
    // Looking never opens the wallet. Only the button asks for access.
    Object.assign(wallet, { provider: 'A', allowed: false, asked: 0 })
    await visit('/pay', 'repaying')
    await showsWallets('Connect', brief('A') + ' Linked')
    assert.equal(wallet.asked, 0)
    await walletsCard.getByRole('button', { name: 'Connect' }).click()
    await showsWallets(brief('A') + ' Linked', brief('A') + ' Linked')
    assert.equal(wallet.asked, 1)
    assert.equal(await goesBack.count(), 0)
    // Switching accounts in the wallet app shows up without a reload.
    wallet.provider = 'B'
    await showsWallets(brief('B') + ' Linked', brief('A') + ' Linked')
    await goesBack.waitFor()

    const original = {}
    for (const [provider, removed] of [['A', false], ['B', false], ['B', true]]) {
        wallet.provider = provider
        links = [linkedWallet('A', removed ? 'disconnected' : 'active'), linkedWallet('B')]
        for (const route of ['/borrow', '/pay']) {
            const loan = await loanOn(route)
            await showsWallets(brief(provider) + ' Linked', brief('A') + (removed ? ' Not linked' : ' Linked'))
            original[route] ??= loan
            assert.deepEqual(loan, original[route])
            assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)
            if (route === '/pay') continue
            // No second loan, whichever wallet would back it.
            assert.deepEqual(await walletChoices(), removed ? ['wallet-B'] : ['wallet-A', 'wallet-B'])
            await choice.selectOption('wallet-B')
            await page.getByText('Your existing loan is active. Resolve it before applying again.').waitFor()
            assert.equal(await page.getByRole('button', { name: 'Apply for this loan' }).isDisabled(), true)
        }
    }
    assert.match(original['/borrow'].join(), /₱400\.00/)
    assert.match(original['/pay'].join(), /₱400\.00[^]*₱212\.00/)
    assert.equal(original['/borrow'][0], original['/pay'][0])

    // An address that isn't the member's, a wallet on another network, and one
    // that is locked are each shown as what they are.
    wallet.provider = 'C'
    await visit('/pay', 'repaying')
    await showsWallets(brief('C') + ' Not linked', brief('A') + ' Not linked')
    wallet.network = Networks.PUBLIC
    await visit('/pay', 'repaying')
    await showsWallets('—', brief('A') + ' Not linked')
    await walletsCard.getByText('Your wallet is on Mainnet, but PrimeLendRow runs on Testnet.').waitFor()
    wallet.provider = null
    await visit('/pay', 'repaying')
    await showsWallets('Connect', brief('A') + ' Not linked')
    assert.equal(wallet.asked, 1)
    // While the member's links can't be loaded, the card doesn't say either way.
    links = null
    Object.assign(wallet, { provider: 'B', network: Networks.TESTNET })
    const unavailable = page.waitForResponse(res => res.url().endsWith('/wallets') && res.status() === 503)
    await visit('/pay', 'repaying')
    await unavailable
    await page.waitForTimeout(100)
    await showsWallets(brief('B'), brief('A'))

    // Once the loan is repaid, the wallet that locked the XLM signs once to get
    // it back. While it is being repaid, there is nothing to sign.
    const returnCard = page.locator('.lending-card-return')
    const getBack = returnCard.getByRole('button', { name: 'Sign and get XLM back' })
    const claimKey = `plr:claim:Test SDF Network ; September 2015:${loanId}`
    const saved = () => page.evaluate(key => localStorage.getItem(key), claimKey)
    const noSidewaysScroll = async () =>
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)
    assert.equal(await returnCard.count(), 0)
    const before = wallet.transactions.length
    await visit('/pay', 'returning')
    await returnCard.getByText(/fully repaid/).waitFor()
    assert.deepEqual(await returnCard.locator('.lending-quote-row').allTextContents(), ['XLM in the vault60 XLM', 'Goes back to' + brief('A')])
    await noSidewaysScroll()
    // The app is on B, which can't sign for A's coins.
    await getBack.click()
    await refused.waitFor()
    assert.equal(chain.ledger.size, 0)
    assert.equal(await saved(), null)
    Object.assign(wallet, { provider: 'A', signs: true })
    await getBack.click()
    // Polling takes a few seconds, and so does the second confirm.
    await page.getByText('Your XLM is back in your wallet').first().waitFor({ timeout: 15000 })
    await returnCard.waitFor({ state: 'detached' })
    const [[claimHash, claimed]] = chain.ledger
    assert.equal(chain.ledger.size, 1)
    assert.equal(claimed.source, address('A'))
    assert.ok(Keypair.fromPublicKey(address('A')).verify(claimed.hash(), claimed.signatures[0].signature()))
    const call = claimed.operations[0].func.invokeContract()
    assert.equal(Address.fromScAddress(call.contractAddress()).toString(), vault)
    assert.equal(call.functionName().toString(), 'claim')
    assert.deepEqual(call.args().map(arg => Buffer.from(arg.bytes()).toString('hex')), [loanId.replaceAll('-', ''), noteSignature])
    assert.deepEqual(wallet.transactions.slice(before).map(t => t.account), [address('A'), address('A')])
    assert.deepEqual(giveBack.confirmed, Array(2).fill({ loan_id: loanId, tx_hash: claimHash }))
    assert.equal(await saved(), null)

    // The page closed after sending: the next press only records that return.
    // One the network hasn't answered for yet is not signed a second time.
    const keep = (hash, until) => page.evaluate(([key, value]) => localStorage.setItem(key, value), [claimKey, JSON.stringify({ hash, until })])
    const signedSoFar = wallet.transactions.length
    const notesSoFar = giveBack.notes
    giveBack.done = false
    await keep(lockHash, Date.now() + 60000)
    await visit('/borrow', 'returning')
    await getBack.click()
    await page.getByText(/still confirming it/).first().waitFor()
    await keep(claimHash, 0)
    await getBack.click()
    await returnCard.waitFor({ state: 'detached' })
    assert.deepEqual(giveBack.confirmed.slice(2), [{ loan_id: loanId, tx_hash: claimHash }])
    assert.equal(giveBack.notes, notesSoFar)
    // Returned from another device: the vault holds nothing, so the engine is
    // asked to find it.
    giveBack.done = false
    chain.refuses = 5
    await visit('/borrow', 'returning')
    await getBack.click()
    await returnCard.waitFor({ state: 'detached' })
    assert.deepEqual(giveBack.confirmed.slice(3), [{ loan_id: loanId }])
    assert.equal(wallet.transactions.length, signedSoFar)
    assert.equal(chain.ledger.size, 1)
    // In an older vault only an administrator can send it.
    Object.assign(giveBack, { done: false, canClaim: false })
    for (const route of ['/borrow', '/pay']) {
        await visit(route, 'returning')
        await returnCard.getByText(/An administrator will return the XLM/).waitFor()
        assert.equal(await returnCard.getByRole('button').count(), 0)
        await noSidewaysScroll()
    }

    // With a loan registry, the XLM can be locked only once the loan is
    // reserved. The page finds that out by itself.
    const signed = wallet.transactions.length
    const waiting = { status: 'pending', reservation: { state: 'waiting' }, waiting: true }
    const reserved = { state: 'reserved' }
    const openCard = page.locator('.lending-open-loan')
    const detail = page.locator('.lending-loan-detail')
    const onStellar = detail.getByText(/Recorded on Stellar/)
    const seeOnStellar = async () => {
        await onStellar.waitFor()
        const links = await onStellar.getByRole('link').evaluateAll(all => all.map(a => [a.innerText, a.href]))
        const explorer = 'https://stellar.expert/explorer/testnet/'
        assert.deepEqual(links, [
            ['ccccc…cccc', explorer + 'tx/' + recorded.tx_hash],
            ['View contract', explorer + 'contract/' + recorded.contract_id],
        ])
        await noSidewaysScroll()
    }
    const applyWithXlm = async () => {
        Object.assign(registry, { loan: null, answer: waiting, asked: 0, appliedAt: Math.floor(Date.now() / 1000) })
        await visit('/borrow', 'reserving')
        await walletChoices()
        await amount.fill('600')
        await consent.check()
        await page.getByRole('button', { name: 'Apply for this loan' }).click()
        await page.getByRole('heading', { name: 'Registering your loan' }).waitFor()
    }
    // The steps shown in one place, each with how far it is.
    const stepsIn = place => place.locator('.lending-steps li').evaluateAll(all =>
        all.map(li => li.className.slice(3) + ': ' + li.querySelector('span').innerText))
    const sent = 'done: Application sent'
    const busy = 'busy: Registering your loan on Stellar…'
    const registered = 'done: Loan registered on Stellar'
    const unpaid = 'next: Loan paid out'
    const rowLock = detail.getByRole('button', { name: /^Lock .+ with Varial$/ })
    const toast = text => page.locator('.toast').getByText(text)
    const canLock = 'Your loan is ready. You can lock your XLM now.'
    const picture = async (what, name) => {
        if (!process.env.PLR_TEST_SCREENS) return
        await what.screenshot({ path: path.join(process.env.PLR_TEST_SCREENS, `${name}-${width}.png`) })
    }
    chain.refuses = null
    await applyWithXlm()
    await openCard.getByText(/being registered on Stellar/).waitFor()
    assert.deepEqual(await stepsIn(borrowCard), [sent, busy, 'next: Lock your XLM', unpaid])
    await borrowCard.getByText('Usually takes a minute or two. You can leave this page.').waitFor()
    assert.equal(await lock.isDisabled(), true)
    // The same steps aren't shown twice unless the member opens the loan.
    assert.equal(await detail.count(), 0)
    await picture(page, 'steps-waiting')
    await loanRow.click()
    await detail.getByRole('button', { name: 'Cancel this application' }).waitFor()
    assert.deepEqual(await stepsIn(detail), await stepsIn(borrowCard))
    assert.equal(await rowLock.isDisabled(), true)
    assert.equal(await onStellar.count(), 0)
    await noSidewaysScroll()
    registry.answer = { status: 'pending', reservation: reserved }
    await toast(canLock).waitFor()
    for (const place of [borrowCard, detail]) {
        await place.getByText(canLock).waitFor()
        assert.deepEqual(await stepsIn(place), [sent, registered, 'now: Lock your XLM', unpaid])
    }
    assert.deepEqual([await lock.isEnabled(), await rowLock.isEnabled()], [true, true])
    await picture(borrowCard, 'steps-ready')
    await seeOnStellar()
    // It's the borrower's turn now, so the page stops asking.
    const asked = registry.asked
    await page.waitForTimeout(4500)
    assert.equal(registry.asked, asked)
    // Somebody else locked coins under the loan's public id.
    chain.refuses = 4
    await lock.click()
    await page.getByText(/If you didn't lock it, cancel this application and apply again/).first().waitFor()
    assert.equal(wallet.transactions.length, signed)
    chain.refuses = null

    // After three minutes the wait is called slow, and a reload brings the same
    // steps back in the loan's own row, without opening it.
    await page.clock.install()
    await applyWithXlm()
    const slow = /taking longer than usual\. Your application is safe and no XLM has been locked\./
    await page.clock.fastForward(170_000)
    assert.equal(await page.getByText(slow).count(), 0)
    await page.clock.fastForward(15_000)
    await borrowCard.getByText(slow).waitFor()
    await picture(borrowCard, 'steps-slow')
    await visit('/borrow', 'reserving')
    await detail.getByText(slow).waitFor()
    assert.deepEqual(await stepsIn(detail), [sent, busy, 'next: Lock your XLM', unpaid])
    assert.equal(await rowLock.isDisabled(), true)
    await borrowCard.getByText('Your last application is being registered on Stellar. Follow it in “Your loans” below.').waitFor()
    await noSidewaysScroll()
    await picture(page.locator('.lending-card-loans'), 'steps-reload')
    registry.answer = { status: 'pending', reservation: reserved }
    await page.clock.fastForward(4_000)
    await toast(canLock).waitFor()
    await detail.getByText(canLock).waitFor()
    assert.equal(await rowLock.isEnabled(), true)
    // A row the member closed stays closed.
    await loanRow.click()
    await detail.waitFor({ state: 'detached' })

    // The other loans have their own steps, and nothing to lock.
    const open = async (loan, instead) => {
        Object.assign(registry, { loan, answer: { waiting: loan.reservation.state === 'waiting', ...loan }, instead })
        await visit('/borrow', 'reserving')
        await detail.waitFor()
        assert.equal(await page.getByRole('button', { name: /^Lock / }).count(), 0)
        await noSidewaysScroll()
        return stepsIn(detail)
    }
    const isWaiting = { status: 'pending', reservation: { state: 'waiting' } }
    const isReserved = { status: 'pending', reservation: reserved }
    const guarantor = status => ({ product: 'guarantor', collateral: null, guarantors: [{ username: 'ana', pledge_amount: 30000, status }] })
    assert.deepEqual(await open(isWaiting, { product: 'deposit_backed', collateral: null, guarantors: [] }), [sent, busy, unpaid])
    await detail.getByText(/Your application is safe and nothing has been paid out\. You can keep waiting or cancel\./).waitFor()
    assert.deepEqual(await open(isWaiting, guarantor('invited')), [sent, busy, 'next: Your guarantors accept', unpaid])
    assert.deepEqual(await open(isWaiting, guarantor('accepted')), [sent, busy, 'done: Your guarantors accept', unpaid])
    await detail.getByText(/You can keep waiting\.$/).waitFor()
    assert.deepEqual(await open(isReserved, guarantor('invited')), [sent, registered, 'now: Your guarantors accept', unpaid])
    registry.instead = {}

    // Refused: the page says why until it has been read, and the form is back
    // for another try.
    await applyWithXlm()
    const why = 'That wallet still backs another member’s loan. Apply again with a different wallet.'
    const refusedSteps = [sent, 'refused: Not registered on Stellar']
    registry.answer = { status: 'declined', reservation: { state: 'refused', message: why } }
    await toast(why).waitFor()
    await borrowCard.getByText(why).waitFor()
    assert.deepEqual(await stepsIn(borrowCard), refusedSteps)
    assert.equal(await lock.count(), 0)
    await noSidewaysScroll()
    await picture(borrowCard, 'steps-refused')
    await borrowCard.getByRole('button', { name: 'Back to the form' }).click()
    await page.getByRole('button', { name: 'Apply for this loan' }).waitFor()
    assert.equal(await openCard.count(), 0)
    await loanRow.click()
    await detail.getByText(why).waitFor()
    assert.deepEqual(await stepsIn(detail), refusedSteps)
    assert.equal(await detail.getByRole('button').count(), 0)

    // Nothing left to do, but the payout was refused: the page says so and goes
    // on asking until the loan is paid.
    const held = { status: 'pending', reservation: reserved, waiting: true, message: 'Your verification has expired.' }
    Object.assign(registry, { loan: { status: 'pending', reservation: reserved }, answer: held })
    await visit('/borrow', 'reserving')
    await openCard.getByText('Not paid out yet: Your verification has expired.').waitFor()
    registry.answer = { status: 'active', reservation: reserved }
    await visit('/borrow', 'reserving')
    await page.getByText('Your loan is registered on Stellar and paid out').first().waitFor()
    await openCard.getByText('active', { exact: true }).waitFor()
    // From before the registry: nothing to wait for, and nothing to lock.
    const old = 'Cancel it and apply again.'
    registry.loan = { status: 'pending', reservation: { state: 'missing', message: old } }
    registry.asked = 0
    await visit('/borrow', 'reserving')
    await loanRow.click()
    await detail.getByText(old).waitFor()
    assert.deepEqual(await stepsIn(detail), [])
    await detail.getByRole('button', { name: 'Cancel this application' }).waitFor()
    assert.equal(await page.getByRole('button', { name: /^Lock / }).count(), 0)
    assert.equal(registry.asked, 0)
    assert.equal(await onStellar.count(), 0)
    await noSidewaysScroll()
    // Copied in when the registry was set up: never reserved, and still on it.
    registry.loan = { status: 'active', recorded }
    await visit('/borrow', 'reserving')
    await loanRow.click()
    await seeOnStellar()
    assert.doesNotMatch(await detail.innerText(), /reserved|registered/i)
    // The loan's money is one click from the form that pays it out, and so is
    // the balance on the dashboard. Deposit still opens Deposit.
    const withdrawAmount = page.getByLabel('Withdraw amount')
    const opensWithdraw = async from => {
        await from.click()
        await withdrawAmount.waitFor()
        assert.ok(await withdrawAmount.evaluate(input => {
            const { top, bottom } = input.getBoundingClientRect()
            return top >= 0 && bottom <= innerHeight
        }))
    }
    await opensWithdraw(detail.getByRole('link', { name: 'Withdraw it on the Lend page' }))
    await visit('/dashboard')
    await opensWithdraw(page.getByRole('button', { name: 'Withdraw', exact: true }))
    await visit('/dashboard')
    await page.getByRole('button', { name: 'Deposit', exact: true }).click()
    await page.getByLabel('Deposit amount').waitFor()
    assert.equal(await withdrawAmount.count(), 0)

    // Each payment links to its own transaction. One that isn't on Stellar yet
    // says so, and gets its link without a reload.
    const paymentCard = page.locator('.lending-card-payment-history')
    const paymentLinks = () => paymentCard.getByRole('link').evaluateAll(all => all.map(a => [a.innerText, a.href]))
    const explorer = 'https://stellar.expert/explorer/testnet/'
    const toContract = ['View contract', explorer + 'contract/' + recorded.contract_id]
    links = [linkedWallet('A'), linkedWallet('B')]
    await visit('/pay', 'repaying')
    await paymentCard.getByText('₱212.00').waitFor()
    assert.doesNotMatch(await paymentCard.innerText(), /Stellar/)
    assert.deepEqual(await paymentLinks(), [])
    paymentRecorded = { ...recorded, tx_hash: null }
    await visit('/pay', 'repaying')
    await paymentCard.getByText('Waiting for Stellar').waitFor()
    assert.deepEqual(await paymentLinks(), [toContract])
    await noSidewaysScroll()
    paymentRecorded = recorded
    await page.clock.fastForward(15_000)
    await paymentCard.getByText('ccccc…cccc').waitFor()
    assert.deepEqual(await paymentLinks(), [toContract, ['ccccc…cccc', explorer + 'tx/' + recorded.tx_hash]])
    assert.equal(await paymentCard.getByText('Waiting for Stellar').count(), 0)
    await noSidewaysScroll()
    await picture(paymentCard, 'payments')

    // A visitor can verify the contract before any payments and then open
    // each confirmed repayment. Never link the reservation or a pending update.
    publicRecord = {
        loan: {
            id: loanId, status: 'active', product: 'deposit_backed', principal: 60000, rate_bps: 200,
            term_months: 3, principal_outstanding: 60000, repaid: 0, interest_paid: 0, deposit_locked: 66000,
            guarantor_locked: 0, applied_at: 1799999900, disbursed_at: 1800000000, closed_at: null,
            defaulted_at: null, reconciled_at: null,
        },
        loan_registry_contract_id: recorded.contract_id, policy_version: 1, borrower_cover: 0, pool_funded: 60000,
        locked_now: { collateral: 66000, lent: 60000, pledged: 0 }, collateral: null, guarantors: [],
        schedule: [], payments: [], recoveries: [], score_events: [],
    }
    const openRecord = async () => {
        await visit('/records/' + loanId, 'guest')
        await page.locator('.records-detail-amount').waitFor()
        await noSidewaysScroll()
    }
    const proofs = page.locator('a[href^="' + explorer + '"]')
    await openRecord()
    assert.deepEqual(await proofs.allTextContents(), ['Loan registry contract'])
    assert.equal(await proofs.getAttribute('href'), toContract[1])
    const hashes = ['a'.repeat(64), 'b'.repeat(64), null]
    publicRecord.payments = hashes.map((hash, i) => ({
        paid_at: 1800000100 + i, amount: 20000, principal_paid: 20000, interest_paid: 0, fee_paid: 0,
        split: null, recorded: { contract_id: recorded.contract_id, tx_hash: hash },
    }))
    Object.assign(publicRecord.loan, { principal_outstanding: 0, repaid: 60000, status: 'closed', closed_at: 1800000102 })
    await openRecord()
    const repayments = page.locator('.records-payment')
    assert.deepEqual(await repayments.evaluateAll(rows => rows.map(row => row.querySelector('a')?.href ?? null)),
        hashes.map(hash => hash && explorer + 'tx/' + hash))
    await repayments.last().getByText('Waiting for Stellar').waitFor()
    assert.equal(await proofs.count(), 3)
    delete publicRecord.loan_registry_contract_id
    for (const payment of publicRecord.payments) delete payment.recorded
    await openRecord()
    assert.equal(await proofs.count(), 0)
    assert.equal(await repayments.getByText('Waiting for Stellar').count(), 0)
    assert.deepEqual(errors, [])
    console.log('Passed at', width, 'px')
    await page.close()
}

;(async () => {
    const browser = await chromium.launch({ headless: true })
    try {
        await Promise.all([390, 1440].map(width => check(browser, width)))
    } finally {
        await browser.close()
    }
})().catch(err => { console.error(err); process.exitCode = 1 })
