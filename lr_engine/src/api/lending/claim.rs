//! The borrower takes their own XLM home.
//!
//! POST /collateral/claim          — the engine's signed note that the loan owes
//!                                   nothing, for the vault's `claim` call.
//! POST /collateral/claim/confirm  — record what the chain did with it.
//!
//! A settled loan queues `mark_repaid` and `release` in `collateral_actions`.
//! The admin can still sign those two one by one (`admin::actions`), but the
//! borrower no longer has to wait for that: the wallet that locked the coins
//! signs `claim` once, and that one transaction is both. Same three beats as the
//! lock, for the same reason — the engine hands over what to sign, the wallet
//! signs it, and the engine believes the chain and not the caller.
//!
//! The note is the only thing standing between a borrower and the collateral of
//! a loan they have not repaid, so `due` below decides from the loan itself and
//! not only from the queue.

use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::registry;
use super::shared::db_err;
use crate::api::users::shared::{E, require_verified_user};
use crate::infra::stellar::{self, note, proof};

/// Whether the borrower can sign for a position in this vault: the engine has a
/// key to sign notes with, and the vault is the one that key was set on. Older
/// vaults have no `claim`, so their loans still go through the admin.
pub(super) fn open_for(vault: &str) -> bool {
    note::public_key().is_some() && stellar::contract_id().as_deref() == Some(vault)
}

#[derive(sqlx::FromRow)]
pub(super) struct Position {
    id: Uuid,
    wallet_address: String,
    contract_id: String,
    locked_stroops: i64,
    status: String,
    /// The loan is over, owes nothing, and its return is still waiting.
    pub(super) due: bool,
}

/// The caller's own position on this loan, and whether its return is due.
///
/// A loan that was funded has to be closed or settled with nothing outstanding.
/// One that never was has to be over: cancelled or declined after the coins were
/// already in. Either way a position with a default recorded or a seizure queued
/// is never due.
pub(super) async fn position(pool: &PgPool, user_id: Uuid, loan_id: Uuid) -> Result<Position, E> {
    sqlx::query_as(
        "SELECT c.id, c.wallet_address, c.contract_id, c.locked_stroops, c.status,
                c.status = 'locked'
                AND ((l.status IN ('closed','reconciled') AND l.principal_outstanding = 0)
                  OR (l.status IN ('cancelled','declined') AND l.disbursed_at IS NULL))
                AND EXISTS (SELECT 1 FROM public.collateral_actions a
                             WHERE a.collateral_id = c.id AND a.action = 'release' AND a.status = 'queued')
                AND NOT EXISTS (SELECT 1 FROM public.collateral_actions a
                                 WHERE a.collateral_id = c.id AND a.action IN ('mark_defaulted','seize'))
                AS due
           FROM public.xlm_collateral c JOIN public.loans l ON l.id = c.loan_id
          WHERE c.loan_id = $1 AND c.user_id = $2 AND l.borrower_id = $2",
    )
    .bind(loan_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| db_err(e, "collateral to return"))?
    .ok_or((StatusCode::NOT_FOUND, "That loan has no XLM collateral against it"))
}

#[derive(Deserialize)]
pub struct ClaimInput {
    loan_id: Uuid,
}

#[derive(Serialize)]
pub struct ClaimNote {
    pub contract_id: String,
    /// The wallet that locked, and the only one the vault accepts here.
    pub wallet_address: String,
    /// 64 bytes in hex, passed to the vault's `claim` as is.
    pub signature: String,
}

pub async fn prepare(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<ClaimInput>,
) -> Result<Json<ClaimNote>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;
    let position = position(&pool, user_id, p.loan_id).await?;
    if position.status == "released" {
        return Err((StatusCode::CONFLICT, "This XLM was already returned"));
    }
    if !position.due {
        return Err((StatusCode::CONFLICT, "This loan has to be fully repaid before its XLM can be returned"));
    }
    if !open_for(&position.contract_id) {
        return Err((StatusCode::CONFLICT, "An administrator returns the XLM on this loan"));
    }
    registry::coins_may_leave(&pool, p.loan_id).await?;
    let signature = note::sign(&position.contract_id, p.loan_id)
        .map_err(|m| (StatusCode::SERVICE_UNAVAILABLE, m))?;
    tracing::info!(%user_id, loan_id = %p.loan_id, "repayment note signed");
    Ok(Json(ClaimNote {
        contract_id: position.contract_id,
        wallet_address: position.wallet_address,
        signature,
    }))
}

