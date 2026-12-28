// Settings wallet changes against a simulated wallet extension and engine.
// Build the full frontend with VITE_API_URL=/__audit, VITE_STELLAR_NETWORK=testnet
// and payload encryption off. All traffic stays inside the test.
const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const fs = require('node:fs')
const path = require('node:path')
const { chromium } = require('playwright')
const { address, short, signedBy, simulateWallet } = require('./simulatedWallet.cjs')

const dist = path.resolve(process.argv[2])
const origin = 'https://wallets.invalid'
const memberHash = 'e'.repeat(64)
const registryContract = 'CAPR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR77LP'
// The member reads the engine's own words when it refuses, so take them from it.
const lastWallet = fs.readFileSync(path.join(__dirname, '../../lr_engine/src/api/wallets/disconnect.rs'), 'utf8')
    .match(/LAST_WALLET: E = \(\s*StatusCode::CONFLICT,\s*"([^"]+)"/)[1]

// Settings for a member with the wallets in `linked` ('AB' is A and B), the
// wallet extension on A, and what a check needs to act on it and read it back.
async function openSettings(browser, width, linked) {
    const page = await browser.newPage({ viewport: { width, height: 940 }, serviceWorkers: 'block' })
    page.setDefaultTimeout(8000)
    const errors = []
    page.on('pageerror', err => errors.push(err.message))
    const wallet = await simulateWallet(page)

    // The engine side: one-time challenges that name the change, and a
    // proof accepted only for that change, signed by that wallet.
    const engine = {
        wallets: [...linked].map((name, i) => ({ id: 'wallet-' + i, address: address(name), label: null,
            source: i === 0 ? 'kyc_verified' : 'user_added', status: 'active',
            connected_at: 1800000000 + i, disconnected_at: null, public: false })),
        challenges: new Map(),
        requests: [],
        dropNextConnect: false,
        // The public page: who is looking, what was asked, and a lookup that fails.
        signedOut: false,
        lookups: [],
        lookupDown: false,
        verification: { status: 'verified', expires_at: 1900000000, renewals: 1, history: [
            { revision: 1, verified_at: 1800000000, expires_at: 1850000000, tx_hash: 'b'.repeat(64) },
            { revision: 2, verified_at: 1840000000, expires_at: 1900000000, tx_hash: 'c'.repeat(64) },
        ] },
        // What each listed wallet backed; one listed under the earlier wording has null.
        loans: {},
    }
    const sent = key => engine.requests.filter(r => r.key === key)
    const onlyLink = row => !engine.wallets.some(w => w !== row && w.status === 'active')
    await page.route('**/*', async route => {
        const req = route.request()
        const url = new URL(req.url())
        if (url.origin !== origin) return route.abort()
        if (!url.pathname.startsWith('/__audit/')) {
            const file = path.join(dist, req.isNavigationRequest() ? 'index.html' : url.pathname)
            if (file.startsWith(dist + path.sep) && fs.existsSync(file) && fs.statSync(file).isFile()) return route.fulfill({ path: file })
            return route.fulfill({ status: 404 })
        }
        const key = url.pathname.slice('/__audit'.length)
        const ok = json => route.fulfill({ json, headers: { 'x-csrf-token': 'test' } })
        const refuse = (status, body) => route.fulfill({ status, body, contentType: 'text/plain' })
        const body = req.method() === 'POST' ? req.postDataJSON() : null
        if (key.startsWith('/wallets/')) engine.requests.push({ key, body })
        const lookup = key.match(/^\/public\/credit-identities\/([^/]+)\/wallets$/)
        if (lookup) {
            engine.lookups.push(lookup[1])
            if (engine.lookupDown) return refuse(500, 'Unable to load public wallets')
            const known = lookup[1] === memberHash
            const addresses = known ? engine.wallets.filter(w => w.status === 'active' && w.public).map(w => w.address) : []
            return ok({ member_hash: lookup[1], registry: registryContract,
                verification: known ? engine.verification : null, addresses,
                wallets: addresses.map(a => ({ address: a, loans: a in engine.loans ? engine.loans[a] : { unpaid: 0, paid: 0 } })) })
        }
        if (engine.signedOut) return refuse(401, 'Not authenticated')
        if (key === '/auth/session') {
            return ok({ id: 'test', username: 'fixture', email: 'test@example.invalid', role: 'User', created_at: 1800000000 })
        }
        if (key === '/kyc/status') {
            return ok({ verification_mode: 'service', enrollment_available: true, status: 'approved', registry: {
                pending: false, current: true, last_failed: false, revision: 1, member_hash: memberHash,
                contract_id: registryContract, tx_hash: 'c'.repeat(64), expires_at: 1900000000 } })
        }
        if (key === '/credit/score') return ok({ score: 50, updated_at: 1800000000 })
        if (key === '/wallets') return ok({ member_hash: memberHash, wallets: engine.wallets })
        if (key === '/wallets/challenge') {
            const leaving = body.action === 'unlink'
                ? engine.wallets.find(w => w.id === body.wallet_id && w.status === 'active')
                : null
            const target = body.action === 'unlink' ? leaving?.address : body.address
            if (!target) return refuse(404, 'Wallet not found')
            if (leaving && onlyLink(leaving)) return refuse(409, lastWallet)
            const nonce = crypto.randomUUID()
            const message = `PrimeLendRow wallet verification\nAction: ${body.action}\nWallet: ${target}\nPublic listing: ${body.publish ?? 'unchanged'}\nNonce: ${nonce}`
            engine.challenges.set(nonce, { action: body.action, address: target, publish: body.publish, message })
            return ok({ nonce, message, expires_at: 1900000000 })
        }
        if (key === '/wallets/connect' || key === '/wallets/disconnect') {
            const linking = key === '/wallets/connect'
            const proof = engine.challenges.get(body.nonce)
            engine.challenges.delete(body.nonce)
            const row = linking
                ? engine.wallets.find(w => w.address === body.address)
                : engine.wallets.find(w => w.id === body.wallet_id && w.status === 'active')
            const target = linking ? body.address : row?.address
            if (!proof || proof.action !== (linking ? 'link' : 'unlink') || proof.address !== target) {
                return refuse(400, 'Verification challenge expired or invalid — try again')
            }
            if (!signedBy(target, proof.message, body.signature)) {
                return refuse(401, 'Wallet verification failed')
            }
            if (!linking) {
                if (onlyLink(row)) return refuse(409, lastWallet)
                Object.assign(row, { status: 'disconnected', disconnected_at: 1800000100, public: false })
                return ok({ message: 'Wallet disconnected' })
            }
            let linked = row
            if (!linked) {
                linked = { id: 'wallet-' + engine.wallets.length, address: target, label: body.label ?? null,
                    source: 'user_added', status: 'disconnected', connected_at: 1800000050, disconnected_at: null, public: false }
                engine.wallets.push(linked)
            }
            if (linked.status !== 'active') Object.assign(linked, { status: 'active', disconnected_at: null, public: proof.publish === true })
            else if (typeof proof.publish === 'boolean') linked.public = proof.publish
            // The change commits, then the reply is lost on the way back.
            if (engine.dropNextConnect) { engine.dropNextConnect = false; return route.abort('failed') }
            return ok(linked)
        }
        return ok({})
    })

    const card = page.locator('.settings-card-wallets')
    const button = name => card.getByRole('button', { name, exact: true })
    const activeRow = name => page.locator('.settings-wallet-list:not(.is-history) > .settings-wallet-row',
        { has: page.getByTitle(address(name), { exact: true }) })
    const add = button('Add wallet')
    const toast = text => page.getByText(text, { exact: true }).first().waitFor()
    const until = async (test, what) => {
        for (let i = 0; i < 160 && !test(); i++) await page.waitForTimeout(50)
        if (!test()) throw new Error('Timed out waiting for ' + what)
    }
    // Nothing under way, and the list has been read again (its placeholder is hidden from readers).
    const idle = () => page.waitForFunction(() =>
        !document.querySelector('.settings-wallet-spin, .settings-wallet-list[aria-hidden]'))
    const remove = async name => {
        await activeRow(name).getByRole('button', { name: 'Disconnect' }).click()
        await activeRow(name).getByRole('button', { name: 'Yes' }).click()
    }
    // The active wallets on screen, checked against the engine's.
    const links = async () => {
        await idle()
        const names = test => [...'ABCDEFG'].filter(name => test(address(name))).join('')
        const shown = await card.locator('.settings-wallet-list:not(.is-history) .settings-wallet-address')
            .evaluateAll(rows => rows.map(row => row.title))
        const active = names(a => engine.wallets.some(w => w.address === a && w.status === 'active'))
        assert.equal(names(a => shown.includes(a)), active)
        return active
    }
    // The card hides whatever overflows it, so each part must end inside it.
    // In a row, the buttons must leave the address and its badges readable.
    const layout = async () => {
        await page.evaluate(() => document.fonts.ready)
        assert.deepEqual(await card.evaluate(el => {
            const box = part => part.getBoundingClientRect()
            const problems = []
            for (const part of el.children) {
                if (box(part).bottom > box(el).bottom || box(part).right > box(el).right) problems.push(part.className + ' is cut off')
            }
            for (const row of el.querySelectorAll('.settings-wallet-row')) {
                const name = row.querySelector('.settings-wallet-address')
                if (row.scrollWidth > row.clientWidth) problems.push(name.textContent + ' runs out of its row')
                if (name.scrollWidth > name.clientWidth) problems.push(name.textContent + ' is cut short')
                const controls = row.querySelector('.settings-wallet-actions, .settings-wallet-confirm')
                for (const text of row.querySelectorAll('.settings-wallet-address, .settings-wallet-badge, .settings-wallet-meta')) {
                    const [a, b] = [box(text), controls && box(controls)]
                    if (b && a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom) {
                        problems.push(text.textContent + ' is covered')
                    }
                }
            }
            return problems
        }), [])
    }
    const finish = async () => {
        assert.deepEqual(errors, [])
        await page.close()
    }

    await page.goto(origin + '/settings', { waitUntil: 'domcontentloaded' })
    await activeRow(linked[0]).waitFor()
    return { page, wallet, engine, sent, card, button, add, activeRow, toast, until, idle, remove, links, layout, finish }
}

