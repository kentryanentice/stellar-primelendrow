//! POST /loans/cancel — the borrower withdraws their own application.
//!
//! Only a `pending` loan can be withdrawn, and that word carries the whole
//! safety argument: a pending loan has not funded. No pesos left the pool, no
//! schedule is running, `loans_receivable` has never been touched for it. So
//! cancelling moves no money and posts no balanced pair — it hands back what
//! the application had frozen and closes the row.
//!
//! A borrower can withdraw before the first acceptance. After that, the
//! guarantor can withdraw an accepted pledge while the loan is unfunded.
//! Verified XLM stays locked until a signed return has been confirmed.
//!
//! No credit consequence. Withdrawing an application you never received money
//! for is not a thing to be marked down for, and the score moves on real
//! behaviour (D5) — a default is behaviour, changing your mind is not.

use axum::{Extension, Json, http::{HeaderMap, StatusCode}};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::ledger::{EventDraft, commit_event};
use super::lots;
use super::registry;
use super::shared::{db_err, ledger_err};
use crate::api::users::shared::{E, require_verified_user};

#[derive(Deserialize)]
pub struct CancelInput {
    loan_id: Uuid,
}

#[derive(Serialize)]
pub struct CancelResponse {
    pub loan_id: Uuid,
    /// Centavos of the borrower's own deposit that went back to withdrawable.
    pub released: i64,
    /// Invitations withdrawn — guarantors who were asked but hadn't answered.
    pub invitations_withdrawn: u64,
    pub message: &'static str,
}

pub async fn cancel(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<CancelInput>,
) -> Result<Json<CancelResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;

    let mut tx = pool.begin().await.map_err(|e| db_err(e, "begin cancel"))?;

    // The loan row serializes this against a guarantor accepting at the same
    // moment: whichever transaction takes the lock first decides, and the other
    // sees the result rather than acting on a stale read. Without it a pledge
    // could be accepted between the check below and the cancellation.
    let loan: Option<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT borrower_id, status, principal FROM public.loans
          WHERE id = $1 FOR UPDATE",
    )
    .bind(p.loan_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_err(e, "lock loan"))?;
    let (borrower_id, status, principal) =
        loan.ok_or((StatusCode::NOT_FOUND, "No such loan"))?;
    if borrower_id != user_id {
        return Err((StatusCode::NOT_FOUND, "No such loan"));
    }
    if status != "pending" {
        return Err((
            StatusCode::CONFLICT,
            "Only an application that hasn't funded yet can be cancelled",
        ));
    }

    // Keep the rule from migration 035. Only a guarantor can revoke their pledge.
    let accepted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.loan_guarantors
          WHERE loan_id = $1 AND status = 'accepted')",
    )
    .bind(p.loan_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db_err(e, "accepted pledges"))?;
    if accepted {
        return Err((
            StatusCode::CONFLICT,
            "A guarantor has accepted. They can withdraw their pledge from Lend before funding.",
        ));
    }

    // Coins in the vault leave by a signed release, never by a database write.
    let position: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, status FROM public.xlm_collateral WHERE loan_id = $1",
    )
    .bind(p.loan_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_err(e, "collateral position"))?;
    let returning_coins = position.as_ref().is_some_and(|(_, state)| state == "locked");
    if let Some((id, state)) = &position && state == "locked" {
        sqlx::query("INSERT INTO public.collateral_actions (collateral_id,action)
                     VALUES ($1,'mark_repaid'),($1,'release')")
            .bind(id).execute(&mut *tx).await.map_err(|e| db_err(e,"queue collateral return"))?;
    }
    let now = Utc::now().timestamp();

    // What the application was holding, measured before it is handed back so
    // the response can say how much moved.
    let released: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM public.deposits
          WHERE backing_loan = $1 AND badge = 'collateral'",
    )
    .bind(p.loan_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db_err(e, "frozen cover"))?;

    lots::release_loan_lots(&mut tx, p.loan_id, &["collateral"]).await?;

    // Withdrawn, not declined: the borrower took the question back before it
    // was answered, and 'declined' is the guarantor's word, not theirs (035).
    let invitations_withdrawn = sqlx::query(
        "UPDATE public.loan_guarantors SET status = 'cancelled', updated_at = $1
          WHERE loan_id = $2 AND status = 'invited'",
    )
    .bind(now)
    .bind(p.loan_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| db_err(e, "withdraw invitations"))?
    .rows_affected();

    if let Some((collateral_id, _)) = position {
        sqlx::query(
            "UPDATE public.xlm_collateral SET status = 'cancelled', updated_at = $1
              WHERE id = $2 AND status = 'pending'",
        )
        .bind(now)
        .bind(collateral_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| db_err(e, "cancel collateral position"))?;
    }

    sqlx::query(
        "UPDATE public.loans SET status = 'cancelled', closed_at = $1, updated_at = $1
          WHERE id = $2",
    )
    .bind(now)
    .bind(p.loan_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| db_err(e, "cancel loan"))?;
    registry::record(&mut tx, p.loan_id, registry::Action::Cancel).await?;

    // No postings. A pending loan never posted anything to undo — `disburse`
    // is what raises `loans_receivable`, and it never ran. The event is the
    // record that the application existed and who ended it.
    commit_event(
        &mut tx,
        EventDraft {
            kind: "loan_cancelled",
            user_id: Some(user_id),
            loan_id: Some(p.loan_id),
            deposit_id: None,
            rail_ref: None,
            payload: serde_json::json!({
                "principal": principal,
                "released": released,
                "invitations_withdrawn": invitations_withdrawn,
            }),
            actor_id: Some(user_id),
        },
        &[],
    )
    .await
    .map_err(|e| ledger_err(e, "loan_cancelled"))?;

    tx.commit().await.map_err(|e| db_err(e, "commit cancel"))?;
    tracing::info!(%user_id, loan = %p.loan_id, released, invitations_withdrawn, "loan application cancelled");

    Ok(Json(CancelResponse {
        loan_id: p.loan_id,
        released,
        invitations_withdrawn,
        message: if returning_coins {
            "Application cancelled. XLM return is awaiting vault confirmation."
        } else if released > 0 {
            "Application cancelled — your deposit is withdrawable again"
        } else {
            "Application cancelled"
        },
    }))
}
