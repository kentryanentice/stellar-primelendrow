// Build the full frontend with VITE_API_URL=/__audit and an empty
// VITE_PAYLOAD_PUBLIC_KEY. Route all traffic locally, including assets.
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const { chromium } = require('playwright')
const { Address, Networks, SorobanDataBuilder, StrKey, TransactionBuilder, xdr } = require('@stellar/stellar-sdk')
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

// The Stellar RPC, up to the point where the wallet is asked to sign: every
// account exists and every simulation succeeds.
function rpcResult({ method, params }) {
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
    const loanId = member['/loans/history'].items[0].id
    const lockKey = `plr:lock:Test SDF Network ; September 2015:${vault}:${loanId}`
    const lockHash = 'a'.repeat(64)
    // The member's loan list, with the loan backed by XLM from A instead.
    const backedByA = (key, loan, collateral) => {
        const data = structuredClone(member[key])
        Object.assign((data.items ?? data.loans)[0], { product: 'xlm_collateral', ...loan, collateral: {
            ...lockTerms, wallet_address: address('A'), locked_stroops: 0, lock_tx_hash: null,
            principal_centavos: 60000, health_pct: null, ...collateral,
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
                return await route.fulfill({ json: { jsonrpc: '2.0', id: call.id, result: rpcResult(call) },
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
                    items: [{ id: 7, loan_id: loanId, product: 'xlm_collateral', excess: 0, paid_at: 1800000000, ...split }] })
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
        if (mode === 'wallets') {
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
                return respond({ ...lockTerms, loan_id: loanId, status: 'pending', rate_bps: 200, principal: 60000,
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
    await visit('/lending')
    await page.getByText('Total deposited', { exact: true }).waitFor()
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)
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
    const lock = page.getByRole('button', { name: 'Lock with Varial', exact: true })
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