#[derive(Deserialize)]
pub struct ConfirmInput {
    loan_id: Uuid,
    /// Absent when the browser that signed is gone: the engine then looks for
    /// the return in the vault's own events.
    tx_hash: Option<String>,
}

#[derive(Serialize)]
pub struct ClaimReceipt {
    pub message: &'static str,
}

const RETURNED: ClaimReceipt = ClaimReceipt {
    message: "Your XLM is back in your wallet, and the repayment is recorded on chain",
};

pub async fn confirm(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<ConfirmInput>,
) -> Result<Json<ClaimReceipt>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;
    let position = position(&pool, user_id, p.loan_id).await?;
    // A second confirm, from another tab or a retry, has nothing left to do.
    if position.status == "released" {
        return Ok(Json(RETURNED));
    }
    if !position.due {
        return Err((StatusCode::CONFLICT, "No XLM return is waiting on this loan"));
    }

    // The network first, with no database lock held across it.
    let unproven = |m| (StatusCode::UNPROCESSABLE_ENTITY, m);
    let hash = match p.tx_hash {
        Some(hash) => hash.trim().to_ascii_lowercase(),
        None => stellar::released_in(&position.contract_id, p.loan_id)
            .await
            .map_err(unproven)?
            .ok_or((StatusCode::NOT_FOUND, "No return was found on chain for this loan in the past week"))?,
    };
    let moved = stellar::verify_vault_movement(&hash, &position.contract_id)
        .await
        .map_err(unproven)?;
    if moved.stroops != position.locked_stroops || moved.to != position.wallet_address {
        return Err((StatusCode::CONFLICT, "That transaction does not match the XLM locked on this loan"));
    }
    proof::verify(
        &hash,
        &position.contract_id,
        p.loan_id,
        proof::Action::Exit { to: &moved.to, amount: moved.stroops, seizure_price: None },
    )
    .await
    .map_err(unproven)?;

    settle(&pool, position.id, &hash, moved.stroops).await?;
    tracing::info!(%user_id, loan_id = %p.loan_id, stroops = moved.stroops, "collateral return confirmed");
    Ok(Json(RETURNED))
}

/// Closes the queue for a return the chain has already shown: whatever is still
/// waiting of `mark_repaid` and `release` was done by this one transaction. The
/// admin may have recorded the repayment earlier, and that row keeps its own.
pub(super) async fn settle(
    pool: &PgPool,
    collateral_id: Uuid,
    hash: &str,
    stroops: i64,
) -> Result<(), E> {
    let mut tx = pool.begin().await.map_err(|e| db_err(e, "begin return"))?;
    let now = Utc::now().timestamp();
    let settled: Vec<String> = sqlx::query_scalar(
        "UPDATE public.collateral_actions
            SET status = 'done', tx_hash = $1, done_at = $2,
                moved_stroops = CASE WHEN action = 'release' THEN $3 END
          WHERE collateral_id = $4 AND status = 'queued' AND action IN ('mark_repaid','release')
         RETURNING action",
    )
    .bind(hash)
    .bind(now)
    .bind(stroops)
    .bind(collateral_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| {
        if e.as_database_error().is_some_and(|d| d.is_unique_violation()) {
            return (StatusCode::CONFLICT, "That transaction was already recorded for another loan");
        }
        db_err(e, "settle return")
    })?;
    // Another confirm of the same return got here first and did all of this.
    if !settled.iter().any(|action| action == "release") {
        return Ok(());
    }
    sqlx::query(
        "UPDATE public.xlm_collateral SET status = 'released', updated_at = $1
          WHERE id = $2 AND status = 'locked'",
    )
    .bind(now)
    .bind(collateral_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| db_err(e, "mark returned"))?;
    tx.commit().await.map_err(|e| db_err(e, "commit return"))
}
