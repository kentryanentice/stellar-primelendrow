// Synthetic RPC for tests only. Uses no network, application credentials or real accounts.
import { readFileSync } from 'node:fs'
import { pathToFileURL } from 'node:url'
import { createRequire } from 'node:module'
import { processJob } from './identity_registry.mjs'
const sdk = createRequire(new URL('../../lr_frontend/package.json', import.meta.url))('@stellar/stellar-sdk')
export function mock(key, v) {
    return {
        sent: [],
        getNetwork: async () => ({ passphrase: sdk.Networks.TESTNET }),
        getAccount: async () => new sdk.Account(key.publicKey(), '42'),
        async simulateTransaction(tx) {
            const name = tx.operations[0].func.invokeContract().functionName().toString()
            const retval = name === 'get_admin' ? sdk.Address.fromString(key.publicKey()).toScVal()
                : sdk.nativeToScVal({ expires_at: BigInt(v.expires_at), revision: v.expected_revision + 1, verified_at: BigInt(v.verified_at) },
                    { type: { expires_at: ['symbol','u64'], revision: ['symbol','u32'], verified_at: ['symbol','u64'] } })
            return { _parsed: true, result: { retval }, latestLedger: 97, transactionData: new sdk.SorobanDataBuilder() }
        },
        async prepareTransaction(tx) {
            const fn = tx.operations[0].func.invokeContract()
            const entry = new sdk.xdr.SorobanAuthorizationEntry({
                credentials: sdk.xdr.SorobanCredentials.sorobanCredentialsSourceAccount(),
                rootInvocation: new sdk.xdr.SorobanAuthorizedInvocation({
                    function: sdk.xdr.SorobanAuthorizedFunction.sorobanAuthorizedFunctionTypeContractFn(fn),
                    subInvocations: [],
                }),
            })
            return sdk.rpc.assembleTransaction(tx, {
                _parsed: true, minResourceFee: '500',
                transactionData: new sdk.SorobanDataBuilder(), result: { auth: [entry] },
            }).build()
        },
        getTransaction: async () => ({ status: 'NOT_FOUND', latestLedgerCloseTime: v.verified_at }),
        async sendTransaction(tx) {
            this.sent.push(tx.toXDR())
            return { hash: tx.hash().toString('hex'), status: 'PENDING' }
        },
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const job = JSON.parse(readFileSync(0, 'utf8'))
    const key = sdk.Keypair.fromRawEd25519Seed(Buffer.alloc(32, 89))
    const v = job.invocation
    const rpc = mock(key, v)
    if (job.envelope) rpc.getTransaction = async () => ({
        status: 'SUCCESS', ledger: 96, txHash: job.tx_hash, createdAt: v.verified_at,
        envelopeXdr: sdk.xdr.TransactionEnvelope.fromXDR(job.envelope, 'base64'),
    })
    process.stdout.write(JSON.stringify(await processJob(job, rpc, key, v.contract, v.verified_at)))
}
