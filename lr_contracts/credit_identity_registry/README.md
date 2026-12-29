# Credit Identity Registry (Soroban)

PrimeLendRow's verification service issues one public borrower reference per
verified enrollment. A fresh verification renews the same reference. The
reference stays available for repayment and credit history after verification
expires.

The [backend integration guide](../../lr_engine/scripts/CREDIT_IDENTITY.md)
covers authenticated enrollment, renewal and confirmation on Testnet.
Public wallet linkage and lending-contract migration remain separate work.

## Interface

| Function | Authorization | Effect |
| --- | --- | --- |
| `__constructor(admin)` | Deployment | Pin the verification service's Stellar account at deployment. |
| `record_identity(member_hash, result)` | Service | Create revision 1 and emit `IdentityRecorded`. |
| `renew_identity(member_hash, expected_revision, result)` | Service | Extend expiry, increment the revision and emit `IdentityRenewed`. |
| `get_admin()` | Public | Read the authorized service address. |
| `get_identity(member_hash)` | Public | Read registration time, latest verification time, expiry and revision. Missing records return `None`. |
| `status(member_hash)` | Public | Read `Unknown`, `Verified` or `Expired` at the current ledger time. |
| `is_verified(member_hash)` | Public | Return true only for a current verification. |

Both writes require [Soroban authorization](https://developers.stellar.org/docs/learn/fundamentals/contract-development/authorization)
for the full invocation. The service signs the network-specific call to the
intended contract with the member hash, session hash and dates. The signature
on that call conveys a successful decision. The member's wallet challenge
remains a separate backend check.

## Public inputs

Compute both digests on the server using SHA-256. Concatenate the ASCII
label directly with the raw bytes. Pass each digest as `BytesN<32>` and use
64 lowercase hex characters for display.

```text
member_hash  = SHA256("PrimeLendRow/member/v1"  || private_member_reference[32])
session_hash = SHA256("PrimeLendRow/session/v1" || verification_attempt_uuid[16])
```

Use the random `kyc_submissions.member_reference` generated in
[`lr_engine`](../../lr_engine/src/api/kyc/registry.rs). Reuse it for every wallet
and renewal. Derive the session hash once per verification attempt and reuse
it on transport retries. For a test reference containing bytes `00` through
`1f` in order, the member hash is
`fc9273d36345043389a5700992d8eb23d4ba9dbe3e565f5f093d26d5b814ebaa`.

All invocation arguments are public. Keep government IDs, names, document
and subject indexes, biometrics, match scores, session credentials and the
private member reference off-chain. The service handles duplicate-person
checks. The registry can only enforce uniqueness of the digests it receives.

### Verification result

| Field | Type | Rule |
| --- | --- | --- |
| `session_hash` | `BytesN<32>` | Single use across issuance and renewal for all members in this registry. |
| `verified_at` | `u64` | Time of the successful decision, in Unix seconds. |
| `valid_until` | `u64` | Exclusive submission deadline, at most 300 seconds after the decision. |
| `expires_at` | `u64` | Exclusive verification expiry set by service policy, at or after the submission deadline. |

The ledger must satisfy `verified_at <= now < valid_until`. Verification
expires at `now >= expires_at`. Storage TTL is independent of these times.
Renewal requires a fresh session, the current revision, a newer decision and
a later expiry. A failed renewal leaves the existing record unchanged. This
version supports expiry and renewal only. There is no manual revocation or
admin replacement function.

## Build and test

Run from `lr_contracts/credit_identity_registry`. The tests use synthetic
data and a local Soroban host, including signed Ed25519 account authorizations.

```sh
rustup target add wasm32v1-none
bash ../install-stellar-cli.sh
export PATH="$PWD/../target/stellar-cli/bin:$PATH"
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
stellar contract build --locked
LR_CONTRACT_WASM=target/wasm32v1-none/release/credit_identity_registry.wasm cargo test --locked
```

## Deploy to Testnet

From the repository root, use the project's Stellar CLI. The `primelendrow`
alias pays for deployment. Use a separate, funded Testnet account named
`lr-identity` for the worker so it never needs the vault administrator's key.
The constructor sets this authority during deployment. There is no later
`initialize` or change-admin step.

```sh
export PATH="$PWD/lr_contracts/target/stellar-cli/bin:$PATH"
cd lr_contracts/credit_identity_registry
stellar keys address primelendrow
stellar contract build --locked

# Only when creating a new disposable Testnet signing account.
umask 077
stellar keys generate lr-identity --network testnet --fund
stellar keys address lr-identity
```

Check both public addresses first. The next command submits the deployment.
Keep the resulting C-address as `CREDIT_IDENTITY_CONTRACT_ID`. If a later
check fails, inspect that address before retrying a deployment.

```sh
CREDIT_IDENTITY_CONTRACT_ID="$(stellar contract deploy \
  --wasm target/wasm32v1-none/release/credit_identity_registry.wasm \
  --source primelendrow --network testnet \
  -- --admin "$(stellar keys address lr-identity)")"
printf '%s\n' "$CREDIT_IDENTITY_CONTRACT_ID"
stellar contract invoke --id "$CREDIT_IDENTITY_CONTRACT_ID" --network testnet \
  --source primelendrow --send=no -- get_admin
```

The result must equal `stellar keys address lr-identity`. Pin the contract ID in
the [API and worker](../../lr_engine/scripts/CREDIT_IDENTITY.md#configuration-and-rollout).
For CLI details see the [Stellar CLI manual](https://developers.stellar.org/docs/tools/cli/stellar-cli). Monitor the contract and
[persistent storage TTL](https://developers.stellar.org/docs/build/guides/storage/use-persistent)
and restore archived entries when necessary.

## Integration order

1. The API queues authenticated decisions. The private worker simulates, signs and stores the transaction before sending. A matching confirmation and registry read activate the first wallet in PostgreSQL.
2. Link each proven wallet to the existing member hash. Preserve the mapping to obligations when a wallet disconnects. Public wallet links make those addresses correlatable.
3. Migrate the [loan registry](../loan_registry/) from its 16-byte borrower UUIDs to a mapping with the full 32-byte digest. Preserve open loans and unresolved defaults. Check `is_verified` at reservation and again before payout. The engine already asks `status` at both points; the loan registry doesn't yet. Check debt and collateral separately.
4. Keep the original loan ID as the link to [payments](../payment_registry/) and [collateral](../collateral_vault/). Allow repayment after verification expires. Test that Wallet B cannot open a second loan while Wallet A has outstanding debt.
