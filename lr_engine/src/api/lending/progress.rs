//! POST /loans/progress — how a new application is getting on, for the page that
//! is waiting for it.
//!
//! With the loan registry on, applying doesn't pay a loan out: the contract has
//! to take it first (`registry::reservation`). Once it has, whoever completes the
//! loan pays it out, as always: the borrower by confirming their XLM, or the last
//! guarantor by accepting. A loan that needs neither, or whose reservation came
//! last, has nobody left to do that. So the borrower's page does it by asking
//! here, and `pay_reserved` does it for a borrower who has left.
//!
//! Without a registry this only reports the loan's status.

use axum::{Extension, Json, http::{HeaderMap, StatusCode}};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::registry::{self as loan_registry, Reservation, Stage};
use super::shared::{backing_complete, db_err, try_disburse};
use crate::api::kyc::registry::{self, Refusal};
use crate::api::users::shared::{E, require_verified_user};

#[derive(Deserialize)]
pub struct ProgressInput {
    loan_id: Uuid,
}

#[derive(Serialize)]
pub struct ProgressResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reservation: Option<Reservation>,
    /// The next step isn't the borrower's, so it is worth asking again soon.
    pub waiting: bool,
    /// Why the loan could be paid out and wasn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<&'static str>,
}

pub async fn progress(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<ProgressInput>,
) -> Result<Json<ProgressResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;
    let status = async || -> Result<String, E> {
        sqlx::query_scalar("SELECT status FROM public.loans WHERE id = $1 AND borrower_id = $2")
            .bind(p.loan_id)
            .bind(user_id)
            .fetch_optional(&pool)
            .await
            .map_err(|e| db_err(e, "loan progress"))?
            .ok_or((StatusCode::NOT_FOUND, "No such loan"))
    };
    let mut now = status().await?;
    let reservation = loan_registry::reservations(&pool, &[p.loan_id]).await?.remove(&p.loan_id);
    let state = reservation.as_ref().map(|r| r.state);

    let mut message = None;
    if now == "pending" && state == Some(Stage::Reserved) {
        message = pay(&pool, p.loan_id).await.err().map(|(_, reason)| reason);
        now = status().await?;
    }
    Ok(Json(ProgressResponse {
        waiting: now == "pending" && (state == Some(Stage::Waiting) || message.is_some()),
        status: now,
        reservation,
        message,
    }))
}

/// Pays a loan out if nothing is missing. Fine if something is: then somebody
/// still has to lock, accept or wait. An error means nothing is missing and the
/// payout was refused all the same.
async fn pay(pool: &PgPool, loan_id: Uuid) -> Result<(), E> {
    let failed = |e| db_err(e, "pay reserved loan");
    let mut tx = pool.begin().await.map_err(failed)?;
    let ready = backing_complete(&mut tx, loan_id).await?
        && loan_registry::reserved(&mut tx, loan_id).await?;
    tx.rollback().await.map_err(failed)?;
    if !ready {
        return Ok(());
    }
    type Loan = (Uuid, i64, i32, i16, String);
    let (borrower, ..): Loan = sqlx::query_as(LOAN).bind(loan_id).fetch_one(pool).await.map_err(failed)?;
    // Asked with no row locked, like every other call to the network.
    let check = registry::check_contract(pool, borrower).await.map_err(Refusal::borrower);

    let mut tx = pool.begin().await.map_err(failed)?;
    let (borrower, principal, rate_bps, term_months, status): Loan =
        sqlx::query_as(&format!("{LOAN} FOR UPDATE"))
            .bind(loan_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed)?;
    // Paid out, cancelled or declined in the meantime.
    if status != "pending" {
        return Ok(());
    }
    let paid = try_disburse(&mut tx, check, loan_id, borrower, principal, rate_bps, term_months).await?;
    tx.commit().await.map_err(failed)?;
    if paid {
        tracing::info!(%loan_id, principal, "reserved loan paid out");
    }
    Ok(())
}

const LOAN: &str = "SELECT borrower_id, principal, rate_bps, term_months, status
                      FROM public.loans WHERE id = $1";

/// Pays out what is reserved and complete, for borrowers who aren't on the page.
/// Only for a day: after that the loan waits until its borrower is back, rather
/// than being paid out long after they stopped expecting it.
pub(super) async fn pay_reserved(pool: &PgPool, contract: &str) -> Result<(), E> {
    let loans: Vec<Uuid> = sqlx::query_scalar(
        "SELECT l.id FROM public.loans l
           JOIN public.loan_registry_jobs j ON j.loan_id = l.id
          WHERE l.status = 'pending' AND l.created_at > $2
            AND j.contract_id = $1 AND j.step = 0 AND j.state = 'confirmed'
          ORDER BY l.created_at",
    )
    .bind(contract)
    .bind(chrono::Utc::now().timestamp() - 86_400)
    .fetch_all(pool)
    .await
    .map_err(|e| db_err(e, "reserved loans"))?;
    for loan in loans {
        if let Err((_, reason)) = pay(pool, loan).await {
            tracing::warn!(%loan, reason, "Reserved loan not paid out yet");
        }
    }
    Ok(())
}
