# Lending integration checks

The reference application pairs `lr_frontend` with the PostgreSQL engine in `lr_engine`. The contract interface is unchanged. The full integration check uses private migrations through 063. See the [credit identity guide](CREDIT_IDENTITY.md) for Testnet setup. Keep the private migration set and identity verification implementation in their approved locations outside the public checkout.

## Public checkout

Run the following commands from `lr_frontend` with the repository's Node 26 toolchain.

```sh
npm ci
npm run lint
npm run build:public
```

This build mounts an unavailable screen at `/verification`. It cannot enroll members or verify identities. Keep it separate from the full release bundle. The normal `npm run build` still requires the private implementation.

## Full integration

Use a private working copy with the matching KYC modules, schema files and installed dependencies. Make PostgreSQL 17 command-line tools available on PATH with the `pg_stat_statements` extension installed. Run from the repository root.

```sh
cd lr_engine
npm ci --omit=dev --ignore-scripts
SQLX_OFFLINE=true cargo clippy --locked --all-targets -- -D warnings
SQLX_OFFLINE=true cargo test --locked
cd ..
bash lr_engine/scripts/check_integration.sh
```

The script creates a temporary cluster on a private Unix socket, applies the migrations, exercises the handlers with synthetic members and payment confirmations, tests deposit lot release, then checks the full frontend. It counts reads for both loan lists over 1, 10 and 100 closed loans using `pg_stat_statements`. It exports the [wallet report](CREDIT_IDENTITY.md#capture-deliverable-2-evidence) for the synthetic members, checks that it holds no private fields, and checks that linking a wallet again changes only the links. It applies migration 062 twice to a copy with existing loans and checks that only the new credit identity column changes. It applies migration 063 twice to the same copy and checks that no existing row changes and nothing is queued. The [loan registry queue](LOAN_REGISTRY.md) is tested with the real Stellar SDK and a made-up node: updates go in order and one at a time, a lost one is signed again, a refused one stops only its own loan, a changed row is never signed, and nothing happens while the queue is off. Four separate runs use a test registry and a stand-in for Stellar on this machine. The first checks that each new loan records its borrower's identity. The second checks that deposit, XLM and guarantor loans are taken and paid out once while the identity contract says `Verified`, that nothing is saved or paid when it says anything else or can't be reached, that a renewal lets the same XLM lock pay out, and that repayment works after expiry. The third checks that a default blocks every kind of loan through both of a member's wallets until it is settled. The fourth sends two applications at the same moment through two wallets and checks that they make one loan. Four more runs switch the loan registry on as well. The first three check that nothing is paid before the contract has taken a loan and that it is paid once afterwards, that a refused or cancelled application gives everything back, and that the contract is told every step of a repaid loan and of a settled default, in order, while payments never wait. The last one copies old loans into the registry on an empty database of its own. It checks which loans are copied and which are left out and why, that listing and comparing change nothing, that a payment before, during or after the copy is counted once, that a refused copy can be sent again, and that the comparison names any field the contract has wrong. The list of old loans is also run as the real command on the copy that doesn't have migration 063 yet. The whole script points `SOROBAN_RPC_URL` and `HORIZON_URL` at this machine. It shuts down the cluster and removes the temporary files on exit. The database tests deliberately create and consume test lots. Always use the isolated script for these tests. The market feed test remains optional.

With the [KYC models](../lr_kyc_engine/README.md) installed under `lr_engine/target/kyc-models` or an explicit `KYC_MODEL_DIR`, the script also runs `reject_spoofed_browser_inputs`. The suite runs once with service verification and again on a database clone with an existing test account and wallet. It checks the optional registry setting in migration 058, repeat application and a refused registry change. It sends synthetic JSON through the API router after transport decryption. A server-created scan receipt isolates the capture and verification checks. A simulated trusted decision and a real test wallet signature exercise the pending state. The Testnet run covers database isolation, a five-second expiry, renewal under the same member hash, a duplicate document, rejected attempts and the redacted report. Blank frames exercise the real detector. Face mismatch, motion and presentation errors are injected at the engine boundary for reporting tests. These runs use no live verifier or Stellar connection. It does not measure resistance to realistic video or document forgeries.

The registry tests use a temporary loopback HTTP server for the Cloud Run request. They check the service token, empty job body, redirect refusal, failed dispatch rollback, an early signer waiting for commit, and a local notification with no applicant data. The [deployment guide](CREDIT_IDENTITY.md#deploy-the-on-demand-signer) covers live job configuration.

When Node can resolve Playwright from `lr_frontend` (for example through `NODE_PATH`) and Chromium is installed, the script also builds a separate test bundle in its temporary directory and runs `tests/lendingFlows.cjs`, `tests/creditIdentity.cjs` and `tests/walletLinks.cjs`. They use a simulated wallet extension that signs with fixed test keys, and the lending test answers the Stellar RPC itself. That test also switches wallets on Borrow and Pay and checks that the loan and its payments stay the same, and shows an application waiting for the loan registry, reserved, refused and paid. Otherwise the script prints a skip notice. To run them by hand against a kept snapshot:

```sh
work=$(mktemp -d)
PLR_TEST_SNAPSHOT="$work/member.json" bash lr_engine/scripts/check_integration.sh
cd lr_frontend
VITE_STELLAR_NETWORK=testnet VITE_API_URL=/__audit VITE_PAYLOAD_PUBLIC_KEY='' VITE_PAYLOAD_TUNNEL=false npm run build -- --outDir "$work/ui"
node tests/lendingFlows.cjs "$work/ui" "$work/member.json"
node tests/creditIdentity.cjs "$work/ui"
node tests/walletLinks.cjs "$work/ui"
```

The browser uses a synthetic member snapshot from the engine, intercepts the API, and blocks external traffic. Discard the temporary browser build after the checks. This does not validate deployed transport or live providers.

## Compatibility and rollout

- Deploy the engine and frontend together. Requests to `POST /loans/apply` must include a `consent` object with `accepted: true`, the quote's `policy_id` and monthly `rate_bps`, the `deposit_hold` in centavos and `stroops` of XLM. Use zero for an unused form of backing. Older forms receive HTTP 409 and need a refresh. The application event records the policy version, rate and backing alongside the accepted request. A changed price that alters the required collateral needs another confirmation.
- Apply migration 062 before starting an engine that records the credit identity of each loan. That engine reads the new column on every loan list. The previous engine works with 062 in place but doesn't fill the column, so apply 062 again after the new engine is deployed. Loans of members without a confirmed identity stay empty.
- Migration 063 adds the empty queue of the loan registry. It can be applied at any time after 062, and the engine runs without it as long as `LOAN_REGISTRY_CONTRACT_ID` isn't set. The [queue guide](LOAN_REGISTRY.md) has the order for switching it on.
- An accepted guarantor can withdraw only before funding. Send `accept: false` and `withdraw: true` with the invitation ID to `POST /guarantors/respond`. This closes the pending application and releases pledged deposits. An ordinary decline from an older tab cannot revoke an accepted pledge. Confirm this cancellation rule and proportional XLM coverage for mixed loans with the product owner before rollout.
- Keep both application versions on the same Stellar network. The engine defaults to Testnet. Its `STELLAR_NETWORK`, Horizon, RPC, vault ID, and frontend network settings must agree. The RPC must support transaction metadata and persistent ledger entries. An unavailable or mismatched proof stops confirmation. With a credit identity registry configured, new loans and payouts also need the RPC to answer for the registry. Repayments don't.
- The browser keeps unresolved withdrawal request keys and XLM transaction references across reloads. Review any unresolved submission against the original provider reference before resubmitting or clearing site storage.
- The original full `GET /loans` response remains available. `?recent=true` includes open loans, recent applications and disbursements, and all-time totals. Older loans remain available through the paginated history.
- Before a rollout, take a restorable database backup and reconcile historical captures, incomplete refunds, missing payout IDs, ambiguous member handles, unmapped vault positions and conflicting action queues. The code leaves historical entries intact.
- Validate provider callbacks, timeout recovery, wallet signing, RPC confirmations, KYC capture and the encrypted transport in an isolated deployed sandbox. Keep real funds disabled until the full workflow passes. Roll back the engine and frontend together if necessary. Reconcile any external movements separately. Reverting code cannot undo a payment or a signed transaction.
