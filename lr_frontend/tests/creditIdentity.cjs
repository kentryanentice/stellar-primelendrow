// Full frontend built with VITE_API_URL=/__audit and payload encryption off.
// Simulate the API and serve all assets in memory. No real accounts or uploads.
const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const fs = require('node:fs')
const path = require('node:path')
const { chromium } = require('playwright')
const { address, signedBy, simulateWallet } = require('./simulatedWallet.cjs')
const dist = path.resolve(process.argv[2])
const origin = 'https://identity.invalid'
const marker = 'fictional-document-82944'
const publicHash = 'f'.repeat(64)
const registryContract = 'CAPR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR77LP'
const image = Buffer.from('synthetic-' + marker)
const data = 'data:image/png;base64,' + image.toString('base64')
// The app recognizes this refusal by its text, so take the engine's own.
const unavailable = fs.readFileSync(path.join(__dirname, '../../lr_engine/src/api/wallets/obligations.rs'), 'utf8')
    .match(/UNAVAILABLE_ADDRESS: E = \(\s*StatusCode::CONFLICT,\s*"([^"]+)"/)[1]

// The built app on a phone-sized page. `api` answers the engine's routes and
// nothing else leaves the test.
async function openPage(browser, errors, api) {
    const page = await browser.newPage({ serviceWorkers: 'block', viewport: { width: 390, height: 844 } })
    page.setDefaultTimeout(8000)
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
        const ok = json => route.fulfill({ json, headers: { 'x-csrf-token': 'test' } })
        return api(url.pathname.slice('/__audit'.length), { route, request, ok })
    })
    return page
}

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

