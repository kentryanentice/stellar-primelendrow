// A wallet extension simulated inside the page, shared by the browser tests.
// The keys are fixed test seeds, never real wallets, and nothing reaches a
// network.
const crypto = require('node:crypto')
const { Keypair } = require('@stellar/stellar-sdk')

const keys = Object.fromEntries([...'ABCDEFG'].map((name, i) => [name, Keypair.fromRawEd25519Seed(Buffer.alloc(32, 41 + i))]))
const address = name => keys[name].publicKey()
// As the app shortens it on screen.
const short = name => address(name).slice(0, 20) + '…'
// SEP-0053, as the engine verifies it.
const digest = message => crypto.createHash('sha256').update('Stellar Signed Message:\n' + message).digest()
const signedBy = (account, message, signature) =>
    Keypair.fromPublicKey(account).verify(digest(message), Buffer.from(signature, 'base64'))

// Call before the first navigation. The extension is on the account named by
// `provider`, or signed out when that is null. `decline` turns down the next
// access or signing prompt, the way a member closing it would. `prompts` counts
// the message signatures asked for, and `transactions` keeps every transaction
// put to the extension with the account asked to sign it.
async function simulateWallet(page) {
    const wallet = { provider: 'A', decline: null, prompts: 0, transactions: [] }
    await page.exposeFunction('simWallet', ({ type, blob, transactionXdr, accountToSign }) => {
        const key = keys[wallet.provider]
        const rejected = { apiError: { code: -4, message: 'The user rejected this request.' } }
        if (type === 'REQUEST_ALLOWED_STATUS') return { isAllowed: Boolean(key) }
        if (type === 'REQUEST_CONNECTION_STATUS') return { isConnected: Boolean(key) }
        if (type === 'REQUEST_NETWORK_DETAILS') {
            return { networkDetails: { network: 'TESTNET', networkName: 'Testnet',
                networkUrl: 'https://horizon.invalid', networkPassphrase: 'Test SDF Network ; September 2015' } }
        }
        if (!key) return rejected
        const wrongAccount = { apiError: { code: -1, message: 'Wrong account' } }
        if (type === 'REQUEST_ACCESS' || type === 'REQUEST_PUBLIC_KEY') {
            if (wallet.decline === 'access') { wallet.decline = null; return rejected }
            return { publicKey: key.publicKey() }
        }
        if (type === 'SUBMIT_BLOB') {
            wallet.prompts++
            if (wallet.decline === 'sign') { wallet.decline = null; return rejected }
            if (accountToSign && accountToSign !== key.publicKey()) return wrongAccount
            return { signedBlob: key.sign(digest(blob)).toString('base64'), signerAddress: key.publicKey() }
        }
        if (type === 'SUBMIT_TRANSACTION') {
            wallet.transactions.push({ xdr: transactionXdr, account: accountToSign })
            // No check needs a signed transaction, only who was asked for one.
            return accountToSign === key.publicKey() ? rejected : wrongAccount
        }
        return {}
    })
    await page.addInitScript(() => {
        window.freighter = true
        window.addEventListener('message', async event => {
            const data = event.data
            if (event.source !== window || data?.source !== 'FREIGHTER_EXTERNAL_MSG_REQUEST') return
            const reply = await window.simWallet({ type: data.type, blob: data.blob,
                transactionXdr: data.transactionXdr, accountToSign: data.accountToSign })
            window.postMessage({ source: 'FREIGHTER_EXTERNAL_MSG_RESPONSE', messagedId: data.messageId, ...reply }, window.location.origin)
        })
    })
    return wallet
}

module.exports = { address, short, signedBy, simulateWallet }
