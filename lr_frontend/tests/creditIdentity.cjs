// Full frontend built with VITE_API_URL=/__audit and payload encryption off.
// Simulate the API and serve all assets in memory. No real accounts or uploads.
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const { chromium } = require('playwright')
const dist = path.resolve(process.argv[2])
const origin = 'https://identity.invalid'
const marker = 'fictional-document-82944'
const publicHash = 'f'.repeat(64)
const registryContract = 'CAPR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR77LP'
const image = Buffer.from('synthetic-' + marker)
const data = 'data:image/png;base64,' + image.toString('base64')

async function checkStorage(page) {
    const snapshot = await page.evaluate(async () => {
        const request = indexedDB.open('primelendrow-kyc', 1)
        const drafts = await new Promise((resolve, reject) => {
            request.onerror = reject
            request.onsuccess = () => {
                const db = request.result
                const entries = db.transaction('draft').objectStore('draft').getAll()
                entries.onsuccess = () => resolve(entries.result)
                entries.onerror = reject
                db.close()
            }
        })
        return { drafts, persistent: JSON.stringify([localStorage, sessionStorage]), caches: await caches.keys() }
    })
    assert.deepEqual(snapshot.drafts, [])
    assert.ok(!snapshot.persistent.includes(marker) && !snapshot.persistent.includes(data))
    assert.deepEqual(snapshot.caches, [])
}

async function run() {
    const browser = await chromium.launch({ headless: true, args: ['--disable-background-networking'] })
    try {
        const page = await browser.newPage({ serviceWorkers: 'block', viewport: { width: 390, height: 844 } })
        page.setDefaultTimeout(8000)
        let mode = 'abandon', sessions = 0, scans = 0
        const errors = []
        page.on('pageerror', error => errors.push(error.message))
        page.on('console', msg => {
            if (msg.text().includes(marker) || msg.text().includes(data)) errors.push('unexpected browser logging')
        })
        await page.route('**/*', async route => {
            const request = route.request()
            const url = new URL(request.url())
            if (url.origin !== origin) return route.abort()
            if (!url.pathname.startsWith('/__audit/')) {
                const file = path.join(dist, request.isNavigationRequest() ? 'index.html' : url.pathname)
                if (file.startsWith(dist + path.sep) && fs.existsSync(file) && fs.statSync(file).isFile()) return route.fulfill({ path: file })
                return route.fulfill({ status: 404 })
            }
            const key = url.pathname.slice('/__audit'.length)
            const ok = json => route.fulfill({ json, headers: { 'x-csrf-token': 'test' } })
            if (key === '/wallets') return ok({ wallets: [] })
            if (key === '/credit/score') return ok({ score: 50, updated_at: 1800000000 })
            if (key === '/auth/session') {
                sessions++
                return ok({ id: 'test', username: 'fixture', email: 'test@example.invalid',
                    role: ['confirmed','expired'].includes(mode) ? 'User' : 'Pending', created_at: 1800000000 })
            }
            if (key === '/kyc/status') {
                const confirmed = ['confirmed','expired'].includes(mode)
                const registry = confirmed || mode === 'pending' ? {
                    pending: mode === 'pending', current: mode === 'confirmed', last_failed: false,
                    revision: confirmed ? 1 : 0, member_hash: confirmed ? publicHash : null,
                    contract_id: confirmed ? registryContract : null,
                    tx_hash: confirmed ? 'c'.repeat(64) : null, expires_at: confirmed ? 1900000000 : null,
                } : null
                return ok({ verification_mode: mode === 'expired' ? 'testnet' : 'service', enrollment_available: true,
                    status: confirmed ? 'approved' : registry ? 'registering' : 'none', registry })
            }
            if (key === '/kyc/scan') {
                scans++
                const body = request.postDataJSON()
                if (Object.keys(body).join() !== 'id_image' || body.id_image !== data) errors.push('unexpected scan payload')
                return route.fulfill({ status: 422, json: { id_type: null, fields_read: [], message: 'Try a clearer photo.' } })
            }
            if (key.startsWith('/kyc/')) errors.push('unexpected KYC mutation')
            return ok({})
        })
        const open = () => page.goto(origin + '/verification', { waitUntil: 'domcontentloaded' })
        const upload = async () => {
            await page.locator('input[type=file]').setInputFiles({ name: marker + '.png', mimeType: 'image/png', buffer: image })
            await page.getByText('Ready to scan').waitFor()
        }
        await open()
        await upload()
        await checkStorage(page)
        await open()
        await page.locator('.kyc-browse').waitFor()
        assert.equal(scans, 0)
        mode = 'failure'
        await upload()
        await page.getByRole('button', { name: 'Continue', exact: true }).click()
        await page.getByText('ID scan unsuccessful').waitFor()
        await checkStorage(page)
        assert.equal(scans, 1)
        mode = 'pending'
        await open()
        await page.getByText('Confirming your credit identity').waitFor()
        assert.equal(await page.getByText('View credit identity').count(), 0)
        const before = sessions
        mode = 'confirmed'
        await page.getByText('Identity verified', { exact: true }).waitFor()
        await page.waitForTimeout(200)
        assert.ok(sessions > before)
        await checkStorage(page)
        await page.getByRole('button', { name: 'View credit identity' }).click()
        // the card shows the hash shortened; the full value is its title
        await page.getByTitle(publicHash, { exact: true }).waitFor()
        assert.equal(new URL(page.url()).pathname, '/settings')
        assert.equal(await page.getByRole('link', { name: 'View confirmation on Stellar Testnet' }).getAttribute('href'),
            'https://stellar.expert/explorer/testnet/tx/' + 'c'.repeat(64))
        assert.equal(await page.getByRole('link', { name: 'View registry contract on Stellar Testnet' }).getAttribute('href'),
            'https://stellar.expert/explorer/testnet/contract/' + registryContract)
        mode = 'expired'
        await page.goto(origin + '/settings', { waitUntil: 'domcontentloaded' })
        await page.getByTitle(publicHash, { exact: true }).waitFor()
        assert.equal(await page.locator('.settings-role-chip').textContent(), 'Member')
        await page.locator('.settings-hero-avatar-badge[aria-label="Verification required"]').waitFor()
        await page.getByRole('button', { name: 'Renew verification' }).click()
        await page.getByText('Verify your ID again').waitFor()
        await page.locator('.kyc-browse').waitFor()
        await page.getByText(/Testnet only.*without contacting the issuer/).waitFor({ state: 'visible' })
        assert.deepEqual(errors, [])
        console.log('Passed abandonment, rejection, simulated confirmation, session refresh, renewal, and browser storage checks')
    } finally {
        await browser.close()
    }
}
run().catch(e => { console.error(e); process.exitCode = 1 })