// Enrollment from the scan to the signature. 'signed' mode takes a capture
// file, so no camera is needed. The simulated engine spends an attempt in the
// same cases as the real one (see lr_engine/src/api/kyc/submit.rs).
// `minutes` is how far off the phone's clock is. The engine then also says how
// many seconds are left. With the right clock it doesn't, like an older engine.
async function checkEnrollment(browser, minutes = 0) {
    const errors = []
    const engine = {}
    const soon = () => ({ expires_at: Math.floor(Date.now() / 1000) + 600, ...(minutes ? { expires_in: 600 } : {}) })
    const page = await openPage(browser, errors, (key, { route, request, ok }) => {
        const refuse = (status, body) => route.fulfill({ status, body, contentType: 'text/plain' })
        const body = request.method() === 'POST' ? request.postDataJSON() : null
        if (body) engine.calls.push({ key, body })
        const { registry } = engine
        if (key === '/auth/session') {
            return ok({ id: 'test', username: 'fixture', email: 'test@example.invalid',
                role: registry?.current ? 'User' : 'Pending', created_at: 1800000000 })
        }
        if (key === '/kyc/status') {
            if (engine.offline) return route.abort('failed')
            return ok({ verification_mode: 'signed', enrollment_available: true,
                status: registry?.current ? 'approved' : registry ? 'registering' : 'none', registry })
        }
        if (key === '/kyc/scan') {
            return ok({ paper_ephilid: false, verification_mode: 'signed', attempt: crypto.randomUUID(), receipt: 'scan',
                turn: 'left', prompt: null, ...soon(), identity: { id_type: 'passport', first_name: 'Test',
                    middle_name: '', last_name: 'Member', id_number: marker, dob: '1990-01-01' } })
        }
        if (key === '/kyc/verify') {
            const message = 'PrimeLendRow identity verification\nAttempt: ' + body.attempt
            engine.verified.set(body.attempt, message)
            return ok({ message, ...soon(), activation_eligible: true })
        }
        if (key === '/kyc/submit') {
            const { fault } = engine
            engine.fault = null
            if (fault === 'request lost') return route.abort('failed')
            if (fault === 'signer busy') return refuse(503, 'Unavailable')
            const message = engine.verified.get(body.attempt)
            if (!message) return refuse(409, 'Verification expired or already used. Please scan your ID again.')
            const proven = signedBy(body.wallet_address, message, body.wallet_signature)
            // A refused address rolls back, so only this case keeps the attempt.
            if (proven && body.wallet_address === engine.taken) return refuse(409, unavailable)
            engine.verified.delete(body.attempt)
            if (!proven) return refuse(422, 'Verification failed. Please scan your ID again.')
            engine.jobs++
            engine.registry = { pending: true, current: false, last_failed: false, revision: 0, member_hash: null,
                contract_id: null, tx_hash: null, expires_at: null }
            // The submission commits, then the reply is lost on the way back.
            if (fault === 'reply lost') return route.abort('failed')
            return route.fulfill({ status: 202, json: { activated: false, registry_pending: true, message: 'Waiting' } })
        }
        return ok({})
    })
    await page.addInitScript(offset => {
        const now = Date.now
        Date.now = () => now() + offset
    }, minutes * 60_000)
    const wallet = await simulateWallet(page)
    const button = name => page.getByRole('button', { name, exact: true })
    const heading = name => page.getByRole('heading', { name, exact: true })
    const toast = text => page.getByText(text, { exact: true }).first().waitFor()
    const connect = button('Connect Varial wallet')
    const sign = button('Sign and submit')
    const pending = heading('Confirming your credit identity')
    const retry = 'Couldn’t confirm the submission. Sign again before the timer runs out.'
    const count = key => engine.calls.filter(call => call.key === key).length
    const confirm = () => {
        engine.registry = { ...engine.registry, pending: false, current: true, revision: 1, member_hash: publicHash,
            contract_id: registryContract, tx_hash: 'c'.repeat(64), expires_at: 1900000000 }
    }
    // Ten minutes from the last reply, whatever the phone's clock says.
    const fullTime = async () => {
        const [left, seconds] = (await page.getByRole('timer').textContent()).split(/\D/).map(Number)
        assert.ok(left * 60 + seconds > 570 && left * 60 + seconds <= 600, `${left}:${seconds} left`)
    }
    // A new member, up to the wallet step. One scan and one check get there.
    const verified = async () => {
        Object.assign(engine, { calls: [], verified: new Map(), registry: null, jobs: 0, taken: null, fault: null, offline: false })
        wallet.provider = 'A'
        wallet.prompts = 0
        await page.goto(origin + '/verification', { waitUntil: 'domcontentloaded' })
        await page.locator('input[type=file]').setInputFiles({ name: 'id.png', mimeType: 'image/png', buffer: image })
        await button('Continue').click()
        await button('Looks right').waitFor()
        await fullTime()
        await button('Looks right').click()
        const capture = { attempt: await page.locator('.kyc-camera code').textContent(),
            captures: ['front', 'turn', 'return'], attestation: { payload: 'capture', signature: 'capture' } }
        await page.locator('input[accept*=json]').setInputFiles({ name: 'capture.json', mimeType: 'application/json',
            buffer: Buffer.from(JSON.stringify(capture)) })
        await button('Verify').click()
        await button('Continue').click()
        await connect.waitFor()
        await fullTime()
    }

    // W7-01: closing the chooser or the signing prompt submits nothing. The
    // retry, double-clicked, reuses the verification and registers once.
    await verified()
    wallet.decline = 'access'
    await connect.click()
    await connect.click()
    wallet.decline = 'sign'
    await sign.click()
    await toast('Signature cancelled. You can sign again before the timer runs out.')
    assert.equal(count('/kyc/submit'), 0)
    await sign.dblclick()
    await pending.waitFor()
    assert.deepEqual(engine.calls.map(call => call.key), ['/kyc/scan', '/kyc/verify', '/kyc/submit'])
    assert.deepEqual([wallet.prompts, engine.jobs], [2, 1])
    confirm()
    await heading('Identity verified').waitFor()
    assert.equal(count('/kyc/submit'), 1)
    await checkStorage(page)

    // An address this member can't use keeps the verification. Another wallet
    // finishes the same attempt.
    await verified()
    engine.taken = address('A')
    await connect.click()
    await sign.click()
    await toast(unavailable + '. Choose another wallet.')
    wallet.provider = 'B'
    await connect.click()
    await sign.click()
    await pending.waitFor()
    assert.deepEqual([count('/kyc/scan'), count('/kyc/verify'), engine.jobs], [1, 1, 1])
    assert.deepEqual(engine.calls.slice(2).map(call => call.body.wallet_address), [address('A'), address('B')])

    // W7-04: the submission commits but its reply is lost. The pending screen
    // opens without a reload, and nothing is sent again.
    await verified()
    await connect.click()
    engine.fault = 'reply lost'
    await sign.click()
    await pending.waitFor()
    assert.deepEqual([count('/kyc/submit'), engine.jobs], [1, 1])

    // Nobody signed that registration in time, so the engine closed it. The
    // member is told and can start over on the same page.
    engine.registry = { ...engine.registry, pending: false, last_failed: true }
    await toast('Registration was not confirmed. Please verify again.')
    await heading('Upload your ID').waitFor()

    // W7-04: the connection drops, so the status can't be read either. Signing
    // again finds the registration, pending or already confirmed, instead of
    // asking for a new scan.
    for (const settled of [false, true]) {
        await verified()
        await connect.click()
        Object.assign(engine, { fault: 'reply lost', offline: true })
        await sign.click()
        await toast(retry)
        if (settled) confirm()
        engine.offline = false
        await sign.click()
        await (settled ? heading('Identity verified') : pending).waitFor()
        assert.deepEqual([count('/kyc/scan'), count('/kyc/submit'), engine.jobs], [1, 2, 1])
    }

    // The submission never arrives, or the signer is busy. Either way the
    // same verification is signed again.
    for (const [fault, message] of [['request lost', retry],
        ['signer busy', 'Registration is temporarily unavailable. Try signing again before the timer expires.']]) {
        await verified()
        await connect.click()
        engine.fault = fault
        await sign.click()
        await toast(message)
        assert.equal(engine.jobs, 0)
        await sign.click()
        await pending.waitFor()
        assert.deepEqual([count('/kyc/scan'), count('/kyc/submit'), engine.jobs], [1, 2, 1])
    }

    // An attempt the engine no longer accepts, and a signature it can't
    // verify, both need a new scan.
    for (const [change, message] of [
        [() => engine.verified.clear(), 'Verification expired or already used. Please scan your ID again.'],
        [() => engine.verified.forEach((_, id, all) => all.set(id, 'another message')), 'Verification failed. Please scan your ID again.'],
    ]) {
        await verified()
        await connect.click()
        change()
        await sign.click()
        await toast(message)
        await heading('Upload your ID').waitFor()
        assert.equal(engine.jobs, 0)
    }

    // W7-02: the attempt runs out after a cancelled signature. Nothing was
    // submitted, and the member starts from a new scan.
    await page.clock.install()
    await verified()
    await connect.click()
    wallet.decline = 'sign'
    await sign.click()
    await toast('Signature cancelled. You can sign again before the timer runs out.')
    await page.clock.fastForward(600_000)
    await toast('Verification expired. Please scan your ID again.')
    await heading('Upload your ID').waitFor()
    assert.deepEqual([count('/kyc/submit'), engine.jobs], [0, 0])

    assert.deepEqual(errors, [])
    console.log('Passed enrollment signature cancellation, refused address, lost reply and expiry checks'
        + (minutes ? ` with the phone clock ${Math.abs(minutes)} minutes ${minutes > 0 ? 'fast' : 'slow'}` : ''))
    await page.close()
}

