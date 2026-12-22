use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::Deserialize;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use super::obligations::lock_address;
use super::proof::{Action, redeem};
use super::shared::audit;
use crate::api::users::shared::{E, MessageResponse, require_verified_user};

const NOT_FOUND: E = (StatusCode::NOT_FOUND, "Wallet not found");
pub(super) const LAST_WALLET: E = (
    StatusCode::CONFLICT,
    "This is your only linked wallet — link another before removing it",
);

/// Whether `user` has an active link besides `wallet`. Renewing a
/// verification needs a signature from an active wallet, so the last one
/// stays linked until its replacement is active. A link still registering
/// may never be confirmed, so it doesn't count.
pub(super) async fn has_another<'e, X: PgExecutor<'e>>(
    executor: X,
    user: Uuid,
    wallet: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.wallets
                         WHERE user_id = $1 AND id <> $2 AND status = 'active')",
    )
    .bind(user)
    .bind(wallet)
    .fetch_one(executor)
    .await
}

#[derive(Deserialize)]
pub struct DisconnectInput {
    wallet_id: Uuid,
    nonce: String,
    /// Base64 Ed25519 signature (SEP-0053), by this wallet, over the unlink
    /// challenge issued for it.
    signature: String,
}

/// Flips a wallet to "disconnected" — never a DELETE, and never touches
/// kyc_submissions no matter which wallet this is, including the
/// KYC-anchor one. That row's wallet_address is the permanent record of
/// what was reviewed at verification time; this only ever changes what's in
/// the live `wallets` table.
///
/// Removal needs a fresh signature from the wallet being removed, over a
/// challenge issued for removing exactly this wallet in this session. A
/// session alone cannot remove a link. The only active link can't be
/// removed at all: its replacement is linked first (see `has_another`).
pub async fn disconnect(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<DisconnectInput>,
) -> Result<Json<MessageResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;
    let fail = |e: sqlx::Error| {
        tracing::error!("DB wallet disconnect: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to disconnect wallet",
        )
    };

    // The proof names the row's address, so read it first. Ownership lives
    // in the WHERE clause — wallet_id alone is never trusted.
    let address: Option<String> = sqlx::query_scalar(
        "SELECT address FROM public.wallets
          WHERE id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(p.wallet_id)
    .bind(user_id)
    .fetch_optional(&pool)
    .await
    .map_err(fail)?;
    let address = address.ok_or(NOT_FOUND)?;
    redeem(&pool, &headers, user_id, &p.nonce, Action::Unlink, &address, &p.signature).await?;
    let now = Utc::now().timestamp();

    // The change and its audit row commit together.
    let mut tx = pool.begin().await.map_err(fail)?;

    // Account first, then address — the order every claim path uses — so an
    // unlink and an XLM reservation or another member's claim on the same
    // address run one after the other. Recheck the row under its lock: a
    // concurrent removal may have committed since the proof was issued.
    sqlx::query("SELECT id FROM public.users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    let locked: Option<String> = sqlx::query_scalar(
        "SELECT address FROM public.wallets
          WHERE id = $1 AND user_id = $2 AND status = 'active' FOR UPDATE",
    )
    .bind(p.wallet_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(fail)?;
    if locked.as_deref() != Some(address.as_str()) {
        return Err(NOT_FOUND);
    }
    // Under the account lock, so two removals sent together can't each count
    // the other's wallet as the one that stays.
    if !has_another(&mut *tx, user_id, p.wallet_id).await.map_err(fail)? {
        return Err(LAST_WALLET);
    }
    lock_address(&mut tx, &address).await.map_err(fail)?;

    // Unlinking never touches loans or collateral: a position this address
    // backs keeps restricting it (see `obligations::claim`). A public link
    // leaves the public lookup at once; reconnecting needs a new choice.
    sqlx::query(
        "UPDATE public.wallets
            SET status = 'disconnected', disconnected_at = $1, updated_at = $1,
                public_since = NULL, disclosure_version = NULL
          WHERE id = $2",
    )
    .bind(now)
    .bind(p.wallet_id)
    .execute(&mut *tx)
    .await
    .map_err(fail)?;

    audit(&mut *tx, p.wallet_id, user_id, &address, "disconnected")
        .await
        .map_err(fail)?;
    tx.commit().await.map_err(fail)?;
    tracing::info!(%user_id, wallet_id = %p.wallet_id, "wallet disconnected");

    Ok(Json(MessageResponse {
        message: "Wallet disconnected",
    }))
}
