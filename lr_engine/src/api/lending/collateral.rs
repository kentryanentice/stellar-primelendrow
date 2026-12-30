//! POST /collateral/confirm — turn an on-chain lock into a disbursed loan.
//!
//! The client hands over nothing but its pending loan id and the hash of the
//! lock transaction it submitted. The engine re-derives the truth from
//! Horizon (infra::stellar): success, our contract, a native transfer from
//! the wallet pinned at apply time, amount >= the requirement pinned at
//! apply time. The verified stroops — not the client's claim — become the
//! recorded collateral, and the unique lock_tx_hash makes a replayed
//! confirmation bounce off the schema.

use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::ledger::{EventDraft, commit_event};
use super::registry as loan_registry;
use super::shared::{db_err, ledger_err, try_disburse};
use crate::api::kyc::registry::{self, Refusal};
use crate::api::users::shared::{E, require_verified_user};
use crate::infra::stellar::{self, proof};

#[derive(sqlx::FromRow)]
struct Pinned {
    wallet_address: String,
    contract_id: String,
    required_stroops: i64,
    status: String,
    principal_centavos: i64,
    priced_centavos_per_xlm: i64,
    priced_usd_per_xlm_e8: i64,
    priced_usd_php_centavos: i64,
    collateral_ratio_bps: i32,
    lock_tx_hash: Option<String>,
}

#[derive(Deserialize)]
pub struct ConfirmInput {
    loan_id: Uuid,
    tx_hash: String,
}

#[derive(Serialize)]
pub struct ConfirmResponse {
    pub loan_id: Uuid,
    pub status: &'static str,
    pub locked_stroops: i64,
    pub message: &'static str,
}

/// The XLM is already recorded as locked when the payout is refused, so the
/// borrower hears that first. Confirming the same lock again pays the loan out
/// once the check passes, and cancelling returns the coins.
fn after_the_lock(refusal: Refusal) -> E {
    let message = match refusal {
        Refusal::Unconfirmed => "Your XLM is locked and safe, but your identity isn't confirmed on the contract yet. Confirm this loan again later, or cancel it to get your XLM back.",
        Refusal::Expired => "Your XLM is locked and safe, but your verification has expired. Renew it, then confirm this loan again.",
        Refusal::Unavailable => "Your XLM is locked and safe, but we can't check your verification right now. Please confirm this loan again in a few minutes.",
    };
    (refusal.borrower().0, message)
}