// A photo over the server's limits is sent as an upright JPEG that fits. One
// within them is sent as it is, and so is every photo in signed mode, where
// the capture app hashes the same file.
async function checkPhotoSizes(browser) {
    const errors = []
    let mode = 'service', sent = null
    const page = await openPage(browser, errors, (key, { request, ok }) => {
        if (key === '/auth/session') {
            return ok({ id: 'test', username: 'fixture', email: 'test@example.invalid', role: 'Pending', created_at: 1800000000 })
        }
        if (key === '/kyc/status') return ok({ verification_mode: mode, enrollment_available: true, status: 'none', registry: null })
        if (key === '/kyc/scan') {
            sent = request.postDataJSON().id_image
            return ok({ paper_ephilid: false, verification_mode: mode, attempt: crypto.randomUUID(), receipt: 'scan',
                ...(mode === 'signed' ? { turn: 'left', prompt: null } : { prompt: 'front' }),
                expires_at: Math.floor(Date.now() / 1000) + 300, expires_in: 300, identity: { id_type: 'philsys',
                    first_name: 'Test', middle_name: '', last_name: 'Member', id_number: '0000', dob: '1990-01-01' } })
        }
        return ok({})
    })
    const open = async () => {
        await page.goto(origin + '/verification', { waitUntil: 'domcontentloaded' })
        await page.locator('.kyc-browse').waitFor()
        sent = null
    }
    const choose = (buffer, mimeType = 'image/jpeg') =>
        page.locator('input[type=file]').setInputFiles({ name: 'id', mimeType, buffer })
    const scan = async buffer => {
        await open()
        await page.getByText('fill the photo with only the half').waitFor()
        await choose(buffer)
        await page.getByText('Ready to scan').waitFor()
        await page.getByRole('button', { name: 'Continue', exact: true }).click()
        // A National ID without a middle name says so.
        await page.getByText('None on this ID', { exact: true }).waitFor()
        return Buffer.from(sent.split('base64,')[1], 'base64')
    }
    // Red, with blue in the top left quarter.
    const photo = async (width, height) => Buffer.from(await page.evaluate(([w, h]) => {
        const canvas = Object.assign(document.createElement('canvas'), { width: w, height: h })
        const ctx = canvas.getContext('2d')
        ctx.fillStyle = '#f00'
        ctx.fillRect(0, 0, w, h)
        ctx.fillStyle = '#00f'
        ctx.fillRect(0, 0, w / 2, h / 2)
        return canvas.toDataURL('image/jpeg').split(',')[1]
    }, [width, height]), 'base64')
    // Width, height, and which top corner is blue.
    const look = () => page.evaluate(async src => {
        const img = Object.assign(new Image(), { src })
        await img.decode()
        const { naturalWidth: w, naturalHeight: h } = img
        const canvas = Object.assign(document.createElement('canvas'), { width: w, height: h })
        const ctx = canvas.getContext('2d')
        ctx.drawImage(img, 0, 0)
        const blue = x => ctx.getImageData(x, h / 4, 1, 1).data[2] > 200
        return [w, h, blue(w / 4) ? 'left' : blue(w * 3 / 4) ? 'right' : 'none']
    }, sent)

    await open()
    const small = await photo(1200, 900)
    const large = await photo(5000, 4000)
    // The same large photo from a phone held sideways (EXIF orientation 6).
    const turned = Buffer.concat([large.subarray(0, 2),
        Buffer.from('ffe1002245786966000049492a000800000001001201030001000000060000000000' + '0000', 'hex'), large.subarray(2)])
    const heavy = Buffer.concat([small, Buffer.alloc(9 << 20)])

    assert.ok((await scan(small)).equals(small))
    for (const [file, expected] of [[large, [4000, 3200, 'left']], [turned, [3200, 4000, 'right']], [heavy, [1200, 900, 'left']]]) {
        const copy = await scan(file)
        assert.ok(sent.startsWith('data:image/jpeg;') && copy.length <= 8 << 20 && !copy.equals(file))
        assert.deepEqual(await look(), expected)
    }
    await open()
    await choose(Buffer.alloc(9 << 20, 1), 'image/png')
    await page.getByText('Unable to read this image.').first().waitFor()
    assert.equal(await page.getByText('Ready to scan').count(), 0)

    mode = 'signed'
    assert.ok((await scan(turned)).equals(turned))
    await open()
    await choose(heavy)
    await page.getByText('Choose a JPEG, PNG or WebP up to 8 MB.').first().waitFor()
    assert.equal(sent, null)
    assert.deepEqual(errors, [])
    console.log('Passed large, turned, damaged and unchanged ID photo checks')
    await page.close()
}

