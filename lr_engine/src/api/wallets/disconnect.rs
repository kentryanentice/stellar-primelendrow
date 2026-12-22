use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::obligations::lock_address;
use super::shared::audit;
use crate::api::users::shared::{E, MessageResponse, require_verified_user};

#[derive(Deserialize)]
pub struct DisconnectInput {
    wallet_id: Uuid,
}

/// Flips a wallet to "disconnected" — never a DELETE, and never touches
/// kyc_submissions no matter which wallet this is, including the
/// KYC-anchor one. That row's wallet_address is the permanent record of
/// what was reviewed at verification time; this only ever changes what's in
/// the live `wallets` table.
pub async fn disconnect(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<DisconnectInput>,
) -> Result<Json<MessageResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;
    let now = Utc::now().timestamp();
    let fail = |e: sqlx::Error| {
        tracing::error!("DB wallet disconnect: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to disconnect wallet",
        )
    };

    // The change and its audit row commit together.
    let mut tx = pool.begin().await.map_err(fail)?;

    // Account first, then address — the order every claim path uses — so an
    // unlink and an XLM reservation or another member's claim on the same
    // address run one after the other. The row lock keeps the address fixed.
    sqlx::query("SELECT id FROM public.users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    // ownership check lives in the WHERE clause — wallet_id alone is never
    // trusted
    let address: Option<String> = sqlx::query_scalar(
        "SELECT address FROM public.wallets
          WHERE id = $1 AND user_id = $2 AND status = 'active' FOR UPDATE",
    )
    .bind(p.wallet_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(fail)?;
    let address = address.ok_or((StatusCode::NOT_FOUND, "Wallet not found"))?;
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
