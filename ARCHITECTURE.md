# PrimeLendRow — Architecture

This document describes the services, data and rules behind PrimeLendRow.
Start with [README.md](README.md) for the user flow, loan products and
implemented SOW deliverables, then use this document for system details.

The guiding principle is simple: **the frontend is a window, not a calculator.**
It never computes money or decides eligibility; it renders what the engine
decided. Every state change — a deposit, a loan, a repayment, an admin action —
is validated and committed by the backend inside a single database transaction,
so the records never disagree with each other.

---

## 1. System overview

```
                        ┌──────────────────────────────────────┐
   Browser              │  lr_frontend  (React 19 + Vite)       │
   (the window)         │  · KYC capture and guidance           │
                        │  · Stellar wallet signing (Varial)    │
                        └───────────────┬──────────────────────┘
                                        │ HTTPS / JSON (cookie session)
                                        ▼
                        ┌──────────────────────────────────────┐
                        │  lr_engine  (Rust + Axum)  — the brain │
                        │  auth · KYC · wallets · credit ·       │
                        │  lending · ledger · anchoring          │
                        └───┬─────────┬─────────┬─────────┬─────┘
                            │         │         │         │
              PostgreSQL ◀──┘         │         │         └──▶ Resend  (email OTP)
        (notebook + books)            │         │                via lr-mailer Worker
                                      │         │
                     Stellar network ◀┘         └▶ PayPal API  (fiat deposit / repay rail)
             · Horizon (tx verify + anchoring)
             · Soroban: collateral_vault (XLM custody)
                        deposit · loan · payment registries (on-chain records)

        Supabase Storage ◀── lr-cdn Worker ── legacy review photos (HMAC-signed URLs)
```

**Components:**

| Service | Role | Stack |
|---|---|---|
| `lr_frontend` | The web app ("the window") — renders state, runs KYC capture, signs Stellar transactions | React 19, Vite, TypeScript (React Compiler), SCSS |
| `lr_engine` | The backend ("the brain") — all business rules, money math, and persistence | Rust, Axum, SQLx → PostgreSQL |
| `lr_engine identity-worker` | Private Testnet signer and transaction confirmation | Rust, Node, Stellar JavaScript SDK |
| `lr_contracts/collateral_vault` | Soroban contract holding XLM collateral, keyed by loan id | Rust, `soroban-sdk` 30 |
| `lr_contracts/credit_identity_registry` | Testnet borrower verification registry with service authorization and time-limited verification | Rust, `soroban-sdk` 30 |
| `lr_contracts/{deposit,loan,payment}_registry` | Soroban contracts recording deposits, loans, and payments on-chain — tamper-evident mirrors of the ledger | Rust, `soroban-sdk` 30 |
| `lr-mailer` | Edge Worker that sends transactional email (OTP, resets) via Resend | Cloudflare Worker, TypeScript |
| `lr-cdn` | Edge Worker proxying Supabase Storage for private ID photos with caching | Cloudflare Worker, TypeScript |

The API image contains the Rust KYC engine and its models. After a verified
submission the API requests a private Cloud Run Job. PostgreSQL holds the
authenticated decision. The job uses its own credentials, confirms the exact
Stellar transaction, activates the account and exits when the queue is empty.

---

## 2. Repository layout

```
lr_frontend/     React app — pages/, elements/, functions/, providers/, scss/
lr_engine/       Rust engine — the primary backend
  src/api/         users/ · kyc/ · wallets/ · credit/ · lending/
  src/routes/      the HTTP surface (/api/v1)
  src/infra/       database, storage, mailer client, price oracle, crypto helpers
  src/migrations/  the SQL schema, 001 … 063 (applied in order)
  scripts/         registry signing, integration checks and operations
lr_contracts/    Soroban contracts (soroban-sdk 30):
  collateral_vault    XLM collateral custody (lock / claim / release / seize)
  credit_identity_registry    borrower verification and renewal
  deposit_registry    on-chain deposit records (badged lots)
  loan_registry       on-chain loan records (status lifecycle)
  payment_registry    on-chain repayment records (append-only)
lr-mailer/       Cloudflare Worker — Resend email sender
lr-cdn/          Cloudflare Worker — Supabase Storage proxy for ID photos
```