// Adding, listing and removing wallets, each change signed by its own wallet.
async function signedChanges(browser, width) {
    const { page, wallet, engine, sent, add, activeRow, toast, until, idle, remove, finish } =
        await openSettings(browser, width, 'A')

    // W7-03: closing the wallet chooser changes nothing.
    wallet.decline = 'access'
    await add.click()
    await toast('Wallet selection cancelled. Nothing was changed.')
    assert.equal(engine.requests.length, 0)

    // W7-03: declining the add signature sends no link.
    wallet.provider = 'B'
    wallet.decline = 'sign'
    await add.click()
    await toast('Signature cancelled. Nothing was changed.')
    await until(() => wallet.prompts === 1, 'the declined add prompt')
    await idle()
    assert.equal(sent('/wallets/connect').length, 0)

    // W7-03 and W7-04: the retry, double-clicked, with the listing choice
    // in the signed request, takes effect once.
    await page.locator('.settings-wallet-consent input').check()
    await add.dblclick()
    await activeRow('B').getByText('Public', { exact: true }).waitFor()
    await idle()
    assert.deepEqual(sent('/wallets/challenge').at(-1).body, { action: 'link', address: address('B'), publish: true })
    assert.equal(sent('/wallets/connect').length, 1)
    assert.deepEqual(Object.keys(sent('/wallets/connect')[0].body).sort(), ['address', 'nonce', 'signature'])

    // W6-01: removing B needs B's signature. On another account, nothing is asked.
    wallet.provider = 'A'
    const challenges = sent('/wallets/challenge').length
    await remove('B')
    await toast(`Switch your wallet to ${short('B')} to sign this change.`)
    await idle()
    assert.equal(sent('/wallets/challenge').length, challenges)

    // W7-03: declining the removal signature keeps both links.
    wallet.provider = 'B'
    wallet.decline = 'sign'
    await remove('B')
    await until(() => wallet.prompts === 3, 'the declined removal prompt')
    await idle()
    assert.equal(sent('/wallets/disconnect').length, 0)
    await activeRow('B').waitFor()

    // W6-01: the signed removal takes effect once and leaves A active.
    await remove('B')
    await activeRow('B').waitFor({ state: 'detached' })
    await idle()
    const removal = sent('/wallets/disconnect')
    assert.equal(removal.length, 1)
    assert.equal(removal[0].body.wallet_id, 'wallet-1')
    assert.deepEqual(Object.keys(removal[0].body).sort(), ['nonce', 'signature', 'wallet_id'])
    assert.deepEqual(sent('/wallets/challenge').at(-1).body, { action: 'unlink', wallet_id: 'wallet-1' })
    await activeRow('A').waitFor()

    // Task 5: the listing choice for an existing link, signed by that wallet.
    wallet.provider = 'A'
    await activeRow('A').getByRole('button', { name: 'Make public' }).click()
    await activeRow('A').getByText('Public', { exact: true }).waitFor()
    await idle()
    assert.deepEqual(sent('/wallets/challenge').at(-1).body, { action: 'link', address: address('A'), publish: true })

    // W7-04: the add commits but its reply is lost. The reloaded list shows
    // the result, and nothing is sent again.
    wallet.provider = 'C'
    engine.dropNextConnect = true
    await add.click()
    await activeRow('C').waitFor()
    await idle()
    assert.equal(sent('/wallets/connect').filter(r => r.body.address === address('C')).length, 1)
    await finish()
}

