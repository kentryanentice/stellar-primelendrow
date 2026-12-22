use axum::{Extension, Json, http::HeaderMap};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::identity;
use crate::api::users::shared::{E, require_verified_user};

/// One wallet in SELECT order: id, address, label, source, status,
/// connected_at, disconnected_at, public.
type WalletRow = (Uuid, String, Option<String>, String, String, i64, Option<i64>, bool);

#[derive(Serialize)]
pub struct WalletItem {
    pub id: Uuid,
    pub address: String,
    pub label: Option<String>,
    /// "kyc_verified" | "user_added"
    pub source: String,
    /// "registering" | "active" | "disconnected"
    pub status: String,
    pub connected_at: i64,
    pub disconnected_at: Option<i64>,
    /// Whether the member chose to list this address in the public lookup.
    pub public: bool,
}

#[derive(Serialize)]
pub struct WalletsResponse {
    /// The member's confirmed public member hash (hex), resolved on the
    /// server. Every active wallet belongs to this one identity. None until
    /// the identity is confirmed in the configured registry.
    pub member_hash: Option<String>,
    pub wallets: Vec<WalletItem>,
}

/// The caller's full wallet history — active and disconnected alike, nothing
/// hidden, consistent with this codebase's audit-trail philosophy elsewhere
/// (kyc_audit_log, kyc_submissions rows surviving rejection).
pub async fn list(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
) -> Result<Json<WalletsResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;
    let fail = |e: sqlx::Error| {
        tracing::error!("DB wallets list: {e}");
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to load wallets",
        )
    };

    let rows: Vec<WalletRow> = sqlx::query_as(
        "SELECT id, address, label, source, status, connected_at, disconnected_at,
                public_since IS NOT NULL
           FROM public.wallets
          WHERE user_id = $1
          ORDER BY (source = 'kyc_verified') DESC, connected_at ASC",
    )
    .bind(user_id)
    .fetch_all(&pool)
    .await
    .map_err(fail)?;

    let member_hash = match identity::registry() {
        Some(registry) => identity::confirmed_member(&pool, user_id, &registry)
            .await
            .map_err(fail)?
            .map(hex::encode),
        None => None,
    };

    let wallets = rows
        .into_iter()
        .map(
            |(id, address, label, source, status, connected_at, disconnected_at, public)| {
                WalletItem {
                    id,
                    address,
                    label,
                    source,
                    status,
                    connected_at,
                    disconnected_at,
                    public,
                }
            },
        )
        .collect();

    Ok(Json(WalletsResponse {
        member_hash,
        wallets,
    }))
}
