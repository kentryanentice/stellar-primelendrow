// A wallet extension simulated inside the page, shared by the browser tests.
// The keys are fixed test seeds, never real wallets, and nothing reaches a
// network.
const crypto = require('node:crypto')
const { Keypair, Networks, TransactionBuilder } = require('@stellar/stellar-sdk')

const keys = Object.fromEntries([...'ABCDEFG'].map((name, i) => [name, Keypair.fromRawEd25519Seed(Buffer.alloc(32, 41 + i))]))
const address = name => keys[name].publicKey()
// As the app shortens it on screen.
const short = name => address(name).slice(0, 20) + '…'
// SEP-0053, as the engine verifies it.
const digest = message => crypto.createHash('sha256').update('Stellar Signed Message:\n' + message).digest()
const signedBy = (account, message, signature) =>
    Keypair.fromPublicKey(account).verify(digest(message), Buffer.from(signature, 'base64'))

// Call before the first navigation. The extension is on the account named by
// `provider`, or signed out when that is null, and on `network`. Until the site
// is `allowed`, only an access prompt gives out the address. `decline` turns
// down the next access or signing prompt, the way a member closing it would.
// `asked` counts access prompts and `prompts` the message signatures asked for.
// `transactions` keeps every transaction put to the extension with the account
// asked to sign it, and they are turned down unless `signs` is set.
async function simulateWallet(page) {
    const wallet = { provider: 'A', allowed: true, network: Networks.TESTNET,
        decline: null, asked: 0, prompts: 0, transactions: [], signs: false }
    await page.exposeFunction('simWallet', ({ type, blob, transactionXdr, accountToSign }) => {
        const key = keys[wallet.provider]
        const rejected = { apiError: { code: -4, message: 'The user rejected this request.' } }
        if (type === 'REQUEST_ALLOWED_STATUS') return { isAllowed: Boolean(key) && wallet.allowed }
        if (type === 'REQUEST_CONNECTION_STATUS') return { isConnected: Boolean(key) }
        if (type === 'REQUEST_NETWORK_DETAILS') return { networkDetails: { networkPassphrase: wallet.network } }
        if (type === 'REQUEST_PUBLIC_KEY') return { publicKey: key && wallet.allowed ? key.publicKey() : '' }
        if (!key) return rejected
        const wrongAccount = { apiError: { code: -1, message: 'Wrong account' } }
        if (type === 'REQUEST_ACCESS') {
            wallet.asked++
            if (wallet.decline === 'access') { wallet.decline = null; return rejected }
            wallet.allowed = true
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
            if (accountToSign !== key.publicKey()) return wrongAccount
            if (!wallet.signs) return rejected
            const transaction = TransactionBuilder.fromXDR(transactionXdr, wallet.network)
            transaction.sign(key)
            return { signedTransaction: transaction.toXDR(), signerAddress: key.publicKey() }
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
