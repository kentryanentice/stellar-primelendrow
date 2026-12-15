// Build the full frontend with VITE_API_URL=/__audit and an empty
// VITE_PAYLOAD_PUBLIC_KEY. Route all traffic locally, including assets.
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const { chromium } = require('playwright')

const dist = path.resolve(process.argv[2])
const member = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'))
const origin = 'https://plr.invalid'

async function check(browser, width) {
    const page = await browser.newPage({ viewport: { width, height: 940 }, serviceWorkers: 'block' })
    page.setDefaultTimeout(6000)
    const errors = []
    const requests = []
    const confirmations = []
    const loanId = member['/loans/history'].items[0].id
    const lockKey = 'plr:lock:Test SDF Network ; September 2015:fixture:' + loanId
    const lockHash = 'a'.repeat(64)
    let mode = 'member'
    page.on('pageerror', err => errors.push(err.message))
    await page.route('**/*', async route => {
        const req = route.request()
        const url = new URL(req.url())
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
        if (mode === 'pending' && key === '/auth/session') return respond({ ...member[key], role: 'Pending' })
        if (mode === 'outage' && key === '/loans') return route.fulfill({ status: 503 })
        if (mode === 'resume') {
            if (key === '/pool') {
                const pool = structuredClone(member[key])
                pool.params.collateral_contract = 'fixture'
                return respond(pool)
            }
            if (key === '/loans' || key === '/loans/history') {
                const data = structuredClone(member[key])
                const loan = (data.items ?? data.loans)[0]
                Object.assign(loan, {
                    product: 'xlm_collateral', status: 'cancelled', schedule: [],
                    collateral: {
                        wallet_address: 'fixture', status: 'cancelled', required_stroops: 600000000,
                        locked_stroops: 0, lock_tx_hash: null, principal_centavos: 60000,
                        health_pct: null, priced_centavos_per_xlm: 1200,
                        priced_usd_per_xlm_e8: 20000000, priced_usd_php_centavos: 6000,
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
    await page.locator('.kyc-step[aria-current="step"]').waitFor()
    assert.equal(await page.locator('.kyc-step[aria-label]').count(), 5)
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
    await page.evaluate(([key, hash]) => localStorage.setItem(key, hash), [lockKey, lockHash])
    await visit('/borrow', 'resume')
    await page.locator('.lending-loan-summary').first().click()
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
