# Loan registry queue

The engine keeps a queue of what the [loan registry contract](../../lr_contracts/loan_registry) has to be told about each loan. The private signer that already handles credit identities sends it. The code is in `src/api/lending/registry.rs`, `src/api/lending/registry/`, `src/api/lending/progress.rs` and `scripts/loan_registry.mjs`. `scripts/loan_import.sh` copies in the loans that are older than the contract.

**Status:** built, tested and connected to the loan flow, switched off. No old loan has been copied yet. Until `LOAN_REGISTRY_CONTRACT_ID` is set, nothing is written, read or signed, loans work as they did before, and the engine runs with or without migration 063.

## What changes for a loan when it is on

1. The member applies. The loan is saved as `pending`, any deposit is held, and the reservation goes into the queue.
2. The contract takes the loan. Only then does the page offer to lock XLM.
3. The loan is paid out once it is reserved and its XLM or pledges are in, after the usual check of the borrower's verification. If the reservation comes last, the borrower's page pays it out by asking `POST /loans/progress`. For a borrower who left the page, the API does it within a minute or so, up to a day after they applied.
4. The payout, repayments, recovery, default and settlement are written to the queue as they happen.

- **Stellar is down:** new loans wait unpaid and can be cancelled. Repaying never waits.
- **The contract refuses the loan:** the application is declined, the deposit and pledges are free again, XLM already locked is queued to go back, and the borrower is told why.
- **A pending application from before the switch:** it was never reserved, so it can't be paid out. Its borrower is asked to cancel it and apply again.
- **XLM going home or being seized:** waits until the contract has recorded the payout, because it only does that while the vault holds the coins.
- **The member's next loan:** its reservation is sent after the updates of their last one.
- **Where to see it:** once the contract has a loan, also one that was copied in, the borrower's own loan list and Operations show **Recorded on Stellar** with links to that transaction and to the contract. **Payment history** on the borrower's Pay page links each payment to its own transaction, or says **Waiting for Stellar** until it is confirmed. A payment from before the loan was on the contract has no link. The public loan pages show none of this, because the transactions lead to the borrower's credit identity.

## How an update is sent

1. The engine adds a sealed row to `loan_registry_jobs` in the same transaction that changes the loan. No payment waits for Stellar.
2. The signer checks the seal, signs the update and stores the signed transaction before sending it.
3. It looks the transaction up and compares the contract's own record with the update. Only then is the row `confirmed`.

The updates of one loan go in order, each after the one before it is confirmed. One signed transaction is on its way at a time. The API checks the queue every minute and starts the signer again for work that was left waiting.

| State | Meaning |
| --- | --- |
| `queued` | Waiting to be signed. |
| `prepared` | Signed and stored, then sent. |
| `confirmed` | On the ledger, and the contract's record agrees. |
| `refused` | The contract said no. `refusal` is its error number, listed in the contract's `Error`. |
| `dropped` | Never sent, because the contract refused the loan itself. |

## Settings

| Setting | Where | Meaning |
| --- | --- | --- |
| `LOAN_REGISTRY_CONTRACT_ID` | API and signer | Contract address of the loan registry. Leave it out to keep the queue off. Needs `CREDIT_IDENTITY_CONTRACT_ID` too. |
| `LOAN_REGISTRY_SIGNER_SECRET` | Signer only | Secret seed of the contract's admin. The API refuses to start with it. |

The admin must be a funded Testnet account of its own. The signer refuses the account that signs credit identities, because two queues on one account would use each other's sequence numbers. It also refuses a fee above 10 Testnet XLM for one update.

## Order for switching it on

