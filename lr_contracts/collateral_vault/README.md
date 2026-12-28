# Collateral Vault (Soroban)

Holds native XLM locked against PrimeLendRow's `xlm_collateral` loans, keyed by
the loan UUID's 16 bytes.

Two things are enforced here rather than promised:

**Every exit is gated on a recorded outcome.**

```
lock ──▶ Active ─────────────claim───────────────────▶ depositor
           ├───mark_repaid─────▶ Repaid ────release──▶ depositor
           └───mark_defaulted──▶ Defaulted ───seize──▶ treasury
```

The borrower signs two calls: `lock` puts their coins in, and `claim` brings them
home once the loan is repaid. `claim` records the repayment and returns the coins
in one transaction. It takes the depositor's signature **and** a note, signed by
the engine, that this loan owes nothing. The note covers the network, this vault
and the loan id, so it is good for no other loan or deployment.

`mark_repaid`, `mark_defaulted`, `release` and `seize` require the admin key,
which stays in the operator's wallet. Coins never leave before an outcome is
recorded, and no seizure is possible without a default recorded on-chain ahead of
it. `claim` and `release` always pay the depositor recorded at lock time; nobody
can redirect them.

**Nothing is priced at a number nobody checked.** `lock` and `seize` carry the
engine's candidate rate, and the vault measures it against a public SEP-40
price feed (Reflector) before acting. Stale feed, out-of-band quote, or a peso
rate its own legs don't support: the transaction fails. There is no unchecked
path, so the vault fails closed — no usable feed means no lock and no seizure.

The bounds are contract constants, not settings (`src/oracle.rs`):

| Constant | Value | Meaning |
| --- | --- | --- |
| `MAX_PRICE_AGE_SECS` | 900 | a feed point older than 15 min cannot price anything |
| `MAX_DEVIATION_BPS` | 500 | the quote must sit within 5% of the feed |
| `MIN_COLLATERAL_RATIO_BPS` | 10 000 | the admin can never configure below 100% cover |

The live collateral ratio (12 000 bps = 120% this sprint) and the feed address
*are* admin-settable via `configure` — the ratio is a policy parameter and
Reflector's deployment can move — but no admin can widen the staleness window
or the deviation band, and positions keep the rate and ratio they were struck
at.

## What the contract does *not* claim

The platform decides *what* to record: the admin by signing it, the engine by
signing the note. The contract makes the record unavoidable, ordered and public;
it does not judge whether a loan was really repaid or a default really happened.
Whoever holds the engine's note key could vouch for an unpaid loan, which would
let that borrower take their own coins back, and nothing more. And within the 5% band, the backend still chooses the exact number submitted — the
feed narrows that discretion rather than removing it. Only the XLM/USD leg is
checkable on-chain; the USD/PHP leg the peso rate is crossed through is
recorded but no Stellar feed can verify it. See `src/lib.rs` and `src/oracle.rs`
for the model in full.

## Test

```sh
cargo test --locked
```

Tests live in `src/test.rs` (kept out of `lib.rs`) and run against a mock
SEP-40 feed, so the refusals are exercised rather than described:
release-while-open, seize-without-recorded-default, stale feed, out-of-band
quote, under-collateralization, admin auth on every admin call, and a claim with
someone else's wallet or with a note for another loan, vault or network. One note
is a fixed example that the engine's own tests also produce, so the two sides
can't drift apart.

## Build & deploy (testnet)

Run from this contract's directory with [Stellar CLI 30](../README.md).

```sh
rustup target add wasm32v1-none
bash ../install-stellar-cli.sh
export PATH="$PWD/../target/stellar-cli/bin:$PATH"
stellar contract build --locked
LR_CONTRACT_WASM=target/wasm32v1-none/release/collateral_vault.wasm cargo test --locked

# the engine's admin identity (fund it on testnet with friendbot)
stellar keys generate lr-admin --network testnet --fund

stellar contract deploy \
  --wasm target/wasm32v1-none/release/collateral_vault.wasm \
  --source lr-admin --network testnet
# -> prints the contract id: C...

# native XLM's Stellar Asset Contract id on this network
stellar contract asset id --asset native --network testnet
```

