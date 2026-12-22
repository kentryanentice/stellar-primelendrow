use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::obligations::{UNAVAILABLE_ADDRESS, claim};
use super::proof::{Action, DISCLOSURE_VERSION, redeem};
use super::shared::{MAX_LABEL_LEN, audit, parse_address};
use crate::api::users::shared::{E, require_verified_user};

/// The wallet row the upsert returns: id, address, label, source, status,
/// connected_at, public.
type ConnectedRow = (Uuid, String, Option<String>, String, String, i64, bool);

#[derive(Deserialize)]
pub struct ConnectInput {
    nonce: String,
    address: String,
    /// Base64 Ed25519 signature (SEP-0053) over the link challenge message.
    signature: String,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Serialize)]
pub struct WalletResponse {
    pub id: Uuid,
    pub address: String,
    pub label: Option<String>,
    pub source: String,
    pub status: String,
    pub connected_at: i64,
    /// Whether the address is listed in the public lookup.
    pub public: bool,
}

pub async fn connect(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<ConnectInput>,
) -> Result<Json<WalletResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;

    let address = p.address.trim().to_string();
    parse_address(&address).map_err(|m| (StatusCode::UNPROCESSABLE_ENTITY, m))?;

    let label = match p.label.as_deref().map(str::trim) {
        Some(l) if !l.is_empty() => {
            if l.len() > MAX_LABEL_LEN {
                return Err((StatusCode::UNPROCESSABLE_ENTITY, "Label too long"));
            }
            Some(l.to_string())
        }
        _ => None,
    };

    // The one-time challenge is used up here whether or not the proof holds
    // (see `proof::redeem`). It must be a link proof for this exact address.
    let signed = redeem(&pool, &headers, user_id, &p.nonce, Action::Link, &address, &p.signature).await?;
    let now = Utc::now().timestamp();
    let listed_since = (signed.publish == Some(true)).then_some(now);
    let listing_version = listed_since.map(|_| DISCLOSURE_VERSION);
    let fail = |e: sqlx::Error| {
        tracing::error!("DB wallet connect: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to connect wallet",
        )
    };

    // The read, the change and its audit row commit together.
    let mut tx = pool.begin().await.map_err(fail)?;

    // Account first, then address (see `obligations`). Another member's
    // live link or unresolved loan on this address refuses the claim with
    // the same generic answer either way.
    sqlx::query("SELECT id FROM public.users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    if let Some(refusal) = claim(&mut tx, user_id, &address).await.map_err(fail)? {
        tracing::info!(%user_id, reason = refusal.as_str(), "wallet claim refused");
        return Err(UNAVAILABLE_ADDRESS);
    }

    // A repeated or double-clicked request for an address the caller already
    // holds is not another transition: return the row unchanged, no audit.
    // A signed listing choice that differs from the current one changes only
    // the listing, never the source, activation time or row count. A row
    // still registering belongs to the enrollment worker.
    if let Some(row) = own_row(&mut tx, user_id, &address).await.map_err(fail)? {
        match row.4.as_str() {
            "active" => {
                let Some(publish) = signed.publish.filter(|&p| p != row.6) else {
                    return Ok(Json(response(row)));
                };
                let row: ConnectedRow = sqlx::query_as(
                    "UPDATE public.wallets
                        SET public_since = $2, disclosure_version = $3, updated_at = $4
                      WHERE id = $1
                      RETURNING id, address, label, source, status, connected_at,
                                public_since IS NOT NULL",
                )
                .bind(row.0)
                .bind(listed_since)
                .bind(listing_version)
                .bind(now)
                .fetch_one(&mut *tx)
                .await
                .map_err(fail)?;
                let event = if publish { "published" } else { "unpublished" };
                audit(&mut *tx, row.0, user_id, &row.1, event)
                    .await
                    .map_err(fail)?;
                tx.commit().await.map_err(fail)?;
                tracing::info!(%user_id, wallet_id = %row.0, event, "wallet listing changed");
                return Ok(Json(response(row)));
            }
            "registering" => {
                return Err((
                    StatusCode::CONFLICT,
                    "This wallet is waiting for identity confirmation",
                ));
            }
            _ => {}
        }
    }

    // Upsert on (user_id, address): reconnecting an address the caller has
    // used before (and just re-proved ownership of) flips it back to active
    // instead of forking a duplicate row. Only a disconnected row is
    // reactivated. `source` is deliberately left out of the SET list, so a
    // kyc_verified anchor row stays kyc_verified through a reconnect. A
    // conflict against the *other* unique indexes (another account holds
    // this address active or registering) isn't this statement's target, so
    // it surfaces as a real unique-violation error instead of upserting.
    // The listing comes only from this proof: a reconnected address starts
    // from the new choice, private when none was signed.
    let row: Result<Option<ConnectedRow>, sqlx::Error> = sqlx::query_as(
        "INSERT INTO public.wallets
            (user_id, address, label, source, status, connected_at, created_at, updated_at,
             public_since, disclosure_version)
         VALUES ($1, $2, $3, 'user_added', 'active', $4, $4, $4, $5, $6)
         ON CONFLICT (user_id, address) DO UPDATE
            SET status = 'active',
                disconnected_at = NULL,
                label = COALESCE(EXCLUDED.label, wallets.label),
                connected_at = EXCLUDED.connected_at,
                updated_at = EXCLUDED.updated_at,
                public_since = EXCLUDED.public_since,
                disclosure_version = EXCLUDED.disclosure_version
          WHERE wallets.status = 'disconnected'
         RETURNING id, address, label, source, status, connected_at, public_since IS NOT NULL",
    )
    .bind(user_id)
    .bind(&address)
    .bind(&label)
    .bind(now)
    .bind(listed_since)
    .bind(listing_version)
    .fetch_optional(&mut *tx)
    .await;

    let row = match row {
        Ok(Some(row)) => row,
        // A concurrent request for the same new address committed first.
        // Its row is the result; this request is not another transition.
        Ok(None) => {
            let row = own_row(&mut tx, user_id, &address).await.map_err(fail)?;
            return match row {
                Some(row) if row.4 == "active" => Ok(Json(response(row))),
                _ => Err((
                    StatusCode::CONFLICT,
                    "This wallet changed during the request — refresh and try again",
                )),
            };
        }
        // The unique indexes behind the claim check.
        Err(e) if e.as_database_error().is_some_and(|d| d.is_unique_violation()) => {
            return Err(UNAVAILABLE_ADDRESS);
        }
        Err(e) => return Err(fail(e)),
    };

    audit(&mut *tx, row.0, user_id, &row.1, "connected")
        .await
        .map_err(fail)?;
    tx.commit().await.map_err(fail)?;
    tracing::info!(%user_id, wallet_id = %row.0, "wallet connected");

    Ok(Json(response(row)))
}

/// The caller's own row for `address`, locked for the rest of the transaction.
async fn own_row(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    address: &str,
) -> Result<Option<ConnectedRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, address, label, source, status, connected_at, public_since IS NOT NULL
           FROM public.wallets WHERE user_id = $1 AND address = $2 FOR UPDATE",
    )
    .bind(user_id)
    .bind(address)
    .fetch_optional(&mut **tx)
    .await
}

fn response(
    (id, address, label, source, status, connected_at, public): ConnectedRow,
) -> WalletResponse {
    WalletResponse {
        id,
        address,
        label,
        source,
        status,
        connected_at,
        public,
    }
}
