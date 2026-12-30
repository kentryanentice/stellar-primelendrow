# Deliverable 1 · Credit Identity Registry

The [automated KYC engine](../lr_kyc_engine/README.md) makes a private verification decision. A separate worker connects PostgreSQL to the [Soroban registry](../../lr_contracts/credit_identity_registry/README.md) on Stellar Testnet.

## Enrollment

1. The API binds each scan to a signed-in account, session and one-time attempt. It authenticates the scan receipt, checks the document and ordered captures, verifies the face match and applies the server’s evidence policy. Default local checks never enqueue a transaction.
2. The API issues a short-lived wallet message naming the Testnet registry and attempt. The wallet signs it. `POST /kyc/submit` accepts only `attempt`, `wallet_address` and `wallet_signature`. Cancellation before submission leaves the challenge usable until expiry.
3. After verifying the signature, the API reserves the address and member reference in the same transaction as the authenticated private receipt and registry job. HTTP 202 means confirmation is pending. The account has no new privileges. Manual review routes operate only on legacy cases.
4. The worker verifies the receipt, Testnet passphrase, pinned contract and service address. It uses the Stellar JavaScript SDK to [simulate the invocation](https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/simulateTransaction), check the exact authorized call and sign. It writes the envelope and transaction hash to PostgreSQL **before** [sending](https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/sendTransaction). Retries [look up the hash](https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getTransaction) first and reuse the exact signed bytes.
5. Confirmation requires a successful RPC transaction with the matching envelope, a ledger number, and the expected revision and dates from `get_identity` at or after that ledger. One transaction confirms the job, activates the first wallet and account, and writes the audit entries. The browser polls `GET /kyc/status` and refreshes the authenticated session. **View credit identity** opens Settings with the member hash, revision, expiry, confirmation transaction and registry contract links.

For renewal the same account must present the same authenticated subject (the same document in the isolated demo) and prove an active linked wallet again. Use a fresh attempt. Renewal uses the existing hash and current revision. The previous expiry remains authoritative while a renewal is pending or failed. A first registration with a failed job can retry using the same account and reserved wallet.

## Self-hosted Testnet demo

This opt-in lets PrimeLendRow’s Rust checks authorize a Testnet registration without an external verifier or manual approval. It does not establish issuer authenticity, camera provenance or uniqueness across different documents. A changed ID needs separate handling. Use a dedicated Testnet registry, new private secrets, sandbox payments and consenting testers only. Never reuse this database, administrator key or registry for real lending.