// W9-01 and W9-02: the only wallet is replaced, never just removed, and a step
// given up part-way leaves the links as they were.
async function replaceOnlyWallet(browser, width) {
    const { page, wallet, engine, sent, card, button, add, activeRow, toast, until, idle, remove, links, layout, finish } =
        await openSettings(browser, width, 'A')
    const replace = name => activeRow(name).getByRole('button', { name: 'Replace' })
    const link = button('Link wallet')
    const signRemoval = button('Sign removal')
    await layout()
    assert.equal(await button('Disconnect').count(), 0)

    // Changing their mind puts the ordinary form back.
    await replace('A').click()
    await link.waitFor()
    await button('Cancel').click()
    await add.waitFor()
    await replace('A').click()
    await layout()

    // The wallet app is still on A, so there is no new wallet to sign for.
    await link.click()
    await toast(`${short('A')} is already linked. Switch your wallet to another account first.`)
    await idle()
    assert.equal(engine.requests.length, 0)

    // Declining B's signature leaves A alone.
    wallet.provider = 'B'
    wallet.decline = 'sign'
    await link.click()
    await toast('Signature cancelled. Nothing was changed.')
    assert.equal(await links(), 'A')
    assert.equal(sent('/wallets/connect').length, 0)

    // B is linked before A can go.
    await link.click()
    await signRemoval.waitFor()
    assert.equal(await links(), 'AB')
    await layout()

    // The wallet app is still on B, and only A can sign A's removal.
    const challenges = sent('/wallets/challenge').length
    await signRemoval.click()
    await toast(`Switch your wallet to ${short('A')} to sign this change.`)
    await idle()
    assert.equal(sent('/wallets/challenge').length, challenges)

    // Declining it keeps both.
    wallet.provider = 'A'
    wallet.decline = 'sign'
    await signRemoval.click()
    await until(() => wallet.prompts === 3, 'the declined removal prompt')
    assert.equal(await links(), 'AB')
    assert.equal(sent('/wallets/disconnect').length, 0)

    // Signing it leaves B, now itself the only wallet, and A in the history.
    await signRemoval.click()
    await activeRow('A').waitFor({ state: 'detached' })
    assert.equal(await links(), 'B')
    assert.deepEqual(sent('/wallets/disconnect').map(r => r.body.wallet_id), ['wallet-0'])
    assert.equal(await card.locator('.settings-wallet-replace').count(), 0)
    await card.getByText('Previously connected (1)').click()
    await card.locator('.is-history').getByTitle(address('A'), { exact: true }).waitFor()
    await layout()

    // A member can also keep both. Nothing more is removed.
    await replace('B').click()
    wallet.provider = 'C'
    await link.click()
    await button('Keep both').click()
    await add.waitFor()
    assert.equal(await links(), 'BC')
    assert.equal(sent('/wallets/disconnect').length, 1)

    // C was then removed in another tab. The engine won't let B go, so nothing
    // is signed, and the card catches up and offers to replace B instead.
    engine.wallets.find(w => w.address === address('C')).status = 'disconnected'
    wallet.provider = 'B'
    const prompts = wallet.prompts
    await remove('B')
    await toast(lastWallet)
    await replace('B').waitFor()
    assert.equal(await links(), 'B')
    assert.equal(wallet.prompts, prompts)
    assert.equal(sent('/wallets/disconnect').length, 1)
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)
    await finish()
}