Inside `lr_engine/src/api/lending/` the responsibilities are split by job:
`pool` and `deposit`/`deposits_list`/`withdraw` (the pool), `lots` (deposit
lots), `quote`/`apply`/`collateral` (borrowing), `guarantors`, `repay`/`payments`
(repayment), `policy` (versioned rate & limit rules), `ledger` (the append-only
record), `domain` (pure money math), and `admin` (review actions).

---

## 3. The request model

Every request follows the same shape, and the money-moving ones all commit
inside **one** transaction:

```
   request arrives (cookie session → authenticated user)
         │
   1. AUTHORIZE   role / KYC gate — is this user allowed to do this at all?
   2. VALIDATE    pure rule functions in domain/ — eligibility, limits, math
   3. WRITE       one Postgres transaction:
                    · ledger entry (append-only)
                    · row updates (deposits, loans, wallets, …)
   4. RESPOND     JSON the window renders
```

If any step fails, the whole transaction rolls back — there is no moment where a
loan exists without its ledger entry, or a balance changes without a record of
why. Routes live under `/api/v1` so breaking changes can move to `/api/v2`
without stranding old clients.

---

## 4. Data model

The private schema spans migrations `001`–`059`. The following tables cover the main components.

**Identity & sessions**
- `users` — account, role (`Pending` → `User` → admin), password hash (Argon2)
- `verification_codes` — email OTP for registration and re-verification
- `password_reset_codes` — reset flow
- `sessions`, `access_tokens` — authenticated sessions, keyed to a user
- `login_lockout` — throttles brute-force login attempts
- `used_nonces` — spent sign-in request nonces (replay protection)

**KYC**
- `kyc_attempts` tracks one-time challenges and session bindings.
- `kyc_submissions` holds the first private member reference and generated public digest. Legacy review records stay separate from automated enrollment.
- `credit_documents` holds private duplicate indexes. `identity_registry_jobs` records the authenticated decision and confirmation. `credit_identities` shows the latest confirmed revision and expiry.

**Trust & wallets**
- `credit_score` — the member's score (starts at 50) and its history
- `wallets` — connected Stellar wallets: address, optional label, source
  (KYC-verified / user-added), status (Registering / Active / Disconnected)
- `wallet_challenges` — one-time signing requests for wallet changes

**Lending ledger**
- `ledger` — the append-only record of every financial event
- `lending_policy` — versioned rate & limit tiers (changing a rule is a new
  version; live loans keep the parameters they were issued under)
- `deposits` — pool deposits and their status (Available / Reserved / Locked)
- `loans` — loan records: amount, term, product, rate, schedule, status, and the
  credit identity the loan was taken under (`062`). The engine sets that hash
  when the loan is applied for, and it never changes. The borrower and
  administrators can see it; the public loan book can't show it. Loans of
  members approved before the registry have none
- `guarantors` — guarantor invitations and their locked backing (cap of 2)
- `xlm_collateral` — the link between a loan and its on-chain XLM lock, plus
  the XLM/PHP rate that position was priced at and the feeds behind it (`025`)
- `fx_rates` — append-only XLM/PHP history; each row records whether it came
  from the price oracle or an administrator, and the per-feed evidence (`025`)
- `loan_payments` — the diminishing-balance repayment schedule and payments

---

## 5. Subsystems

The subsystems below support the flow summarized in the README.

### 5.1 Identity & authentication → [User flow](README.md#how-it-works)

Registration takes email, username, and password; the password is hashed with
**Argon2**. An OTP is generated, sent through the `lr-mailer` Worker (Resend),
and must be verified before the account is created. New accounts start
`Pending` with credit score `50`, no wallet, and no KYC.

Login accepts email or username, issues a server-side **session** (HTTP-only
cookie), and is protected by `login_lockout` throttling. A `Pending` user can
view public pool stats and manage settings but cannot lend, borrow, or vouch
until KYC is approved — the gate is enforced server-side on every protected
route, never by the UI.

### 5.2 KYC & liveness → [User flow](README.md#how-it-works)

