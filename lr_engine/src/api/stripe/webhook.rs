//! Verified Stripe notifications. Claims are durable before acknowledgement.
//! Both return and webhook use the same intent and posting transactions.
//! Transient handling failures must stay retryable.

use axum::{
    Extension,
    body::Bytes,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::Deserialize;
use sqlx::PgPool;

/// How stale a signature may be. Stripe's own recommendation, and the thing
/// that stops a captured request being replayed indefinitely.
const TOLERANCE_SECS: i64 = 300;

#[derive(Deserialize)]
struct Event {
    #[serde(default)]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    data: EventData,
}

#[derive(Deserialize, Default)]
struct EventData {
    #[serde(default)]
    object: EventObject,
}

/// Only the fields the two handled events need. Everything else Stripe sends
/// is ignored by construction rather than by filtering.
#[derive(Deserialize, Default)]
struct EventObject {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    payouts_enabled: Option<bool>,
    #[serde(default)]
    details_submitted: Option<bool>,
    /// checkout.session.completed: the member the session was created for.
    #[serde(default)]
    client_reference_id: Option<String>,
    #[serde(default)]
    metadata: SessionMetadata,
}

/// What `create_checkout_session` stamped on, so this endpoint can tell a pool
/// deposit from a loan repayment. A session without it predates the stamping
/// and is left to the redirect rather than guessed at.
#[derive(Deserialize, Default)]
struct SessionMetadata {
    #[serde(default)]
    purpose: Option<String>,
}

pub async fn handle(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    // Bytes, not Json: the signature covers the raw body Stripe sent, and
    // re-serializing parsed JSON produces different bytes that will never
    // verify. This extractor must stay as it is.
    body: Bytes,
) -> StatusCode {
    let Some(secret) = crate::infra::stripe::webhook_secret() else {
        tracing::warn!("stripe webhook received but STRIPE_WEBHOOK_SECRET is not set — refused");
        return StatusCode::SERVICE_UNAVAILABLE;
    };

    let signature = headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();

    if !crate::infra::stripe::verify_webhook(
        &body,
        signature,
        &secret,
        Utc::now().timestamp(),
        TOLERANCE_SECS,
    ) {
        tracing::warn!("stripe webhook signature rejected");
        return StatusCode::UNAUTHORIZED;
    }

    let event: Event = match serde_json::from_slice(&body) {
        Ok(event) => event,
        Err(e) => {
            tracing::error!("stripe webhook decode: {e}");
            return StatusCode::BAD_REQUEST;
        }
    };

    if let Err(e) = dispatch(&pool, &event).await {
        tracing::error!(event = %event.id, kind = %event.kind, "stripe webhook handling failed: {e}");
        return StatusCode::SERVICE_UNAVAILABLE;
    }

    StatusCode::OK
}

async fn dispatch(pool: &PgPool, event: &Event) -> Result<(), sqlx::Error> {
    match event.kind.as_str() {
        "checkout.session.completed" | "checkout.session.async_payment_succeeded" => {
            use crate::api::lending::{
                self,
                intents::{self, Claim},
            };
            let obj = &event.data.object;
            let Some(session) = obj.id.as_deref() else {
                return Ok(());
            };
            let Some(user) = obj.client_reference_id.as_deref() else {
                return Ok(());
            };
            let Ok(owner) = user.parse::<uuid::Uuid>() else {
                return Ok(());
            };
            let purpose = obj.metadata.purpose.as_deref().unwrap_or("");
            if !matches!(purpose, "repay" | "deposit") {
                return Ok(());
            }
            let payment = lending::rails_ref_for_session(session);
            let retry = |message: &'static str| sqlx::Error::Protocol(message.to_owned());
            let claim = match intents::claim(pool, owner, &payment, purpose).await {
                Ok(c) => c,
                // Another handler already owns the durable intent. Recovery
                // will check a capture left unfinished even after a crash.
                Err((StatusCode::CONFLICT, _)) => return Ok(()),
                Err((_, message)) => return Err(retry(message)),
            };
            if matches!(claim, Claim::Posted(_)) {
                return Ok(());
            }
            let captured = crate::infra::stripe::capture_session(session, user)
                .await
                .map_err(retry)?;
            let claimed = match claim {
                Claim::Posted(_) => return Ok(()),
                Claim::Proceed(claimed) => claimed,
                Claim::Stale(stale) => {
                    let (status, msg) = intents::refund(
                        pool,
                        &stale,
                        &captured.capture_id,
                        "stale Stripe checkout",
                    )
                    .await;
                    if status.is_server_error() {
                        return Err(retry(msg));
                    }
                    return Ok(());
                }
            };
            let result = if let Some(loan) = claimed.loan_id {
                let rules = lending::policy::active(pool)
                    .await
                    .map_err(|(_, msg)| retry(msg))?;
                lending::repay::apply_captured(
                    pool, &rules, owner, loan, &claimed, "stripe", &captured,
                )
                .await
                .map(|_| ())
            } else {
                let captured = lending::Captured {
                    rail: "stripe",
                    payment: captured,
                };
                lending::credit_deposit(pool, owner, &claimed, captured)
                    .await
                    .map(|_| ())
            };
            if let Err((status, message)) = result
                && status != StatusCode::CONFLICT
            {
                return Err(retry(message));
            }
        }
        "account.updated" => {
            let Some(account_id) = event.data.object.id.as_deref() else {
                return Ok(());
            };
            let payouts_enabled = event.data.object.payouts_enabled.unwrap_or(false);
            let details_submitted = event.data.object.details_submitted.unwrap_or(false);
            let email = event.data.object.email.clone().unwrap_or_default();

            // Scoped to a row we already know about. An account.updated for an
            // account this engine never created is not ours to act on.
            let updated = sqlx::query(
                "UPDATE public.stripe_accounts
                    SET email = CASE WHEN $1 = '' THEN email ELSE $1 END,
                        payouts_enabled = $2,
                        details_submitted = $3,
                        updated_at = $4
                  WHERE account_id = $5",
            )
            .bind(&email)
            .bind(payouts_enabled)
            .bind(details_submitted)
            .bind(Utc::now().timestamp())
            .bind(account_id)
            .execute(pool)
            .await?;

            if updated.rows_affected() > 0 {
                tracing::info!(account_id, payouts_enabled, "stripe account updated");
            }
        }
        "transfer.reversed" => {
            let Some(transfer_id) = event.data.object.id.as_deref() else {
                return Ok(());
            };
            // The money is ours again and the member is still owed it, so the
            // payable stays exactly where it is — the same reading
            // `infra::payouts` applies to a returned PayPal payout. They can
            // ask again.
            //
            // Only a payout that hasn't settled is moved: a reversal arriving
            // after `paid` needs a human, because the books have already been
            // posted and unposting them is not a thing a webhook should do.
            let updated = sqlx::query(
                "UPDATE public.payouts
                    SET status = 'returned',
                        last_error = 'The transfer was reversed'
                  WHERE provider = 'stripe'
                    AND batch_id = $1
                    AND status IN ('sent', 'unclaimed')",
            )
            .bind(transfer_id)
            .execute(pool)
            .await?;

            if updated.rows_affected() > 0 {
                tracing::warn!(transfer_id, "stripe transfer reversed");
            } else {
                tracing::warn!(
                    transfer_id,
                    "stripe transfer reversed after settlement — needs review"
                );
            }
        }
        // Everything else is Stripe keeping us informed about things the
        // engine reads directly when it needs them.
        _ => {}
    }
    Ok(())
}