async function checkVerificationNavigation(browser) {
    const errors = []
    let role = 'Verifying'
    const page = await openPage(browser, errors, (key, { ok }) => {
        if (key === '/auth/session') return ok({ id: 'test', role, username: 'fixture', email: 'test@example.invalid', created_at: 1800000000 })
        if (key === '/kyc/status') return ok({ status: 'verifying', submitted_at: 1800000000, registry: null })
        if (key === '/lending/admin/actions') return ok({ actions: [], contract_id: null })
        if (key === '/lending/admin/loans') return ok({ items: [publicHash, null].map((member_hash, i) => ({
            id: `loan-${i}`, borrower: `borrower${i}`, product: 'xlm_collateral', principal: 60000, principal_outstanding: 60000,
            rate_bps: 200, term_months: 3, status: 'active', arrears: 0, disbursed_at: 1800000000, defaulted_at: null, closed_at: null,
            member_hash, schedule: [], recoveries: [], movements: [],
            ...(member_hash && { recorded: { contract_id: 'C' + 'A'.repeat(55), tx_hash: 'e'.repeat(64) } }),
            collateral: { wallet_address: address('A'), required_stroops: 1, locked_stroops: 1, status: 'locked' },
        })), page: 1, total_pages: 1, total: 2 })
        if (key.startsWith('/lending/admin/')) return ok({ items: [], page: 1, total_pages: 1, total: 0 })
        if (key === '/credit/score') return ok({ score: 50, updated_at: 1800000000 })
        return ok({})
    })
    await page.setViewportSize({ width: 1280, height: 800 })
    await page.goto(origin + '/dashboard')
    await page.getByText('Verification in progress', { exact: true }).waitFor()
    assert.equal(await page.getByTitle('Operations').count(), 0)
    await page.getByRole('button', { name: 'Check status in Settings' }).click()
    await page.getByText('Checking your identity', { exact: true }).waitFor()
    assert.doesNotMatch(await page.locator('body').innerText(), /under review|reviewer|24–48 hours/i)

    role = 'Admin'
    await page.goto(origin + '/admin')
    await page.getByTitle('Operations').waitFor()
    await page.getByRole('heading', { name: 'Lending operations' }).waitFor()
    // A loan's credit identity sits with the wallet its XLM came from, and with
    // the loan's own record on Stellar once it has one.
    const detail = page.locator('.lending-loan-detail')
    await page.getByRole('button', { name: /borrower0/ }).click()
    const explorer = 'https://stellar.expert/explorer/testnet/'
    assert.deepEqual(await detail.locator('a').evaluateAll(all => all.map(a => a.getAttribute('href'))),
        ['/identity/' + publicHash, explorer + 'tx/' + 'e'.repeat(64), explorer + 'contract/C' + 'A'.repeat(55)])
    assert.match(await detail.innerText(),
        /Credit identity:\s+fffff…ffff\s+Recorded on Stellar:\s+eeeee…eeee\s+·\s+View contract\s+Collateral: /)
    await page.getByRole('button', { name: /borrower1/ }).click()
    await detail.getByText('No credit identity on this loan').waitFor()
    assert.equal(await detail.locator('a').count(), 0)
    assert.deepEqual(errors, [])
    await page.close()
}

async function run() {
    const browser = await chromium.launch({ headless: true, args: ['--disable-background-networking'] })
    try {
        await checkVerificationNavigation(browser)
        let mode = 'abandon', sessions = 0, scans = 0
        const errors = []
        const page = await openPage(browser, errors, (key, { route, request, ok }) => {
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
        await checkPhotoSizes(browser)
        await Promise.all([0, 6, -6].map(minutes => checkEnrollment(browser, minutes)))
    } finally {
        await browser.close()
    }
}
run().catch(e => { console.error(e); process.exitCode = 1 })