The browser displays prompts and captures images. The Rust engine reads the document,
checks liveness and face similarity, and verifies the wallet challenge. Default
local scans only test the flow. Enrollment requires signed or service evidence
unless the operator explicitly enables the [self-hosted Testnet demo](lr_engine/scripts/CREDIT_IDENTITY.md#self-hosted-testnet-demo)
on a separate database pinned to one registry. The demo relies on the server's
document and biometric checks. Every enrollment requires a one-time wallet
signature bound to the same session and registry.

The [credit identity worker](lr_engine/scripts/CREDIT_IDENTITY.md) signs the
Testnet call and confirms the result before activating the account and wallet.
Settings links to the confirmed transaction and registry. Renewal repeats
verification and preserves the reference. The legacy admin queue cannot approve a
registration waiting for the registry. New automated cases keep images and
extracted personal fields out of persistent storage.

### 5.3 Wallet management → [User flow](README.md#how-it-works)

The KYC-verified wallet is active on approval. From Settings a user may connect
any number of **additional** Stellar wallets (Varial, Lobstr, Albedo, and others
via `@creit.tech/stellar-wallets-kit`).

Linking a wallet, listing it publicly and removing it are each proven by a
**challenge–response**, not a bare address: the engine issues a one-time message
naming that exact change, the wallet it concerns signs it, and the engine
verifies the Ed25519 signature (`ed25519-dalek`) against the Stellar address
(`stellar-strkey`). A challenge in `wallet_challenges` belongs to the session
that asked for it and is deleted on first use, so a signature can never be
replayed.

Disconnected wallets are retained as history, never deleted, and removing one
leaves its loans and collateral as they were. The **last** linked wallet can't be
removed, because renewing a verification needs a signature from an active one.
It is replaced instead: the new wallet is linked first, then the old one signs
its own removal.

A loan belongs to the member, not to a wallet. While a loan backed by XLM is
open, Borrow and Pay show the wallet the app is connected to beside the one that
locked the XLM. Switching between them changes nothing about the loan.

### 5.4 The lending pool → [User flow](README.md#how-it-works)

Deposits enter the pool through **PayPal** (the fiat rail) and become
`Available`. Available funds can be withdrawn, or `Reserved` → `Locked` when
assigned to a loan or a guarantor pledge. Locked funds cannot be withdrawn,
borrowed against, or pledged again until the backed loan closes. Every movement
writes a `ledger` entry, and pool utilization is derived from the ledger, not
stored as a mutable number.

**The transaction record.** `POST /pool/transactions` is the member's money
history: deposits and withdrawals in pesos, plus XLM locked into, released
from, or seized out of the vault (§5.7), interleaved and paginated. It exists
separately from the deposit-lot list because a withdrawal *deletes* the lots it
consumes — the lots are what the member holds now, the ledger is what happened.
The engine assembles it from what already exists rather than a mirror table:
amounts come from `ledger_postings` (never from an event payload, so the number
shown is the number in the books), withdrawal status from the `payouts` row,
and the on-chain movements from `xlm_collateral` and `collateral_actions`.
Every row carries the provider's own reference — a PayPal capture or transfer
id, or a Stellar transaction hash — so nothing on it has to be taken on trust.
Only movements are listed: `mark_repaid` and `mark_defaulted` change state
on-chain without moving coins, so they stay in the per-loan custody record.

### 5.5 Borrowing & credit → [Loan products](README.md#loan-products)

Three products, distinguished by what backs them:

| Product | Collateral |
|---|---|
| **Deposit-backed** | the borrower's own pool deposit |
| **XLM-collateral** | the borrower's XLM, locked on-chain (§5.7) |
| **Guarantor** | the borrower’s deposit or XLM plus guarantors’ pledged deposits (§5.6) |

`quote` returns the member's eligibility from their `credit_score` tier in the
active `lending_policy` version — the rate and maximum loan size (from ₱5,000 at
2%/mo for the entry tier up to ₱100,000 at 1%/mo for the top tier). `apply`
re-validates everything server-side — role, KYC, score, limit, available
liquidity at funding, and collateral coverage. Applications include the
accepted policy ID, monthly rate, deposit hold and XLM amount. The engine
rejects stale terms before it creates the loan.

### 5.6 Guarantors → [Loan products](README.md#loan-products)

The active policy limits the number of guarantors. Each invitation in
`loan_guarantors` identifies one verified member. Ambiguous handles are
rejected. Acceptance freezes the pledged deposit. The borrower can cancel
until the first acceptance. Before disbursement an accepting guarantor can
withdraw their pledge to close the application and release all holds. A verified
XLM lock remains recorded until the signed vault return is confirmed.

### 5.7 XLM collateral — the Soroban vault → [SOW deliverables](README.md#what-is-built-against-the-sow)

XLM-collateral loans are secured by an on-chain lock in the `collateral_vault`
Soroban contract, keyed by the loan's UUID (16 bytes). The security model is
deliberately asymmetric — **anyone can put funds in, and nothing leaves without
the platform's word on how the loan ended:**

- `lock` — the borrower signs from their own wallet; funds move into the vault,
  and the position starts `Active`. The engine verifies the resulting
  transaction against Horizon, the configured Stellar network, the vault event
  and the persistent lock under this loan’s UUID. Confirmed custody is saved
  before the engine attempts to disburse.
- `claim` — **depositor-only**, and how a repaid borrower gets their XLM back.
  The wallet that locked signs once, and that one transaction records the
  repayment and returns the coins. The vault asks for the engine's signed note
  that this loan owes nothing, and the note names the network, the vault and the
  loan, so it is good for no other.
- `mark_repaid` / `mark_defaulted` — **admin-only**; the outcome, recorded
  on-chain as its own transaction, before any money moves.
- `release` — **admin-only**, and refused unless the loan was recorded repaid.
  The backup for a borrower who can't sign, and the only way home from a vault
  older than `claim`. Funds return to the depositor recorded at lock time; the
  destination cannot be redirected, so even a compromised admin key cannot
  route a release elsewhere.
- `seize` — **admin-only**, and refused unless a default was recorded first;
  the liquidation path, sending funds to the treasury address at a
  contract-checked seizure price.

That state machine is what makes two of the SOW's guarantees contract
behaviour rather than policy: no coins leave before an outcome is recorded, and
no seizure is possible that does not leave a public default record on the ledger
ahead of it. The platform still decides *what* to record — the admin by signing
it, the engine by signing the note. The contract makes the record unavoidable
and ordered, which is the boundary claimed and no more.

The vault cannot be upgraded, so a new version is a new deployment.
`xlm_collateral.contract_id` pins each position to the vault it locks into, and
its whole life is checked against that one.

One lock per loan (top-ups are refused so a single transaction hash maps to a
single position), and locks extend their ledger TTL on every touch so an active
loan's collateral cannot expire out of existence. The contract is built with
overflow checks left **on** in release — it holds user funds, so a silent wrap
is unacceptable.

**Pricing the collateral.** How much XLM 120% of a peso loan comes to depends on
what XLM is worth, and that number is no longer typed in by an admin. On every
XLM-collateral application `api/lending/pricing` reads six independent public
feeds at once (`infra/oracle`): CoinGecko quotes XLM/PHP directly, Binance,
Kraken and Coinbase quote XLM/USD, and er-api and Frankfurter supply the USD/PHP
leg those three are crossed through — the derived rate the SOW requires be
recorded with the loan. The candidates are reconciled by **median**, any feed
sitting more than **5%** off it is dropped, and at least **two** must still
stand. Prices are parsed by string math into 1e8 fixed point; no float ever
holds a rate the engine acts on.

The rule is **fail-closed**: when fewer than two feeds agree, or the newest
agreement is older than **15 minutes**, `for_issuance` returns 503 and the loan
is not issued — a loan struck at a price nobody can vouch for is worse than no
loan. Screens degrade instead of failing (`for_display` falls back to the last
rate on record, flagged `live: false`, and the UI says so). The agreed rate is
appended to `fx_rates` with its per-feed evidence, and **pinned** onto the
`xlm_collateral` row plus a `collateral_priced` ledger event, so a later price
move never rewrites what a borrower was asked to lock.

**And the contract checks it.** The engine's number is a *candidate*: it is the
platform's own, so on its own it is exactly the operator discretion this
design exists to narrow. `lock` and `seize` therefore carry the quote on-chain
— the peso rate, the XLM/USD leg, and the USD/PHP leg it was crossed through —
and the vault measures the dollar leg against a public **SEP-40** feed
(Reflector) before it acts. It refuses a feed with nothing to say, a feed point
older than **15 minutes**, a quote more than **5%** from it, or a peso rate its
own two legs don't support; it then refuses coins that don't cover the ratio
(**120%**, `collateral_ratio_bps`) at that checked rate. Both bounds are
contract constants — the admin can repoint the feed or recalibrate the ratio,
but cannot widen the check itself. The whole path fails closed: no checkable
price, no lock, and `pricing::for_issuance` refuses upstream for the same
reason rather than sending the borrower into a transaction the chain will
bounce. Only the dollar leg is verifiable on-chain; the fiat leg is recorded
but no Stellar feed can vouch for it, and inside the band the backend still
picks the exact number.

### 5.8 Loan creation & repayment → [User flow](README.md#how-it-works)

The loan’s interest and payment schedule are pinned at funding. Early
installments use the same `loan_schedule` amounts. Each provider confirmation
is claimed once and posted with its receipt. Payments on a reopened default
settle arrears separately from scheduled installments. A completed loan
releases deposit backing and schedules a score review.

**Returning the XLM.** The Pay and Borrow pages then ask the borrower to sign
for their collateral. `POST /collateral/claim` checks that the loan is over and
owes nothing and hands back the engine's note, the wallet signs the vault's
`claim`, and `POST /collateral/claim/confirm` settles the queued `mark_repaid`
and `release` with that one hash, once Horizon and the vault's events prove it.
The browser can resume from a stored hash. Without one, the engine looks for the
return in the vault's last week of events. If `COLLATERAL_REPAYMENT_KEY` is not
set, or the position is in an older vault, an administrator signs instead (§5.9).

### 5.9 Default handling (migration 030) → [User flow](README.md#how-it-works)

A default is **declared by an administrator**, not by a clock:
`POST /lending/admin/loans/default` against a running loan. There is no
unattended overdue sweep — calling a loan is a judgement about a borrower, and
a job that did it on a timer would be a different feature with a different
risk. The declaration marks the loan `defaulted` (with `defaulted_at`, distinct
from `closed_at`), defaults every unpaid installment, drops the borrower's
credit score by 25 — the mirror of the +5 a clean repayment earns, logged the
same way — and records a `loan_defaulted` event carrying no postings, because a
declaration is not a transfer.

Recovery uses the borrower’s deposits first. The engine queues a vault
seizure only if debt remains and XLM is locked. When the seizure confirms,
the engine applies its verified value. Remaining shortfalls draw on guarantor
pledges, then the recovery fund, then the reserve. The recovery transaction
locks the shared pool before it allocates cash. Each step records the amount
and source in `loan_recoveries` with balanced ledger postings.

**Seized coins usually exceed the debt.** The vault demands 120% coverage and
sends the whole position, so the surplus is the normal case. The debt takes
what it is owed and the remainder returns to the borrower as a withdrawable
deposit lot (`seizure_surplus_returned`) — keeping it would be the platform
helping itself to the gap between a borrower's collateral and what they owed.
A loss beyond the reserve appears separately as an uncovered loss. A negative
fund contributes zero to held cash and cannot raise lending capacity or
the withdrawal ceiling.

**Executing the on-chain half.** `collateral_actions` has been a queue of
vault movements since 022 and nothing drained it, so before 030 a repaid loan's
release sat queued forever and a seizure had no path at all. Since 061 a borrower
signs for their own return (§5.8). A seizure, or a return the borrower doesn't
sign, is drained through `/lending/admin/actions` — `prepare` (the engine pins a
freshly agreed seizure quote onto the row and supplies the treasury address
from its own environment), the operator signs in **their own wallet**, then
`confirm` verifies the transaction on Horizon and moves the books. The admin key
never reaches the server. The one key the engine does hold signs repayment notes,
and those can only send coins to the wallet that locked them. `confirm` reads the
price and destination back off the row, so the figure a seizure applies to a
borrower's debt is one the engine agreed and the contract checked, never one an
administrator typed.

Before signing, the engine checks for earlier or conflicting actions.
Confirmation checks each transaction’s vault event, loan ID and resulting
position. Transfers must match the locked amount and the intended destination.
A seizure must also match the prepared valuation.

**The database follows the chain.** A position stays `locked` until a
transaction hash is verified; only then does it become `released` or `seized`.
Repayment used to flip it to `released` immediately, which claimed coins had
gone home while they were still in the vault — the books and the ledger
disagreeing with nothing to reconcile them. The lock path always waited for
Horizon; every movement does now.

### 5.10 On-chain record registries & anchoring → [Code and scope](README.md#code-and-scope)

The [Credit Identity Registry](lr_contracts/credit_identity_registry/README.md)
accepts service-authorized verification results for a stable 32-byte member digest.
It derives verification status from ledger time and preserves the reference through
renewals. The engine enqueues authenticated decisions. At application and again
before disbursement it checks confirmation and expiry in its own records and asks
the contract for the member's `status`, before any row is locked. Both have to
agree, and no answer means no loan. Repayment never depends on it. Public wallet
mapping remains a separate deliverable.

Beyond the vault's custody role, three Soroban **record registries** mirror the
engine's ledger tables on-chain, so the life of every deposit, loan, and payment
is auditable on a ledger nobody can rewrite:

| Registry | Mirrors | Records |
|---|---|---|
| `deposit_registry` | `deposits` | deposit lots and their badge (available / lent / collateral / pledged / withdrawn), with the badge ↔ backing-loan invariant enforced on-chain |
| `loan_registry` | `loans` | loan terms and status lifecycle, with `rate_bps` and policy version **pinned at birth**. Asks the credit identity registry before a loan is reserved, and allows **one loan per member until it is repaid or its default is settled** |
| `payment_registry` | `loan_payments` | captured repayments — **append-only** and **deduplicated by PayPal capture id** so a resent callback can't double-log |

They share the vault's trust model: **only the engine's Stellar account can
write; reads are open.** Amounts are whole centavos and records are keyed by the
same UUIDs Postgres uses, so a row and its on-chain twin always line up. Each
registry write is itself a Stellar transaction, so every record carries an
on-chain proof — and **only financial facts and their proofs are anchored**; no
personal data, KYC documents, ID numbers, or facial images ever go on-chain.

The registries are standalone contracts that the engine doesn't write to yet. For
`loan_registry` the engine has a [queue](lr_engine/scripts/LOAN_REGISTRY.md)
(migration 063): updates are written down in the transaction that changes the
loan and sent afterwards by the private signer, so no repayment waits for Stellar.
A new loan does wait: the contract has to reserve it before its XLM is locked or
it is paid out. Unfinished loans that are older than the contract are copied in
through the same queue by a command a person runs (`lr_engine loan-import`), which
then compares each one before and after. All of this is off until
`LOAN_REGISTRY_CONTRACT_ID` is set, and until then loans work without it.

### 5.11 Paying members out — PayPal Payouts (migrations 028, 029)

The peso rail runs both ways. Money in is a captured order; money out is a
**PayPal payout to the member's own account**, and the two halves are
deliberately symmetric — each is idempotent on a reference the provider
recognises, and neither believes the client about an amount.

**Connecting.** A member links their PayPal through **Log in with PayPal**
(`api/paypal`): the engine mints a single-use `state`, the member authenticates
on paypal.com, and the callback exchanges the code server-side for a
PayPal-issued **payer id**. Nobody ever types a destination, so there is no
address to mistype and no email for an attacker to substitute. The callback
identifies the member from the `state` row rather than a cookie — it is a
cross-site redirect, and a flow that depends on the browser sending cookies is
a flow that breaks quietly. One PayPal account may back one member
(`idx_paypal_accounts_payer`), the same rule KYC applies to government IDs.

**Paying.** Disbursement no longer posts `cash`; it raises
**`payout_payable`**, because the pesos really are still in the platform's
PayPal balance at that moment. Every liquidity decision therefore reads
`free_cash` = `cash + payout_payable`, never `cash` alone, or the same peso
could fund two loans. When the member takes the money, the engine writes a
`payouts` row and **commits it before calling PayPal**: the row's primary key
is the `sender_batch_id` PayPal is given, and PayPal refuses a batch id it has
seen, so no retry — after a timeout, a crash, a double click — can pay twice.

**Two reasons, one rail (029).** Money leaves for exactly two reasons —
`loan_proceeds`, a borrower taking a disbursed loan, and `deposit_withdrawal`,
a depositor taking back withdrawable balance — and both are the same transfer,
so both are `payouts` rows. `POST /pool/withdraw` consumes the member's lots
FIFO and raises `payout_payable` in the same transaction that writes the payout
row; it no longer posts `cash` at request time or leaves a note for ops to pay
by hand. Because `free_cash` already nets the payable out, a withdrawal in
flight cannot be lent to somebody else in the meantime. The per-loan
uniqueness (`idx_payouts_one_per_loan`) is scoped to `loan_id IS NOT NULL`, so
a member may withdraw as often as they have balance for.

**Settling.** A submitted payout is not a paid one. `infra::payouts` retries
what PayPal never received and polls what it did; only a confirmed `SUCCESS`
posts `payout_payable → cash`, carrying the transfer's own reference as the
ledger's unique `rail_ref` so the credit cannot be posted twice. A payout that
returns or is refused leaves the payable standing — the member is still owed
the money and can ask again.

**Sandbox and live are the same code.** `PAYPAL_ENV` switches two hostnames
(`api_base`, `web_base`) and nothing else: identical request shapes, statuses,
idempotency rules and failure modes. What differs is on PayPal's side —
Payouts must be enabled on a live business account, and live recipients are
real people.

---

## 6. Security model

- **Passwords** — Argon2 hashing; never stored or logged in clear.
- **Sessions** — server-side sessions in HTTP-only cookies; `login_lockout`
  throttles brute force. The Rust engine applies CSRF checks and rate limits.
- **Encryption at rest** — AES-GCM (`aes-gcm`) for sensitive fields.
- **Wallet proof** — Ed25519 challenge–response with single-use nonces; no
  action trusts a self-reported address.
- **Legacy review photos** — stored in a non-public Supabase bucket and served only
  through the `lr-cdn` Worker via **HMAC-signed, expiring URLs**; the bytes are
  never publicly listable.
- **On-chain custody** — funds enter the vault permissionlessly and leave only
  after the loan's outcome is recorded. A borrower's `claim` needs their own
  signature and the engine's note that the loan is repaid; `mark_repaid`,
  `mark_defaulted`, `release` and `seize` are admin-only. Both ways home pay the
  wallet fixed at lock time, a seizure needs a recorded default, and locks and
  seizures are priced against a public SEP-40 feed within published constants
  (§5.7). A leaked note-signing key could let a borrower take their own coins back
  early; it could not send them anywhere else. The record
  registries are likewise admin-gated — only the engine's account can write,
  anyone may read.
- **Server-side authority** — every rule (eligibility, limits, money math) is
  enforced in the engine; the frontend cannot grant itself capability it wasn't
  given.

---

## 7. External integrations

| Integration | Used for | How |
|---|---|---|
| **PayPal** | Fiat rail, both directions | **In:** backend verifies orders/captures over HTTPS (`reqwest`) before posting to the ledger. **Out:** Payouts to the member's own connected account (§5.11) |
| **Stellar Horizon** | Verifying on-chain locks; anchoring | Engine reads transactions to confirm a `lock` before disbursing, and submits anchoring transactions |
| **Soroban** | XLM collateral custody + on-chain records | `collateral_vault` (§5.7) and the deposit/loan/payment registries (§5.10) |
| **Resend** (via `lr-mailer`) | Transactional email (OTP, resets) | Engine calls the Worker at `stellar.mailer.primelendrow.com` |
| **Supabase Storage** (via `lr-cdn`) | Legacy review photos | Worker at `cdn.primelendrow.com` proxies the bucket with edge caching |

---

## 8. Deployment

See the [integration checks and rollout notes](lr_engine/scripts/INTEGRATION.md)
for the public preview, full private build and isolated database tests.

- **Frontend** — built with Vite (`tsc -b && vite build`) and deployed to
  **Cloudflare Pages** (`primelendrow`). A `build:lan` mode exists for testing
  KYC capture on a real phone over LAN.
- **Engine** — the Rust binary (`lr_engine`) against a **Supabase-hosted
  PostgreSQL** database; the schema is defined by the ordered migrations
  `001`–`063` in `src/migrations/`.
- **Identity worker** — [On-demand Testnet signing job](lr_engine/scripts/CREDIT_IDENTITY.md#deploy-the-on-demand-signer).
- **Contracts** — the vault and four registries use `soroban-sdk` 30.
  [Build instructions](lr_contracts/README.md) use Stellar CLI 30.1.0 to
  finalize the WASM and run each suite against the compiled contract.
  Updating the source and lockfiles leaves existing deployments unchanged.
- **Edge Workers** — `lr-mailer` and `lr-cdn` deployed with Wrangler, each bound
  to its own custom domain so it can only ever serve its intended Worker.

---

## 9. Design rules that keep the system honest

- **One brain, one notebook.** The engine is the only writer of money and truth;
  the window only reads and displays.
- **All-or-nothing writes.** Every money movement is one Postgres transaction —
  ledger and rows commit together or not at all.
- **Rules are versioned data.** Rates, limits, and tiers live in
  `lending_policy` versions; live loans keep the parameters they were born with.
- **No floats near money.** Amounts are whole centavos with one documented
  rounding rule.
- **The frontend never computes.** Eligibility and balances come from the engine;
  `/api/v1` is the contract between them.
- **Everything specific is tunable.** The rate tiers, limits, and caps in this
  document are the current policy defaults, versioned in `lending_policy` — not
  constants baked into code.
