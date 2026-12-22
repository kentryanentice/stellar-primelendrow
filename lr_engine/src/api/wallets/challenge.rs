use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::disconnect::{LAST_WALLET, has_another};
use super::proof::{Action, Context, issue, session_binding};
use super::shared::parse_address;
use crate::api::users::shared::{E, require_user};

/// What the member is about to sign for.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum ChallengeInput {
    /// Add `address`, or change the public listing of an existing link.
    Link {
        address: String,
        #[serde(default)]
        publish: Option<bool>,
    },
    /// Remove one of the caller's active wallets.
    Unlink { wallet_id: Uuid },
}

#[derive(Serialize)]
pub struct ChallengeResponse {
    pub nonce: String,
    pub message: String,
    pub expires_at: i64,
}

/// Issues a one-time, short-lived challenge for one wallet action. The
/// message names the action, the address, the network, the registry, the
/// member's confirmed identity and any listing choice, and the challenge is
/// tied to the session that asked for it. `proof::redeem` rebuilds the
/// message from the stored row rather than trusting anything the client
/// echoes back.
///
/// Connection challenges cannot be used for KYC. Enrollment issues its own
/// signing message after document and biometric verification.
pub async fn challenge(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(input): Json<ChallengeInput>,
) -> Result<Json<ChallengeResponse>, E> {
    let user_id = require_user(&pool, &headers).await?;
    let session =
        session_binding(&headers).ok_or((StatusCode::UNAUTHORIZED, "Not authenticated"))?;
    let fail = |e: sqlx::Error| {
        tracing::error!("DB wallet challenge: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to start wallet verification",
        )
    };

    let (action, address, publish) = match input {
        ChallengeInput::Link { address, publish } => {
            let address = address.trim().to_string();
            parse_address(&address).map_err(|m| (StatusCode::UNPROCESSABLE_ENTITY, m))?;
            (Action::Link, address, publish)
        }
        ChallengeInput::Unlink { wallet_id } => {
            // The address comes from the caller's own active row, never
            // from the client.
            let address: Option<String> = sqlx::query_scalar(
                "SELECT address FROM public.wallets
                  WHERE id = $1 AND user_id = $2 AND status = 'active'",
            )
            .bind(wallet_id)
            .bind(user_id)
            .fetch_optional(&pool)
            .await
            .map_err(fail)?;
            let address = address.ok_or((StatusCode::NOT_FOUND, "Wallet not found"))?;
            // `disconnect` decides this under a lock. Checking here as well
            // saves the member from signing for a removal it would refuse.
            if !has_another(&pool, user_id, wallet_id).await.map_err(fail)? {
                return Err(LAST_WALLET);
            }
            (Action::Unlink, address, None)
        }
    };

    let context = Context::current(&pool, user_id, action, address, publish)
        .await
        .map_err(fail)?;
    let (message, nonce, expires_at) =
        issue(&pool, user_id, &session, &context, Utc::now().timestamp())
            .await
            .map_err(fail)?;

    Ok(Json(ChallengeResponse {
        nonce,
        message,
        expires_at,
    }))
}
