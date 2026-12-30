# Loan Registry (Soroban)

A public, on-chain record of each PrimeLendRow loan. Every loan is tied to its
borrower's [credit identity](../credit_identity_registry) (the 32-byte member
hash) and, when XLM is locked, to the [vault](../collateral_vault) and wallet
that hold it. The registry does **not** move money. A loan keeps the same UUID
(16 bytes) here, in Postgres and in the vault.

Only the **admin**, the engine's Stellar account, can write. Anyone can read.

**Status:** built and tested, not deployed. The engine's loan flow writes to it
through a [queue](../../lr_engine/scripts/LOAN_REGISTRY.md), which is switched
off.

## Rules the contract enforces

The admin's signature is needed for every write, but it isn't enough to break
one of these:

- **Verified members only.** `reserve` asks the credit identity registry
  `is_verified` and refuses an unknown or expired member. Later steps don't ask,
  so an expired member can always finish repaying or settling.
- **One loan per member, until it is over.** A pending, active, defaulted or
  reopened loan blocks the next one. Only `Closed`, `Reconciled`, `Declined` and
  `Cancelled` free the member.
- **A wallet stays with its member.** Another member can't lock XLM from it
  until the loan is over **and** the vault no longer holds the coins. The vault
  is asked each time, so nobody has to report that the coins went home. A
  member's own earlier loans never block their own wallet.
- **XLM loans are paid only against real coins.** `activate` checks that the
  vault holds coins for this loan from the wallet named in the reservation.
- **Terms are pinned.** Product, principal, monthly rate (1 to 2000 bps), months
  (3 to 12) and policy version are set once.
- **A repeat changes nothing.** A loan ID works once. Payments carry the balance
  before the payment, so sending the same one again is refused.
- **Closed until the old loans are in.** See [Copying in the old loans](#copying-in-the-old-loans).

Amounts are whole centavos.

## Lifecycle

```
reserve ─▶ Pending ─ activate ─▶ Active ─ reduce_principal* ─ close ─▶ Closed
              ├─ decline ─▶ Declined  │
              └─ cancel  ─▶ Cancelled └─ mark_defaulted ─▶ Defaulted
                                                              │ reduce_principal*  (recovery)
                                                              │ reopen
                                                              ▼
                              Reconciled ◀─ reconcile ─ settle* ─ Reconciling
```

| Function | Auth | Purpose |
|---|---|---|
| `__constructor(admin, identity_registry)` | deployment | set the only writer and the registry to ask |
| `import_loan(loan_id, loan)` | admin | copy in a loan made before this contract, before `open` |
| `open(imported)` | admin | accept new loans for good; refused if the count is wrong |
| `reserve(loan_id, member_hash, terms, collateral)` | admin | take the member's one place and record a `Pending` loan |
| `activate(loan_id, disbursed_at)` | admin | the loan was paid out |
| `reduce_principal(loan_id, outstanding, amount)` | admin | a repayment, or what recovery collected after a default |
| `close(loan_id, closed_at)` | admin | end a fully repaid loan |
| `decline(loan_id)` / `cancel(loan_id)` | admin | end a pending loan |
| `mark_defaulted(loan_id, defaulted_at)` | admin | record a default |
| `reopen(loan_id, unsettled)` | admin | let the borrower settle, once recovery has covered the principal |
| `settle(loan_id, unsettled, amount)` | admin | a payment towards settling |
| `reconcile(loan_id, closed_at)` | admin | accept a default as settled |
| `get_loan(loan_id)` | open | the full record |
| `open_loan_of(member_hash)` | open | the loan that blocks this member, if any |
| `wallet_hold(wallet)` | open | the member a wallet belongs to now, and why |
| `get_config()` | open | admin, identity registry, open or not, loans copied in |

`outstanding` and `unsettled` are the balances **before** the payment.
`collateral` is `None`, or `Xlm` with the vault and wallet: required for an XLM
loan, optional for a guarantor loan, refused for a deposit loan.

## Copying in the old loans

A new contract knows no debts, so it starts closed and refuses `reserve`.

1. Send each old loan with `import_loan`, exactly as it stands: ID, member,
   terms, vault and wallet, status, balances and dates. Finished loans can be
   copied too, and should be when their coins are still in the vault.
2. Compare `get_loan` with the engine's own record.
3. Call `open` with the number of loans you meant to copy.

The engine's [copying tool](../../lr_engine/scripts/LOAN_REGISTRY.md#copying-the-old-loans)
does the first two for loans that aren't over. It doesn't copy finished ones. It
only says how many still have coins in the vault, and the engine itself keeps
their wallets from moving to another member.

A loan with missing dates, or a balance that doesn't fit its status, is refused.
So is a second open loan for one member, or a wallet another member still holds.
Verification isn't asked for: an old debt counts even when its borrower has
expired. Repayments on copied loans work before `open`. After `open`, nothing
more can be copied in.

A loan whose borrower has no member hash can't be copied, so this contract
doesn't know about it. The engine must keep refusing that borrower until the
loan is over, even if they get a hash later.

## For the engine

- Reserve first, then ask the borrower to lock the XLM. `reserve` refuses a loan
  ID the vault already knows.
- Check `is_verified` again just before paying out. `activate` records a payout
  that has already happened, so it doesn't refuse one.
- Record `activate` before giving the borrower the note that returns their XLM.
  Once the coins have left, `activate` is refused.
- The vault lets anyone lock coins against any loan ID, and a reservation makes
  the ID public. If a stranger locks first, `cancel` and reserve a new ID. Their
  coins don't count here and don't hold the borrower's wallet.
- After a timeout, read `get_loan` before sending again.

## Test

```sh
cargo test --locked
```

The tests in `src/test.rs` run against the real identity registry and vault. If
either changes in a way this contract can't read, they fail.

## Build and deploy (Testnet)

```sh
rustup target add wasm32v1-none
bash ../install-stellar-cli.sh
export PATH="$PWD/../target/stellar-cli/bin:$PATH"
stellar contract build --locked
LR_CONTRACT_WASM=target/wasm32v1-none/release/loan_registry.wasm cargo test --locked
stellar contract deploy \
  --wasm target/wasm32v1-none/release/loan_registry.wasm \
  --source <DEPLOYER> --network testnet \
  -- --admin <ENGINE_G_ADDRESS> --identity_registry <CREDIT_IDENTITY_CONTRACT_ID>
```

The constructor asks the identity registry one question, so a wrong address
fails the deployment. Neither address can be changed later.
