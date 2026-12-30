// Synthetic RPC for tests only. Uses no network, application credentials or real accounts.
import { readFileSync } from 'node:fs'
import { pathToFileURL } from 'node:url'
import * as sdk from '@stellar/stellar-sdk'
import { mock as identityMock } from './identity_registry.fixture.mjs'
import { outcome, processJob, struct } from './loan_registry.mjs'

// A node at ledger 97, closed at `at`, whose contract is run by `key`. `loan`
// is what `get_loan` returns, and `refusal` what the contract says to anything
// it is asked to write.
export function mock(key, at, { loan, refusal } = {}) {
    const rpc = identityMock(key, {})
    return {
        ...rpc,
        loan, refusal, ledger: 97, asked: [],
        async simulateTransaction(tx) {
            const name = tx.operations[0].func.invokeContract().functionName().toString()
            this.asked.push(name)
            const reply = retval => ({ _parsed: true, latestLedger: this.ledger, minResourceFee: '500',
                transactionData: new sdk.SorobanDataBuilder(), result: { retval, auth: [] } })
            if (name === 'get_config') return reply(struct({ admin: sdk.Address.fromString(key.publicKey()).toScVal() }))
            if (name === 'get_loan') return reply(this.loan ?? sdk.xdr.ScVal.scvVoid())
            if (this.refusal) return { _parsed: true, latestLedger: this.ledger, error: this.refusal }
            const { result } = reply(sdk.xdr.ScVal.scvVoid())
            const root = new sdk.xdr.SorobanAuthorizedInvocation({
                function: sdk.xdr.SorobanAuthorizedFunction.sorobanAuthorizedFunctionTypeContractFn(
                    tx.operations[0].func.invokeContract()),
                subInvocations: [],
            })
            return { ...reply(result.retval), result: { ...result, auth: [new sdk.xdr.SorobanAuthorizationEntry({
                credentials: sdk.xdr.SorobanCredentials.sorobanCredentialsSourceAccount(), rootInvocation: root,
            })] } }
        },
        getTransaction: async () => ({ status: 'NOT_FOUND', latestLedger: 97, latestLedgerCloseTime: at }),
    }
}

// One step for the PostgreSQL tests: sign what is new, confirm what was signed.
// An argument is the contract error to answer a new update with.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const job = JSON.parse(readFileSync(0, 'utf8'))
    const key = sdk.Keypair.fromRawEd25519Seed(Buffer.alloc(32, 90))
    const at = job.valid_until - 300
    const rpc = mock(key, Math.max(at, job.created_at), {
        loan: struct(outcome(job.call)),
        refusal: process.argv[2] && `HostError: Error(Contract, #${process.argv[2]})`,
    })
    if (job.envelope) rpc.getTransaction = async () => ({
        status: 'SUCCESS', ledger: 96, txHash: job.tx_hash, createdAt: at,
        envelopeXdr: sdk.xdr.TransactionEnvelope.fromXDR(job.envelope, 'base64'),
    })
    process.stdout.write(JSON.stringify(await processJob(job, rpc, key, job.call.contract, at)))
}