1. Apply migration 063 after 062. It adds one empty table and changes nothing else. Repeating it is safe.
2. Deploy the signer image, the engine and the website, still without the new settings. An older website would offer to lock XLM too early.
3. Run `./scripts/loan_import.sh` to see which loans can be copied, and sort out the ones that can't.
4. Deploy the contract with the new account as its admin. It starts closed.
5. Give the signer job both settings, with the seed from Secret Manager. Then give the contract ID to **every** engine that uses this database, including one on your own computer. From here until step 8 new applications are declined, because the contract isn't open. Repaying goes on as usual.
6. [Copy the old loans in](#copying-the-old-loans).
7. Compare them until it says `ALL THE SAME`.
8. Open the contract with the number the comparison gives. This can't be undone.

The loans have to be copied after step 5, not before. An engine without the ID doesn't queue a payment, so the contract would keep the balance from before it.

Setting the ID before migration 063, without `KYC_HASH_SECRET`, or to something that isn't a contract address stops the engine at startup with the reason.

Don't take the ID away again once loans are on the contract. Whatever happens to a loan while it is off is never queued, so the contract would keep an old balance.

## Copying the old loans

Run these from `lr_engine/`, in this order. Each one prints what it finds and saves it in `evidence/`, which isn't committed. They use the database in `.env`, and the last two also need the contract ID there.

```sh
./scripts/loan_import.sh
./scripts/loan_import.sh queue <NUMBER>
./scripts/loan_import.sh compare
```

1. **The first only reads.** It lists the loans to copy, and the ones that can't be with the reason. It works before migration 063 and while the registry is off.
2. **`queue` puts the copies in the queue** and changes nothing else. The number has to be the one the list gives, so nothing is copied that you haven't seen. It refuses if the contract is open already, asks another credit identity contract, or if `KYC_HASH_SECRET` isn't the one the engine uses. The signer sends the copies like any other update, starting within about two minutes.
3. **`compare` only reads.** For each copied loan it prints the ID, borrower's hash, terms, vault, wallet, dates, status and balances three times: when it was queued, on the contract, and in the engine now. It ends with one of these:

| Result | Exit | Meaning |
| --- | --- | --- |
| `ALL THE SAME` | 0 | Every copy is complete, and it gives the number to open the contract with. |
| `NOT THE SAME` | 1 | It names each loan and field. Don't open the contract. |
| `NOT FINISHED` or `NOT DONE` | 2 | Updates are still being sent, or something couldn't be reached. Run it again. |

A payment that lands while `compare` runs can show up as a difference once. Run it again before looking further.

**What is copied:** loans that are `active`, `defaulted` or `reconciling`, and whose borrower has an identity hash. Each is copied under the lock on its row, so a payment is either in the copy or queued behind it, never both.

**What isn't:**

- **Applications not paid out yet.** Their borrowers cancel and apply again.
- **Loans without an identity hash.** They stay in the engine and can be repaid. The engine doesn't let their borrowers take another loan until they are over.
- **Two unfinished loans of one member, or one wallet behind two members' loans.** The contract takes one, so neither is copied until one of them is over.
- **Finished loans.** The list says how many still have XLM in the vault, because the contract won't know about those coins.

**If the contract refuses a copy,** `compare` gives the error number. The loan itself isn't affected. Fix the reason, then run `queue` again: it takes the loan as it is by then.

**If a copy is wrong,** it can't be corrected on that contract. Deploy a new one, change the ID everywhere and start again from step 6. Nothing is lost as long as the contract was never opened.

To open the contract, sign with its admin account:

```sh
stellar contract invoke --id <LOAN_REGISTRY_CONTRACT_ID> --source <ENGINE_ACCOUNT> --network testnet \
  -- open --imported <NUMBER>
```

## Checking the queue

This only reads. It lists every update that isn't confirmed.

```sh
psql -X -c "SELECT loan_id, step, action, state, refusal, attempts, to_timestamp(created_at) AS queued
  FROM public.loan_registry_jobs WHERE state <> 'confirmed' ORDER BY id"
```

- **`refused` at step 0:** the contract didn't take the loan. An application (`reserve`) was declined. An old loan (`import_loan`) goes on in the engine and can be [queued again](#copying-the-old-loans). Nothing else about that loan is sent.
- **`refused` later:** the engine and the contract disagree about the loan. The rest of its updates wait until somebody has compared `get_loan` with the engine's record. Other loans carry on.
- **`prepared` for more than six minutes:** no node could say what happened to the transaction. It is looked up again, at least once an hour, and no longer holds up other loans. Check its hash on a node whose history covers that time. Never clear the row by hand: the same update could be sent twice.
- **`queued` with many `attempts`:** the signer, its account or the RPC has a problem. Read the signer's log.

Changing a row by hand breaks its seal, and the signer won't send it.
