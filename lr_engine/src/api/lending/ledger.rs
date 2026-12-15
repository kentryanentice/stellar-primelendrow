//! The ONE writer (blueprint §3.1). Every money mutation in the codebase
//! goes through `commit_event` — there is no other path that inserts
//! ledger_events or ledger_postings, so "did we remember to balance / audit
//! / dedupe?" has exactly one answer to check.

use serde_json::Value;
use sqlx::{PgExecutor, Postgres, Transaction};
use uuid::Uuid;

/// >0 debit, <0 credit, centavos.
pub struct Posting {
    pub account: &'static str,
    pub amount: i64,
}

pub struct EventDraft {
    pub kind: &'static str,
    pub user_id: Option<Uuid>,
    pub loan_id: Option<Uuid>,
    pub deposit_id: Option<Uuid>,
    /// Some(_) only for real-money-in (a PayPal capture id, an on-chain tx
    /// hash) — the unique index makes a re-sent callback bounce off schema.
    pub rail_ref: Option<String>,
    pub payload: Value,
    pub actor_id: Option<Uuid>,
}

#[derive(Debug)]
pub enum LedgerError {
    /// The postings don't sum to zero — a logic bug, caught before the DB.
    Unbalanced(i64),
    /// This rail reference was already credited — treat as already-processed.
    DuplicateRail,
    Db(sqlx::Error),
}

/// Appends the event and its balanced postings inside the caller's
/// transaction, returning the event id. The caller updates projections in
/// the same `tx` and commits — any failure rolls the whole story back.
pub async fn commit_event(
    tx: &mut Transaction<'_, Postgres>,
    draft: EventDraft,
    postings: &[Posting],
) -> Result<i64, LedgerError> {
    // Defense in depth #1: balance in Rust before touching the DB, so a
    // logic bug fails with a clear message, not a deferred-trigger abort.
    let net: i64 = postings.iter().map(|p| p.amount).sum();
    if net != 0 {
        return Err(LedgerError::Unbalanced(net));
    }

    let event_id: i64 = match sqlx::query_scalar(
        "INSERT INTO public.ledger_events
            (kind, user_id, loan_id, deposit_id, rail_ref, payload, actor_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id",
    )
    .bind(draft.kind)
    .bind(draft.user_id)
    .bind(draft.loan_id)
    .bind(draft.deposit_id)
    .bind(&draft.rail_ref)
    .bind(&draft.payload)
    .bind(draft.actor_id)
    .fetch_one(&mut **tx)
    .await
    {
        Ok(id) => id,
        Err(e) => {
            if e.as_database_error().is_some_and(|d| d.is_unique_violation()) {
                // idx_ledger_events_rail_ref: this money already arrived once.
                return Err(LedgerError::DuplicateRail);
            }
            return Err(LedgerError::Db(e));
        }
    };

    if !postings.is_empty() {
        // Keep the entire posting set in one statement. The balance and
        // nonzero-amount checks still apply to exactly the same rows.
        let accounts: Vec<&str> = postings.iter().map(|p| p.account).collect();
        let amounts: Vec<i64> = postings.iter().map(|p| p.amount).collect();
        sqlx::query(
            "INSERT INTO public.ledger_postings (event_id, account, amount)
             SELECT $1, account, amount FROM UNNEST($2::text[], $3::bigint[]) AS p(account, amount)",
        )
        .bind(event_id)
        .bind(&accounts)
        .bind(&amounts)
        .execute(&mut **tx)
        .await
        .map_err(LedgerError::Db)?;
    }
    // Defense in depth #2: the DEFERRED trigger re-checks balance at COMMIT.
    Ok(event_id)
}

/// Cash the pool may actually commit: what it holds, less what it has already
/// promised to members and not yet sent (migration 028).
///
/// Disbursing a loan — or promising a member their withdrawal (029) — raises
/// `payout_payable` rather than lowering `cash`: the pesos really are still in
/// the platform's PayPal balance until a payout settles. Reading raw `cash`
/// after that would let the same peso fund two loans, or be lent out from
/// under a withdrawal in flight, so every liquidity decision reads THIS, never
/// `cash` alone.
/// `payout_payable` is credit-normal, so its balance is negative and adding
/// it subtracts the promise.
/// Summed in ONE query rather than two reads added together: the two accounts
/// move in the same transaction as each other, and a pair of round trips could
/// see them mid-flight.
/// Loan proceeds sitting in borrowers' balances, not yet withdrawn (050).
///
/// Proceeds are credited to the borrower as a withdrawable lot, which makes
/// them a member deposit like any other — but not one the pool may lend on.
/// The borrower can withdraw them at any moment, so lending them to someone
/// else would leave the pool unable to pay out money it has just handed over.
/// New lending nets this off `free_cash`; a withdrawal does not, because the
/// cash it reserves is exactly what the withdrawal is for.
pub async fn unwithdrawn_proceeds<'e, X: PgExecutor<'e>>(executor: X) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM public.deposits
          WHERE badge = 'available' AND origin = 'loan_proceeds'",
    )
    .fetch_one(executor)
    .await
}

/// The platform fee, lending reserve, recovery fund and payment-fee variance
/// the interest split and the rails have built up — cash the platform holds,
/// but no member's deposit and not the pool's to lend or pay out. The recovery
/// fund in particular is what absorbs a default (045); lending it out would
/// leave nothing behind the promise. Every lending and withdrawal check nets
/// it off `free_cash`, so it stays untouched until one of those pots is drawn
/// on for what it is for.
/// An uncovered loss stays visible in its ledger account. It cannot offset
/// cash held for other purposes or increase withdrawal capacity.
pub async fn retained_funds<'e, X: PgExecutor<'e>>(executor: X) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(held), 0)::BIGINT FROM (
             SELECT GREATEST(-SUM(amount), 0) AS held FROM public.ledger_postings
              WHERE account IN ('platform_earnings', 'reserve_fund', 'recovery_fund', 'payment_fee_variance')
              GROUP BY account
          ) AS balances",
    )
    .fetch_one(executor)
    .await
}

pub async fn free_cash<'e, X: PgExecutor<'e>>(executor: X) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM public.ledger_postings
          WHERE account IN ('cash', 'payout_payable')",
    )
    .fetch_one(executor)
    .await
}