// W8-01 and W9-04: every link is listed, whatever the wallet app is on.
// Switching its account or signing out of it removes none of them.
async function manyWallets(browser, width) {
    const { page, wallet, engine, card, add, activeRow, toast, links, layout, finish } =
        await openSettings(browser, width, 'ABCDEFG')
    // The longest label a member can give, with no space to break at.
    engine.wallets[1].label = 'W'.repeat(50)
    // Signed out of the app, then back in it on B. A stays linked, and B can't act for it.
    for (const [provider, answer] of [
        [null, 'Wallet selection cancelled. Nothing was changed.'],
        ['B', `Switch your wallet to ${short('A')} to sign this change.`],
    ]) {
        wallet.provider = provider
        await page.reload({ waitUntil: 'domcontentloaded' })
        await activeRow('G').scrollIntoViewIfNeeded()
        await card.getByText('7 connected', { exact: true }).waitFor()
        assert.equal(await links(), 'ABCDEFG')
        await activeRow('A').getByRole('button', { name: 'Make public' }).click()
        await toast(answer)
        assert.equal(await links(), 'ABCDEFG')
    }
    assert.equal(engine.requests.length, 0)
    // No number of wallets takes the form for the next one away.
    assert.equal(await add.isEnabled(), true)
    await activeRow('A').getByRole('button', { name: 'Disconnect' }).click()
    await layout()
    await finish()
}