pub async fn confirm(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<ConfirmInput>,
) -> Result<Json<ConfirmResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;

    // Read the pinned expectations WITHOUT locks first: the Horizon
    // round-trip must never hold row locks open (blueprint §3.3).
    let pinned: Pinned = sqlx::query_as(
        "SELECT c.* FROM public.xlm_collateral c JOIN public.loans l ON l.id = c.loan_id
          WHERE c.loan_id = $1 AND l.borrower_id = $2 AND c.user_id = $2",
    )
    .bind(p.loan_id)
    .bind(user_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| db_err(e, "collateral lookup"))?
    .ok_or((StatusCode::NOT_FOUND, "No collateral loan found"))?;
    let wallet_address = pinned.wallet_address;
    let mut contract = pinned.contract_id;
    let required_stroops = pinned.required_stroops;
    let hash = p.tx_hash.trim().to_ascii_lowercase();
    let retry = pinned.status == "locked"
        && pinned
            .lock_tx_hash
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case(&hash));
    if !retry && !matches!(pinned.status.as_str(), "pending" | "cancelled") {
        return Err((
            StatusCode::CONFLICT,
            "Check the existing collateral record before continuing",
        ));
    }
    let mut found = stellar::verify_collateral_lock(&hash, &wallet_address, &contract).await;
    // When the deployment moves to a new vault, a page that was already open can
    // send an older application's coins to the new one. They are just as safe
    // there, so the position follows them instead of losing sight of them.
    if let (Err(_), false, Some(current)) = (&found, retry, stellar::contract_id())
        && current != contract
        && let Ok(stroops) =
            stellar::verify_collateral_lock(&hash, &wallet_address, &current).await
    {
        found = Ok(stroops);
        contract = current;
    }
    let locked_stroops = found.map_err(|m| (StatusCode::UNPROCESSABLE_ENTITY, m))?;
    if locked_stroops < required_stroops {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "The locked amount is below the required collateral",
        ));
    }
    proof::verify(
        &hash,
        &contract,
        p.loan_id,
        proof::Action::Lock(proof::Position {
            wallet: &wallet_address,
            amount: locked_stroops,
            principal: pinned.principal_centavos,
            price: pinned.priced_centavos_per_xlm,
            usd_xlm: pinned.priced_usd_per_xlm_e8,
            php_usd: pinned.priced_usd_php_centavos,
            ratio: pinned.collateral_ratio_bps,
        }),
    )
    .await
    .map_err(|m| (StatusCode::UNPROCESSABLE_ENTITY, m))?;

    let mut tx = pool.begin().await.map_err(|e| db_err(e, "begin confirm"))?;

    // Now the locks, and a re-check of everything the unlocked read saw —
    // the state may have moved while we talked to Horizon.
    let loan: Option<(Uuid, i64, i32, i16, String)> = sqlx::query_as(
        "SELECT borrower_id, principal, rate_bps, term_months, status
           FROM public.loans WHERE id = $1 FOR UPDATE",
    )
    .bind(p.loan_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| db_err(e, "lock loan"))?;
    let (borrower_id, principal, rate_bps, term_months, loan_status) =
        loan.ok_or((StatusCode::NOT_FOUND, "No pending collateral loan found"))?;
    let cancelled = matches!(loan_status.as_str(), "cancelled" | "declined");
    if borrower_id != user_id
        || !(cancelled || loan_status == "pending" || (retry && loan_status == "active"))
    {
        return Err((StatusCode::CONFLICT, "This loan is not awaiting collateral"));
    }
    // Record the lock under the same address lock every wallet claim takes,
    // so a claim by another member sees this position or finishes first.
    // The position keeps its original address either way.
    crate::api::wallets::lock_address(&mut tx, &wallet_address)
        .await
        .map_err(|e| db_err(e, "lock collateral address"))?;

    // One tx hash credits one position, ever (unique index) — a replayed
    // confirm, or the same lock pointed at two loans, stops here.
    // locked_at is written once and never moved again: `updated_at` shifts on
    // release or seizure, so without it the custody record would lose the one
    // date it exists to show (027).
    if !retry {
        let updated = sqlx::query(
            "UPDATE public.xlm_collateral
            SET locked_stroops = $1, lock_tx_hash = $2, status = 'locked',
                locked_at = $3, updated_at = $3, contract_id = $5
          WHERE loan_id = $4 AND status IN ('pending','cancelled')",
        )
        .bind(locked_stroops)
        .bind(&hash)
        .bind(Utc::now().timestamp())
        .bind(p.loan_id)
        .bind(&contract)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            if e.as_database_error()
                .is_some_and(|d| d.is_unique_violation())
            {
                return (
                    StatusCode::CONFLICT,
                    "That lock transaction was already used",
                );
            }
            db_err(e, "confirm collateral")
        })?;
        if updated.rows_affected() == 0 {
            return Err((
                StatusCode::CONFLICT,
                "This loan's collateral is already settled",
            ));
        }

        commit_event(
            &mut tx,
            EventDraft {
                kind: "collateral_locked",
                user_id: Some(user_id),
                loan_id: Some(p.loan_id),
                deposit_id: None,
                // The chain reference is the rail_ref: on-chain money-in is
                // idempotent by schema exactly like PayPal captures.
                rail_ref: Some(format!("stellar:{hash}")),
                payload: serde_json::json!({
                    "stroops": locked_stroops, "required": required_stroops,
                    "wallet": wallet_address
                }),
                actor_id: Some(user_id),
            },
            &[],
        )
        .await
        .map_err(|e| ledger_err(e, "collateral_locked"))?;

        if cancelled {
            // A wallet submission may have won a race with cancellation.
            sqlx::query(
                "INSERT INTO public.collateral_actions (collateral_id, action)
            SELECT c.id, step.action FROM public.xlm_collateral c
            CROSS JOIN (VALUES (1,'mark_repaid'),(2,'release')) step(n, action)
            WHERE c.loan_id=$1 ORDER BY step.n",
            )
            .bind(p.loan_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| db_err(e, "queue late lock return"))?;
        }
    }
    // Commit the observed chain fact even when there is no cash to fund.
    tx.commit().await.map_err(|e| db_err(e, "commit custody"))?;
    if cancelled {
        return Ok(Json(ConfirmResponse {
            loan_id: p.loan_id,
            status: "cancelled",
            locked_stroops,
            message: "Application closed. Your XLM is safe in the vault and ready to be returned.",
        }));
    }
    // Asked with no row locked, and only for a loan still to be paid out:
    // confirming one that already was must not depend on it.
    let check = if loan_status == "pending" {
        registry::check_contract(&pool, user_id).await
    } else {
        Err(Refusal::Unavailable)
    };
    let mut tx = pool.begin().await.map_err(|e| db_err(e, "begin funding"))?;
    let current: String =
        sqlx::query_scalar("SELECT status FROM public.loans WHERE id=$1 FOR UPDATE")
            .bind(p.loan_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| db_err(e, "lock funding"))?;
    let funded = match current.as_str() {
        "active" => true,
        "pending" => {
            try_disburse(
                &mut tx,
                check.map_err(after_the_lock),
                p.loan_id,
                user_id,
                principal,
                rate_bps,
                term_months,
            )
            .await?
        }
        _ => {
            return Err((
                StatusCode::CONFLICT,
                "Application closed. Check the collateral record.",
            ));
        }
    };
    let reserved = funded || loan_registry::reserved(&mut tx, p.loan_id).await?;
    tx.commit().await.map_err(|e| db_err(e, "commit funding"))?;
    tracing::info!(%user_id, loan_id = %p.loan_id, locked_stroops, funded, "collateral confirmed");

    Ok(Json(ConfirmResponse {
        loan_id: p.loan_id,
        status: if funded { "active" } else { "pending" },
        locked_stroops,
        message: if funded {
            "Collateral verified on-chain — your loan has been disbursed"
        } else if !reserved {
            "Collateral verified on-chain — your loan can be paid out once it's reserved on Stellar"
        } else {
            "Collateral verified on-chain — your loan disburses once your guarantors have accepted"
        },
    }))
}
