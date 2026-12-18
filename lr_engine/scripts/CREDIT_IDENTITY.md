# Deliverable 1 · Credit Identity Registry

The [automated KYC engine](../lr_kyc_engine/README.md) makes a private verification decision. A separate worker connects PostgreSQL to the [Soroban registry](../../lr_contracts/credit_identity_registry/README.md) on Stellar Testnet.

## Enrollment

1. The API binds each scan to a signed-in account, session and one-time attempt. It authenticates the scan receipt, checks the document and ordered captures, verifies the face match and requires trusted evidence. Local checks never enqueue a transaction.
2. The API issues a short-lived wallet message naming the Testnet registry and attempt. The wallet signs it. `POST /kyc/submit` accepts only `attempt`, `wallet_address` and `wallet_signature`. Cancellation before submission leaves the challenge usable until expiry.
3. After verifying the signature, the API reserves the address and member reference in the same transaction as the authenticated private receipt and registry job. HTTP 202 means confirmation is pending. The account has no new privileges. Manual review routes operate only on legacy cases.
4. The worker verifies the receipt, Testnet passphrase, pinned contract and service address. It uses the Stellar JavaScript SDK to [simulate the invocation](https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/simulateTransaction), check the exact authorized call and sign. It writes the envelope and transaction hash to PostgreSQL **before** [sending](https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/sendTransaction). Retries [look up the hash](https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getTransaction) first and reuse the exact signed bytes.
5. Confirmation requires a successful RPC transaction with the matching envelope, a ledger number, and the expected revision and dates from `get_identity` at or after that ledger. One transaction confirms the job, activates the first wallet and account, and writes the audit entries. The browser polls `GET /kyc/status` and refreshes the authenticated session. Settings displays the 64-character reference and transaction link.

For renewal the same account must present the same authenticated person and prove an active linked wallet again. Use a fresh attempt. Renewal uses the existing hash and current revision. The previous expiry remains authoritative while a renewal is pending or failed. A first registration with a failed job can retry using the same account and reserved wallet.

## Configuration and rollout

Use PostgreSQL 17 and the full private checkout. Back up and test the schema on a disposable copy first. Migration 058 changes status constraints, creates the generated member hash, records keyed document indexes and adds the durable job table and `credit_identities` view. The private migrations directory is excluded from Git. Include this file in the private database release. The migration sends no data to Stellar.

```sh
cd lr_engine
psql -X -v ON_ERROR_STOP=1 -f src/migrations/058_credit_identity.sql
```

Run this against the intended database with libpq connection settings after migrations 001 through 057. Configure the API and worker for that same database. Keep the signer in a separate process environment and use a dedicated funded Testnet account as the registry admin. The regular web service needs no Stellar secret.

| Setting | Where | Meaning |
| --- | --- | --- |
| `DATABASE_URL`, `KYC_HASH_SECRET` | Both | Same PostgreSQL and existing private HMAC secret. Preserve that secret across releases. |
| `STELLAR_NETWORK=testnet` | Both | Only Testnet issuance is supported. |
| `CREDIT_IDENTITY_CONTRACT_ID` | Both | Deployed Testnet C-address from the contract deployment guide. |
| `KYC_VERIFICATION_TTL_SECONDS` | API | Positive verification lifetime. Choose it explicitly. Document expiry can shorten it. |
| Existing KYC models, encryption key and face threshold | API | See the automated KYC guide. Use either trusted signed evidence or an authenticated verifier service for enrollment. |
| `CREDIT_IDENTITY_SIGNER_SECRET` | Worker only | Secret seed for the dedicated service account. Inject it through the worker secret manager. Keep it out of the web environment, browser build and repository. |
| `SOROBAN_RPC_URL` | Worker | HTTPS Stellar RPC endpoint. Defaults to the Stellar Testnet RPC. |

Run the worker from `lr_engine` with Node 26 and the locked Stellar JavaScript SDK installed via `npm ci` in the adjacent `lr_frontend` directory. Package the worker scripts and SDK together on a read-only filesystem. The web container alone does not supply Node. Use separate launch environments for the two commands.

```sh
cargo run --locked --bin lr_engine -- kyc-check
cargo run --locked --bin lr_engine -- identity-worker
```

Start the API with `cargo run --locked --bin lr_engine`. The startup check validates local settings. Confirmation still depends on the running worker, matching registry admin, available RPC and funded account. Use one worker per dedicated signing account. The submission window is at most five minutes and ends no later than the wallet challenge deadline. Monitor pending jobs, retries, fee balance and storage TTL. The worker refuses fees above one Testnet XLM per transaction.

A prepared job with uncertain history remains pending. Check its exact hash against a trusted node with history covering the submission window. Recover service access or history before retrying. Never clear a prepared job or issue a new reference to resolve a timeout.

## Data and eligibility

- The private 32-byte random reference produces the public `SHA256("PrimeLendRow/member/v1" || reference)`. The independent session digest uses `PrimeLendRow/session/v1` and the raw 16-byte attempt UUID.
- The private document HMAC joins the ASCII label `PrimeLendRow/document/v1`, issuer code, type and normalized number with one zero byte between fields. Codes are `PHL-DFA / PASSPORT`, `PHL-PSA / PHILID` and `PHL-LTO / DRIVERS_LICENSE`. The number uses uppercase ASCII letters and digits only. Paper, physical and digital PhilID share a namespace. The engine also checks legacy number-only indexes and the trusted subject.
- The private receipt binds the account, wallet, attempt, decision flags, verifier mode, document type, policy version, configured threshold, registry, digests, revision and dates. Verification stores no exact match score, photograph, name, birth date or ID number. Only the public invocation arguments enter the SDK. Keep request bodies, private receipts, indexes and credentials out of logs and evidence.
- New borrowing and funding check the latest confirmed database record against the pinned registry and expiry. Existing debt and repayment access survive expiry. An installation without a registry retains its previous manual lending path for legacy approvals. Enabling the registry blocks new borrowing on unmigrated approvals. Legacy manual cases lack a trusted subject and need a separate migration. Prior automated cases can register the existing reference with fresh evidence.
- Public wallet-to-member mappings and loan-contract migration belong to Deliverables 2 and 3. This change reserves and confirms the first wallet in PostgreSQL. It does not publish wallet links or convert 16-byte loan borrower IDs.

## Verification and release evidence

Run `bash lr_engine/scripts/check_integration.sh` from the repository root and the [compiled contract tests](../../lr_contracts/credit_identity_registry/README.md#build-and-test). The integration suite uses synthetic evidence and real SDK transaction encoding against simulated RPC. To check the browser with Playwright, follow the [test build instructions](INTEGRATION.md#full-integration) and run `node tests/creditIdentity.cjs "$work/ui"` from `lr_frontend`.

Before claiming live acceptance, use a consented sample with trusted verification. Record the deployed contract ID, issuance and renewal hashes, public member hash, two revisions, verifier mode, ID type, configured threshold, boundary results and redacted failure cases. Inspect browser storage, database, object storage, application and infrastructure logs after success, failure and abandonment. The offline tests cover selected browser and PostgreSQL paths. Live issuer accuracy, external retention, backups, RPC availability and deployed credentials need independent verification.