// Task 5: the public page of a credit identity. It opens signed out, shows the
// verification and its renewals, lists only the wallets the member made public,
// each with its own loan status, and follows a change of mind.
async function publicIdentity(browser, width) {
    const { page, engine, activeRow, toast, idle, finish } = await openSettings(browser, width, 'ABC')
    // C was public once, and has since been removed.
    Object.assign(engine.wallets[2], { status: 'disconnected', public: true })

    // Settings links to the page, inside its card.
    const card = page.locator('.settings-card-identity')
    const link = card.getByRole('link', { name: 'View the public page for this credit identity' })
    const target = await link.getAttribute('href')
    assert.equal(target, '/identity/' + memberHash)
    await page.evaluate(() => document.fonts.ready)
    assert.deepEqual(await card.evaluate(el => {
        const edge = el.getBoundingClientRect()
        return [...el.querySelectorAll('.settings-identity-links a')].filter(a => {
            const box = a.getBoundingClientRect()
            return box.right > edge.right || box.bottom > edge.bottom || a.scrollWidth > a.clientWidth
        }).map(a => a.textContent)
    }), [])
    await activeRow('A').getByRole('button', { name: 'Make public' }).click()
    await toast('Listed publicly')
    await idle()

    const open = async reference => {
        await page.goto(origin + '/identity/' + reference, { waitUntil: 'domcontentloaded' })
        await page.getByRole('heading', { name: 'Credit identity', exact: true }).waitFor()
    }
    const rows = page.locator('a.records-wallet-link')
    const cardOf = title => page.locator('.lending-card', { has: page.getByRole('heading', { name: title, exact: true }) })
    const reference = cardOf('Member reference')
    const fits = async () => assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0)

    // A visitor with no account sees A in full, linked to Testnet, and neither
    // the private B nor the removed C.
    engine.signedOut = true
    await open(memberHash)
    await rows.first().waitFor()
    assert.equal(new URL(page.url()).pathname, target)
    assert.deepEqual(await rows.evaluateAll(all => all.map(a => [a.innerText.trim(), a.href])),
        [[address('A'), 'https://stellar.expert/explorer/testnet/account/' + address('A')]])
    await page.getByText(memberHash, { exact: true }).waitFor()
    assert.equal(await page.getByRole('link', { name: 'Identity contract on Stellar Testnet' }).getAttribute('href'),
        'https://stellar.expert/explorer/testnet/contract/' + registryContract)
    const text = await page.locator('main').innerText()
    for (const hidden of [address('B'), address('C'), 'fixture', 'test@example.invalid']) assert.ok(!text.includes(hidden))
    assert.equal(await page.locator('meta[name=robots]').getAttribute('content'), 'noindex, nofollow')
    await fits()

    // The verification, with the transaction behind it and behind each renewal.
    const pill = reference.locator('.lending-card-head .lending-loan-status')
    const facts = () => reference.locator('.records-facts > div').evaluateAll(all =>
        all.map(fact => [fact.children[0].textContent, fact.children[1].textContent]))
    const when = secs => page.evaluate(s => {
        const date = new Date(s * 1000)
        return date.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' }) + ' · '
            + date.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })
    }, secs)
    assert.equal(await pill.textContent(), 'Verified')
    assert.deepEqual(await facts(), [['Valid until', await when(1900000000)], ['Renewals', '1']])
    assert.deepEqual(await reference.locator('.records-timeline li').evaluateAll(all =>
        all.map(step => [step.querySelector('b').textContent, step.children[1].textContent, step.querySelector('a').href])), [
        ['Verified', await when(1800000000), 'https://stellar.expert/explorer/testnet/tx/' + 'b'.repeat(64)],
        ['Renewed', await when(1840000000), 'https://stellar.expert/explorer/testnet/tx/' + 'c'.repeat(64)],
    ])

    // Each wallet has its own loans, linked to their public records, with a link
    // for each time their XLM moved. A paid one is still waiting for its return.
    // B was listed under an earlier wording, C's engine sends counts alone and
    // E's no loan ID, and the verification has expired.
    Object.assign(engine.wallets[1], { public: true })
    Object.assign(engine.wallets[2], { status: 'active' })
    engine.wallets.push({ ...engine.wallets[2], id: 'wallet-3', address: address('D') })
    const loanId = digit => digit.repeat(8) + '-aaaa-4aaa-8aaa-' + digit.repeat(12)
    const moved = (status, lock, back, seized) => ({ ...(lock && { loan_id: loanId(lock) }), status, lock_tx_hash: lock && lock.repeat(64),
        return_tx_hash: back ? back.repeat(64) : null, seizure_tx_hash: seized ? seized.repeat(64) : null })
    Object.assign(engine.loans, {
        [address('A')]: { unpaid: 1, paid: 3, xlm: [
            moved('paid', '1', '2'), moved('paid', '3', null, '4'), moved('paid', '5'), moved('unpaid', '6')] },
        [address('B')]: null,
        [address('C')]: { unpaid: 0, paid: 1 },
        [address('D')]: { unpaid: 0, paid: 0, xlm: [] },
        [address('E')]: { unpaid: 1, paid: 0, xlm: [moved('unpaid', null)] },
    })
    engine.wallets.push({ ...engine.wallets[2], id: 'wallet-4', address: address('E') })
    Object.assign(engine.verification, { status: 'expired' })
    await open(memberHash)
    await rows.first().waitFor()
    assert.deepEqual(await page.locator('.records-wallet').evaluateAll(all => all.map(row =>
        [row.querySelector('a').textContent, [...row.querySelector('.records-wallet-loans').children].map(part => part.textContent)])), [
        [address('A'), ['1 unpaid loan', '3 paid loans']],
        [address('B'), ['Loan status not shared']],
        [address('C'), ['1 paid loan']],
        [address('D'), ['No loans from this wallet']],
        [address('E'), ['1 unpaid loan']],
    ])
    const onStellar = digit => 'https://stellar.expert/explorer/testnet/tx/' + digit.repeat(64)
    const record = digit => origin + '/records/' + loanId(digit)
    assert.deepEqual(await page.locator('.records-wallet').evaluateAll(all => all.map(row =>
        [...row.querySelectorAll('.records-wallet-xlm li')].map(loan =>
            [...loan.children].map(part => part.href ? [part.textContent, part.href] : part.textContent)))), [
        [
            [['Paid loan #11111111', record('1')], ['XLM locked', onStellar('1')], ['XLM returned', onStellar('2')]],
            [['Paid loan #33333333', record('3')], ['XLM locked', onStellar('3')], ['XLM seized', onStellar('4')]],
            [['Paid loan #55555555', record('5')], ['XLM locked', onStellar('5')]],
            [['Unpaid loan #66666666', record('6')], ['XLM locked', onStellar('6')]],
        ],
        [], [], [],
        [['Unpaid loan', 'No Stellar transaction recorded']],
    ])
    // Read aloud, each link says which transaction it opens, and it opens apart.
    const returned = page.getByRole('link', { name: 'XLM returned, transaction 22222…2222', exact: true })
    assert.deepEqual([await returned.getAttribute('target'), await returned.getAttribute('rel')], ['_blank', 'noreferrer noopener'])
    assert.equal(await pill.textContent(), 'Expired')
    assert.deepEqual((await facts())[0], ['Expired', await when(1900000000)])
    await fits()

    // The loan's own page asks for that loan.
    const asksForLoan = page.waitForRequest(req => new URL(req.url()).pathname.endsWith('/public/loans/' + loanId('1')))
    await page.getByRole('link', { name: 'Paid loan #11111111', exact: true }).click()
    await asksForLoan
    assert.equal(page.url(), record('1'))

    // Made private again, the addresses are gone the next time the page is
    // opened. The verification stays: the contract shows it to anyone too.
    for (const wallet of engine.wallets) wallet.public = false
    const empty = 'No public wallets are listed for this reference. Members can keep their wallets private.'
    const unconfirmed = reference.getByText('There’s no confirmed verification for this reference.', { exact: true })
    for (const [hash, confirmed] of [[memberHash, 1], ['d'.repeat(64), 0]]) {
        await open(hash)
        await page.getByText(empty, { exact: true }).waitFor()
        assert.equal(await rows.count(), 0)
        assert.deepEqual([await pill.count(), await unconfirmed.count()], [confirmed, 1 - confirmed])
    }
    await fits()

    // A broken link is explained without asking the engine about it.
    const asked = engine.lookups.length
    for (const broken of [memberHash.slice(1), memberHash.toUpperCase(), 'z'.repeat(64)]) {
        await open(broken)
        await page.getByText('That isn’t a valid member reference. Check that you have the whole link.', { exact: true }).waitFor()
    }
    assert.equal(engine.lookups.length, asked)

    // A failed lookup says so, rather than "no public wallets".
    engine.lookupDown = true
    await open(memberHash)
    await page.getByText('Couldn’t load the public wallets. Please try again later.', { exact: true }).waitFor()
    await page.getByText('Couldn’t load the verification status. Please try again later.', { exact: true }).waitFor()
    assert.equal(await page.getByText(empty, { exact: true }).count() + await unconfirmed.count(), 0)
    await finish()
}

;(async () => {
    const browser = await chromium.launch({ headless: true, args: ['--disable-background-networking'] })
    try {
        // Phone, tablet and desktop: the card has a different width in each.
        for (const width of [390, 820, 1440]) {
            // Each has its own page, wallet and engine, so they can run together.
            await Promise.all([signedChanges, replaceOnlyWallet, manyWallets, publicIdentity].map(check => check(browser, width)))
            console.log('Passed signed, replaced and many Settings wallets, and the public page, at', width, 'px')
        }
    } finally {
        await browser.close()
    }
})().catch(err => { console.error(err); process.exitCode = 1 })