1. [Deploy the registry](../../lr_contracts/credit_identity_registry/README.md#deploy-to-testnet). Configure the API and worker as below with the same contract ID, database and KYC hash secret. Set `STELLAR_NETWORK=testnet` and `KYC_TESTNET_ENROLLMENT=true` explicitly on **both**. Leave `KYC_ATTESTATION_PUBLIC_KEY`, `KYC_VERIFIER_URL` and `KYC_VERIFIER_TOKEN` unset, including in any loaded `.env` files. Use `VITE_STELLAR_NETWORK=testnet` on the frontend.
2. Keep the configured face threshold. On the API use a short demonstration lifetime, for example `KYC_VERIFICATION_TTL_SECONDS=600`. This sets the verification expiry ten minutes from the successful check. A wallet challenge lasts at most five minutes. Supply the signer secret only to the worker.
3. Apply private migrations 001 through 057 on your Testnet database. Existing test accounts and wallets can stay. Use the current 058 with the deployed registry ID as described below, even if the original 058 already ran. Stop the API and worker before switching. The opt-in refuses a different registry or prior automated enrollments. Never use it on a production database.

### Local Testnet configuration

Add these lines to `lr_engine/.env` after deployment. Replace the placeholder with the **new** registry address. Keep `COLLATERAL_CONTRACT_ID`, `DATABASE_URL`, `KYC_ENC_KEY`, `KYC_HASH_SECRET`, `KYC_MODEL_DIR` and `KYC_FACE_THRESHOLD` as configured for your Testnet setup. Use sandbox payment credentials or disable payment rails.

```dotenv
STELLAR_NETWORK=testnet
CREDIT_IDENTITY_CONTRACT_ID=<C-address printed by stellar contract deploy>
KYC_TESTNET_ENROLLMENT=true
KYC_VERIFICATION_TTL_SECONDS=600
SOROBAN_RPC_URL=https://soroban-testnet.stellar.org
```

In `lr_frontend/.env` use `VITE_STELLAR_NETWORK=testnet`. The frontend needs no registry secret.

**Database setup**. Use one of these methods. Deployment itself has no PostgreSQL dependency.

- In a SQL editor on the Testnet database, open the updated `src/migrations/058_credit_identity.sql`. Immediately after the first `BEGIN;` in the editor, insert `SET LOCAL primelendrow.testnet_registry = '<new registry C-address>';` and run the full transaction. This setting lasts for the transaction only.
- With libpq pointed at that database, run the commands below from `lr_engine`. Set the shell variable to the same C-address first. The CLI does not automatically load `.env`.

```sh
PGOPTIONS="-c primelendrow.testnet_registry=${CREDIT_IDENTITY_CONTRACT_ID:?set the registry ID}" \
  psql -X -v ON_ERROR_STOP=1 -f src/migrations/058_credit_identity.sql
```

Migration 058 skips the base schema if it is already present. Without the setting it runs only the standard setup. With it, the migration pins this Testnet database to the chosen registry and adds redacted reporting. Repeating with the same address is safe. The API and worker check the pin before starting.

**Start the API** from `lr_engine` after installing the models. The worker uses the SDK locked in this directory. Install its dependencies here once with Node 26.

```sh
npm ci --omit=dev --ignore-scripts
cargo build --locked --bin lr_engine
./target/debug/lr_engine kyc-check
./target/debug/lr_engine
```

**Start the worker** in another terminal from `lr_engine`. For this local demo, inject the secret from the dedicated CLI alias only into that process. Keep shell tracing off. Use your secret manager in a hosted worker.

```sh
CREDIT_IDENTITY_SIGNER_SECRET="$(../lr_contracts/target/stellar-cli/bin/stellar keys secret lr-identity)" \
  ./target/debug/lr_engine identity-worker --listen
```

For local development, leave `CREDIT_IDENTITY_JOB` unset to use this worker. To use the hosted signer instead, set it to the Cloud Run job's name and don't start a worker here: the local API then starts that job with the account signed in to `gcloud`. Only do that when the local API uses the same database as the job. The listener drains pending work at startup, then waits for PostgreSQL notifications without polling. Use a direct or session-pooled connection for the listener. With transaction pooling, omit `--listen` and run the command once after submission. It exits when the queue is empty.

Keep the vault key and registry signer seed out of the web service and all `VITE_*` settings. The worker verifies that the signing account matches `get_admin`.

### Cloud Run images

Build from the private `lr_engine` checkout. The two images share a Rust binary and the PostgreSQL CA certificate. The default target is `api`. The build downloads and verifies seven model files. It excludes local samples, evidence, database migrations, credentials and environment files. The worker runs Node 26 with its own locked Stellar SDK and requires no frontend directory.

```sh
docker buildx build --platform linux/amd64 --load --target api -t primelendrow/api:kyc-check .
docker buildx build --platform linux/amd64 --load --target identity-worker -t primelendrow/identity-worker:kyc-check .
bash scripts/check_container_images.sh
```

The checks start disposable PostgreSQL with no external network, load the models with `kyc-check`, verify image separation and check that the job exits cleanly on an empty queue with a throwaway key. Test actual inference on the target architecture before release, especially when emulation reports missing AVX2. They use the private migrations and never contact Stellar.

| Target | Configuration | Process |
| --- | --- | --- |
| `api` | `lr_engine/env.yaml` | HTTP service on `PORT`. Keep `KYC_MODEL_DIR: "./target/kyc-models"`. The API refuses to start with a registry signer secret. |
| `identity-worker` | `lr_engine/worker/env.yaml` | Private Cloud Run Job. Runs `./lr_engine identity-worker` on demand, without a listening port, scheduler or idle poller. |

Keep the two YAML files private and separate. The worker file holds only `STELLAR_NETWORK`, `SOROBAN_RPC_URL`, `CREDIT_IDENTITY_CONTRACT_ID` and `KYC_TESTNET_ENROLLMENT`. Supply `DATABASE_URL` and `KYC_HASH_SECRET` with the same values as the API, plus `CREDIT_IDENTITY_SIGNER_SECRET` for the dedicated `lr-identity` account, via [Cloud Run Job secrets](https://docs.cloud.google.com/run/docs/configuring/jobs/secrets). Only the worker service account needs access to the signing seed. The worker needs neither API payment credentials nor the KYC encryption key. The Testnet registry must match migration 058 before either process starts.

The Dockerfile, Docker ignore rules, CA certificate, YAML files and migrations are private checkout files. Keep them in the private build and deployment workflow. Use the `lr_engine` directory as the Docker context.

### Deploy the on-demand signer

The API image includes KYC. Model loading happens at API startup. Scanning and biometric inference run during verification requests. Only a successful signed submission or renewal, or registry work left waiting for a minute, requests a [Cloud Run Job execution](https://docs.cloud.google.com/run/docs/execute/jobs). The request contains an empty JSON object. The job reads authenticated work from PostgreSQL. It exits when the queue is empty.

Set this in the private API `env.yaml` only. A Cloud Run API instance without a valid job name disables automated enrollment.

```yaml
CREDIT_IDENTITY_JOB: "projects/primelendrow/locations/asia-southeast1/jobs/plr-identity"
```

The example uses the existing `plrengine` service and a dedicated `plr-identity` service account. Create that account once. Provision Secret Manager secrets named `plr-database-url`, `plr-kyc-hash` and `plr-identity-signer` through a secure channel. Adjust the secret names and version numbers to match your project. Give the job account `roles/secretmanager.secretAccessor` on those three secrets only. Check that the API runtime account cannot access the signer seed, change the job, or impersonate the signer. Use a dedicated, least-privileged API runtime account if the current account has broad project permissions.

Run from `lr_engine` after testing both images. Stop any old polling signer before switching. The commands assume the existing registry and database are already pinned and the current Docker credentials can push to the project's registry.

```sh
project=primelendrow
region=asia-southeast1
job=plr-identity
api_account=$(gcloud run services describe plrengine --project "$project" --region "$region" \
  --format='value(spec.template.spec.serviceAccountName)')
job_account="$job@$project.iam.gserviceaccount.com"
worker_image="gcr.io/$project/identity-worker:latest"
api_image="gcr.io/$project/lr_engine:latest"

docker build --platform linux/amd64 --provenance=false --target identity-worker -t "$worker_image" .
docker push "$worker_image"
gcloud run jobs deploy "$job" --project "$project" --region "$region" \
  --image "$worker_image" --service-account "$job_account" \
  --tasks 1 --parallelism 1 --max-retries 3 --task-timeout 10m \
  --env-vars-file worker/env.yaml \
  --set-secrets DATABASE_URL=plr-database-url:1,KYC_HASH_SECRET=plr-kyc-hash:1,CREDIT_IDENTITY_SIGNER_SECRET=plr-identity-signer:1
gcloud run jobs add-iam-policy-binding "$job" --project "$project" --region "$region" \
  --member "serviceAccount:${api_account:?check the API runtime service account}" --role roles/run.invoker

docker build --platform linux/amd64 --provenance=false --target api -t "$api_image" .
docker push "$api_image"
gcloud run deploy plrengine --project "$project" --region "$region" --platform managed \
  --image "$api_image" --allow-unauthenticated --env-vars-file env.yaml
```

The API uses its [service identity](https://docs.cloud.google.com/run/docs/securing/service-identity) to call [jobs.run](https://docs.cloud.google.com/run/docs/reference/rest/v2/projects.locations.jobs/run) without overrides. The invocation permission belongs on this job only. The browser has no job credentials or signing endpoint.

If the launch fails synchronously, the transaction rolls back and the user can retry an unexpired challenge. An early worker waits for the database commit. If an accepted execution later fails, PostgreSQL keeps the work pending and Cloud Run can retry. While the API is serving requests, it also checks the queue every minute. It starts the job again for work left waiting. It closes a registration that nobody signed before its window ended, so that member can verify again. Monitor failed executions and old pending rows. After correcting a failure, wait for that check or run `gcloud run jobs execute plr-identity --project primelendrow --region asia-southeast1 --wait` to process outstanding work. This can sign real Testnet transactions. A prepared transaction always reuses the stored envelope. No new SQL migration is needed beyond 058 for job dispatch.

### Capture Deliverable 1 evidence

Use the local listener or deploy the job above. Use **Verify identity** to scan a supported ID, follow the randomized poses and sign the wallet challenge. Wait for revision 1. Save a report before renewal. Attempt a failed renewal and confirm the first expiry is unchanged. After expiry, repeat the entire flow from **Settings → Renew verification** with the original account, document and wallet. Expect revision 2, a later expiry, the same public member hash and a different transaction hash.

Run the following read-only export from `lr_engine` after each stage. It prints a JSON snapshot to standard output. Save each snapshot in restricted evidence storage outside the checkout.

```sh
psql -X -qAt -f scripts/kyc_testnet_report.sql
```

- Open both confirmation links and check the registry, member hash, successful RPC results and ledgers. The worker already checks these before confirmation. The database export alone cannot demonstrate a live transaction.
- Use a consenting second participant to test a face mismatch. A blank capture only tests face detection. Record a failed **server** movement check separately. A browser timeout or cancelled camera produces no biometric decision. Never weaken a threshold or alter a database decision to obtain a particular outcome.
- Repeat a previously registered document on another account with the holder’s consent. Check rejection of expired and reused sessions. Each rejected fresh attempt should have `attempt_has_registry_job=false`. A replay of a successful submission references its original job. Confirm no second job or extension occurs.
- The report includes the configured threshold, never a similarity score. Document type is available after a successful scan. The report groups repeated reasons per attempt and stage, and records the last confirmed revision and expiry at rejection. Keep only redacted results. Dispose of temporary test resources after review.
- Include the compiled contract tests for eligibility one second before and exactly at expiry. Check storage separately after success, failure and abandonment as described below.

### Capture Deliverable 2 evidence

Migration 059 adds the wallet links. Apply it after 058, then deploy the API and frontend together. Repeating it is safe. Link more wallets to a confirmed member under **Settings → Wallets** and run these read-only exports from `lr_engine`.

```sh
psql -X -qAt -f scripts/wallet_link_report.sql
psql -X -qAt -v member="${member_hash:?set the member hash}" -f scripts/wallet_link_report.sql
```

- The first export counts the linked, public and removed wallets of every confirmed member. The second covers one member and adds their loans, payments and a checksum of their credit history. Copy the member hash from **Settings → Identity verification** or from the first export.
- Export the member before and after switching, removing or linking a wallet, then compare the two files with `diff`. Only `exported_at`, the wallet counts and `linked` under a loan's collateral may differ.
- While a loan backed by XLM is open, Borrow and Pay show the connected wallet beside the wallet that locked the XLM. The card is headed with the first eight characters of the loan ID. Save both pages with each wallet connected. Take payment IDs from the export because the pages do not show them.
- Reviewers can check a member without an account, at `/identity/<member hash>` on the website (**Public page** in **Settings → Identity verification**) or with `GET /public/credit-identities/<member hash>/wallets` on the API. It shows whether the verification is current, its expiry, and the first verification and each renewal with its Stellar transaction. It also lists the wallets the member made public. A hash with no confirmed identity gets an empty answer, whether it is unknown or still pending.
- Each public wallet shows how many paid and unpaid loans it backed with XLM for this member. Unpaid covers active, defaulted and reconciling loans. Paid covers closed and reconciled ones. Loans without XLM belong to no wallet and are not counted. The links and counts are engine records. The registry contract stores only the verification.
- Under those counts, each loan links to its public record, which shows its amount, payments and XLM transactions. A loan is listed and counted only when the identity hash saved on it is this member's. One saved without a hash appears once migration `062` fills it in.
- Beside it are links to the Stellar transaction that locked the loan's XLM, and to the one that returned or seized it once that is confirmed. The signed message says the public loan records show these transactions with the loan's amount and payments. A wallet listed under an earlier message shows its address alone until the member makes it private and public again.
- The exports shorten wallet addresses and leave out names, emails, account IDs, scores and payment references. They still list loans and payments. Keep them in the same restricted storage as the Deliverable 1 snapshots.

## Configuration and rollout

For standard signed or service verification, leave the Testnet enrollment switch unset and use the base migration below. For the self-hosted demo, use the opt-in command above.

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
| `KYC_TESTNET_ENROLLMENT` | Both | Opt in only for the dedicated self-hosted Testnet setup. |
| `CREDIT_IDENTITY_JOB` | Cloud Run API | Full resource name of the private signer job. Leave unset for local PostgreSQL notifications, or set it locally to start the hosted signer through `gcloud`. |
| `KYC_VERIFICATION_TTL_SECONDS` | API | Positive verification lifetime. Choose it explicitly. Document expiry can shorten it. |
| Existing KYC models, encryption key and face threshold | API | See the automated KYC guide. Outside the isolated demo use signed evidence or an authenticated verification service. |
| `CREDIT_IDENTITY_SIGNER_SECRET` | Worker only | Secret seed for the dedicated service account. Inject it through the worker secret manager. Keep it out of the web environment, browser build and repository. |
| `SOROBAN_RPC_URL` | Worker | HTTPS Stellar RPC endpoint. Defaults to the Stellar Testnet RPC. |

Run the worker from `lr_engine` with Node 26 and `npm ci --omit=dev --ignore-scripts` in that directory, or use the `identity-worker` image above. Use separate launch environments for the two commands.

```sh
cargo run --locked --bin lr_engine -- kyc-check
cargo run --locked --bin lr_engine -- identity-worker
```

Start the API with `cargo run --locked --bin lr_engine`. The startup check validates local settings. Confirmation still depends on successful job execution, matching registry admin, available RPC and funded account. Use a dedicated signing account per registry. Overlapping executions serialize claims for that registry. The submission window is five minutes from the accepted wallet signature and ends no later than the verification. Monitor pending jobs, retries, fee balance and storage TTL. The worker refuses fees above one Testnet XLM per transaction.

A prepared job with uncertain history remains pending. From one minute after its window it no longer holds up other registrations. The API has it looked up again less and less often, down to once an hour. Check its exact hash against a trusted node with history covering the submission window. Recover service access or history before retrying. Never clear a prepared job or issue a new reference to resolve a timeout.

## Data and eligibility

- The private 32-byte random reference produces the public `SHA256("PrimeLendRow/member/v1" || reference)`. The independent session digest uses `PrimeLendRow/session/v1` and the raw 16-byte attempt UUID.
- The private document HMAC joins the ASCII label `PrimeLendRow/document/v1`, issuer code, type and normalized number with one zero byte between fields. Codes are `PHL-DFA / PASSPORT`, `PHL-PSA / PHILID` and `PHL-LTO / DRIVERS_LICENSE`. The number uses uppercase ASCII letters and digits only. Paper, physical and digital PhilID share a namespace. The engine also checks legacy number-only indexes and the trusted subject.
- The private receipt binds the account, wallet, attempt, decision flags, verifier mode, document type, policy version, configured threshold, registry, digests, revision and dates. Verification stores no exact match score, photograph, name, birth date or ID number. Only the public invocation arguments enter the SDK. Keep request bodies, private receipts, indexes and credentials out of logs and evidence.
- New borrowing and funding check the latest confirmed database record against the pinned registry and expiry. They also ask the registry contract itself, by simulating its `status` over `SOROBAN_RPC_URL`, and both have to agree. The call is free, unsigned and never submitted. It happens when a member applies and again just before the payout, always before any row is locked. An `Expired` or `Unknown` answer, an unreachable node, or a node behind the confirmed ledger stops the loan. XLM that is already locked stays recorded, so the borrower can renew and confirm the same lock again, or cancel. The `loan_applied` and `loan_disbursed` events keep the contract, answer, ledger and time under `identity_check`, which is never published. The lending contracts don't make this check themselves. Existing debt and repayment access survive expiry and never depend on the contract. An installation without a registry retains its previous manual lending path for legacy approvals. Enabling the registry blocks new borrowing on unmigrated approvals. Legacy manual cases lack a trusted subject and need a separate migration. Prior automated cases can register the existing reference with fresh evidence.
- Public wallet-to-member mappings and loan-contract migration belong to Deliverables 2 and 3. This change reserves and confirms the first wallet in PostgreSQL. It does not publish wallet links or convert 16-byte loan borrower IDs.

## Verification and release evidence

Run `bash lr_engine/scripts/check_integration.sh` from the repository root and the [compiled contract tests](../../lr_contracts/credit_identity_registry/README.md#build-and-test). The integration suite uses synthetic evidence and real SDK transaction encoding against simulated RPC. To check the browser with Playwright, follow the [test build instructions](INTEGRATION.md#full-integration) and run `node tests/creditIdentity.cjs "$work/ui"` from `lr_frontend`.

For live Testnet evidence, use a consenting sample and record the actual verification policy. Record the deployed contract ID, issuance and renewal hashes, public member hash, two revisions, verifier mode, ID type, configured threshold, boundary results and redacted failure cases. Inspect browser storage, database, object storage, application and infrastructure logs after success, failure and abandonment. The offline tests cover selected browser and PostgreSQL paths. Live issuer accuracy, external retention, backups, RPC availability and deployed credentials need independent verification.
