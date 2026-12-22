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
        if (mode === 'waiting' || mode === 'resume') {
            if (key === '/pool') {
                const pool = structuredClone(member[key])
                pool.params.collateral_contract = vault
                return respond(pool)
            }
            if (key === '/wallets') return respond({ member_hash: null, wallets: [linkedWallet('A', 'disconnected'), linkedWallet('B')] })
            if (key === '/loans' || key === '/loans/history') {
                const data = structuredClone(member[key])
                const loan = (data.items ?? data.loans)[0]
                const status = mode === 'waiting' ? 'pending' : 'cancelled'
                Object.assign(loan, {
                    product: 'xlm_collateral', status, schedule: [],
                    collateral: {
                        ...lockTerms, wallet_address: address('A'), status, locked_stroops: 0,
                        lock_tx_hash: null, principal_centavos: 60000, health_pct: null,
                    },
                })
                return respond(data)
            }
            if (key === '/loans/' + loanId + '/collateral') return route.fulfill({ status: 503 })
            if (key === '/collateral/confirm') {
                confirmations.push(req.postDataJSON())
                return respond({ message: 'Return queued' })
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
    await visit('/pay')
    await page.getByText(/Paying early does not change/).waitFor()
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
    assert.deepEqual(errors, [])
    console.log('Passed at', width, 'px')
    await page.close()
}

;(async () => {
    const browser = await chromium.launch({ headless: true })
    try {
        for (const width of [390, 1440]) await check(browser, width)
    } finally {
        await browser.close()
    }
})().catch(err => { console.error(err); process.exitCode = 1 })