`initialize` needs the price feed as well. Take the oracle contract id from
[Reflector's published feeds](https://reflector.network) for the network you
are on, and use the **External CEXs & DEXs** one — it quotes assets against
**USD** as `Other(Symbol)`, so `XLM`. (The Stellar DEX feed is useless here:
its base *is* XLM.) On testnet that is
`CCYOZJCOPG34LLQQ7N24YXBM7LL62R7ONMZ3G6WZAAYPB5OYKOMJRN63`.

**Ask the feed before you initialize** — `decimals` and the timestamp unit are
per-deployment facts, not standards:

```sh
stellar contract invoke --id <ORACLE> --source lr-admin --network testnet -- decimals
stellar contract invoke --id <ORACLE> --source lr-admin --network testnet \
  -- lastprice --asset '{"Other":"XLM"}'
# -> {"price":"17728982305851","timestamp":1788228900}
```

A **10-digit** timestamp is Unix seconds, so `--feed_time_divisor 1`; a
13-digit one is milliseconds, so `1000`. The testnet CEX/DEX feed above
answers in seconds, on 5-minute boundaries. Get this wrong and nothing is
mispriced — every price simply looks decades stale and every lock is refused.
A null `lastprice`, or a timestamp already older than 15 minutes, means the
feed isn't live enough to lend against right now.

```sh
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- initialize \
  --admin <LR_ADMIN_G_ADDRESS> \
  --token <NATIVE_SAC_C_ADDRESS> \
  --oracle <REFLECTOR_CONTRACT_ID> \
  --asset '{"Other":"XLM"}' \
  --feed_time_divisor 1 \
  --collateral_ratio_bps 12000
```

Check what it came up with — this is also what a reviewer reads to confirm the
authorization model against the actual deployment:

```sh
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- get_config
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- get_admin
```

**Let borrowers sign for their own returns.** Make a key for the engine and set it
as `COLLATERAL_REPAYMENT_KEY` (below). It is a secret, and it should be a new one,
not the admin's:

```sh
openssl rand -hex 32
```

On its next start the engine logs the public half. Give that to the vault, then
check it:

```sh
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- set_repayment_key --key <PUBLIC_KEY_AS_64_HEX_CHARS>
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- get_repayment_key
```

To replace a key, set the new one on the engine and call `set_repayment_key`
again. Until both match, claims are refused and no coins move.

**Replacing an earlier vault.** A vault can't be upgraded, so this is a new
deployment. Run migration 061 first; it pins every existing position to the vault
it is already in. If your earlier vault is not the default written in that file,
change it there before running it. Loans in the old vault finish there, through
the runbook below.

To follow a feed migration or recalibrate the ratio (admin only; already-locked
positions are unaffected):

```sh
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- configure --oracle <NEW_ORACLE> --asset '{"Other":"XLM"}' \
     --feed_time_divisor 1 --collateral_ratio_bps 13000
```

## Wire it to the stack

`lr_engine` (.env / env.yaml):

```
COLLATERAL_CONTRACT_ID=C...          # the deployed vault; unset = XLM loans refused
COLLATERAL_REPAYMENT_KEY=...         # SECRET, 64 hex chars; signs repayment notes.
                                     # Unset = an administrator signs every return
HORIZON_URL=https://horizon-testnet.stellar.org
XLM_PRICE_SOURCES=                   # optional: narrow the price feeds, e.g.
                                     # "coingecko,kraken,er-api". Unset = all six
                                     # (coingecko, binance, kraken, coinbase,
                                     # er-api, frankfurter). Two must agree
                                     # within 5% or issuance is refused — and at
                                     # least one CRYPTO venue must answer, since
                                     # the vault checks the XLM/USD leg and a
                                     # price it can't check is one it won't act on.
XLM_PRICE_TIMEOUT_SECS=8             # per-feed HTTP timeout, 1..30
PAYPAL_CLIENT_ID=...                 # PHP rail, both directions
PAYPAL_SECRET=...
PAYPAL_ENV=sandbox                   # "live" in production
PAYPAL_RETURN_URL=https://<engine-host>/paypal/callback
                                     # "Log in with PayPal" comes back here.
                                     # Must match a return URL registered on
                                     # the PayPal app exactly, or PayPal
                                     # refuses the redirect.
CLIENT_URL=https://primelendrow.com  # where the callback sends the member next
```

`lr_frontend` (.env, optional — these are the defaults):

```
VITE_SOROBAN_RPC_URL=https://soroban-testnet.stellar.org
VITE_STELLAR_NETWORK=testnet         # "public" for mainnet
```

The borrower's wallet calls `lock` directly (`src/functions/Lending/stellarLock.ts`),
submitting the quote the engine pinned at application time. The engine then
verifies the resulting transaction on Horizon before disbursing — it believes
the chain, never the client. `claim` works the same way
(`src/functions/Lending/stellarClaim.ts`): the engine hands over the note, the
wallet signs, and the engine records the return from the transaction's two events.

## Release / seize runbook (admin key only)

The engine queues on-chain work in `public.collateral_actions` when a loan
closes or defaults. A borrower's `claim` settles both rows of a return, so use
the repaid half below only when the borrower can't sign, or for a vault without
`claim`. **Order matters**: the outcome is recorded first, and the
contract refuses the money movement if it isn't. Execute with the admin key and
mark each row done with its transaction hash.

`loan_id` is the loan UUID with the dashes removed (16 bytes hex).

```sh
# --- repaid ---------------------------------------------------------------
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- mark_repaid --loan_id <LOAN_UUID_AS_32_HEX_CHARS>
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- release --loan_id <LOAN_UUID_AS_32_HEX_CHARS>

# --- defaulted ------------------------------------------------------------
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- mark_defaulted --loan_id <LOAN_UUID_AS_32_HEX_CHARS>
# the seizure is priced at the day's checked quote, not at issuance:
stellar contract invoke --id <CONTRACT_ID> --source lr-admin --network testnet \
  -- seize --loan_id <LOAN_UUID_AS_32_HEX_CHARS> --to <TREASURY_G_ADDRESS> \
     --quote '{"php_per_xlm_centavos":"1500","usd_per_xlm_e8":"30000000","php_per_usd_centavos":"5000"}'
```

The `Seized` event records what those coins were worth at that checked price —
the number that decides how much debt they cover before any guarantor is
charged.

## Reconciliation

`get_lock` returns the whole position — coins, recorded state and the time it
was recorded, the pinned quote, what the feed said when it was accepted, and
the ratio enforced — which is what the engine compares `public.xlm_collateral`
against, and what the public proof page renders.
