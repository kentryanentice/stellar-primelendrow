use axum::{Extension, Json, http::HeaderMap};
use serde::Serialize;
use sqlx::PgPool;

use crate::api::users::shared::{E, require_user};

#[derive(Serialize)]
pub struct KycStatusResponse {
    verification_mode: Option<super::evidence::Mode>,
    pub enrollment_available: bool,
    registry: Option<RegistryStatus>,
    pub status: String,
    pub submitted_at: Option<i64>,
    pub reviewed_at: Option<i64>,
    /// Only ever present on the owner's own rejected submission.
    pub rejection_reason: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct RegistryStatus {
    member_hash: Option<String>,
    pending: bool,
    last_failed: bool,
    revision: i64,
    expires_at: Option<i64>,
    current: bool,
    tx_hash: Option<String>,
    contract_id: Option<String>,
    ledger: Option<i64>,
}

/// The owner's view of their latest submission. Deliberately returns no PII —
/// the client already knows what it typed, and echoing decrypted fields would
/// turn a stolen session cookie into a document leak.
pub async fn status(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
) -> Result<Json<KycStatusResponse>, E> {
    let user_id = require_user(&pool, &headers).await?;

    // A worker can confirm between reads. Return the submission and its
    // registry revision from the same snapshot, including during rollout of 058.
    let mut snapshot = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(super::shared::db)?;
    let row: Option<(String, i64, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT status, created_at, reviewed_at, rejection_reason
           FROM public.kyc_submissions
          WHERE user_id = $1
          ORDER BY created_at DESC
          LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(&mut *snapshot)
    .await
    .map_err(|e| {
        tracing::error!("DB kyc status: {e}");
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "Unable to load status",
        )
    })?;

    let registry = if sqlx::query_scalar::<_, bool>(
        "SELECT to_regclass('public.credit_identities') IS NOT NULL",
    )
    .fetch_one(&mut *snapshot)
    .await
    .map_err(super::shared::db)?
    {
        sqlx::query_as::<_, RegistryStatus>(
            "SELECT CASE WHEN revision>0 THEN encode(member_hash,'hex') END AS member_hash,
             pending,revision,expires_at,coalesce(expires_at>$2,false) AS current,
             EXISTS(SELECT 1 FROM public.identity_registry_jobs r WHERE r.member_hash=c.member_hash
                AND r.state='failed' AND r.expected_revision=c.revision) AS last_failed,
             tx_hash,contract_id,ledger FROM public.credit_identities c WHERE user_id=$1",
        )
        .bind(user_id)
        .bind(chrono::Utc::now().timestamp())
        .fetch_optional(&mut *snapshot)
        .await
        .map_err(super::shared::db)?
    } else {
        None
    };
    snapshot.commit().await.map_err(super::shared::db)?;
    let verification_mode = super::scan::mode();
    let enrollment_available = matches!(
        verification_mode,
        Some(super::evidence::Mode::Service | super::evidence::Mode::Signed)
    );
    Ok(Json(match row {
        None => KycStatusResponse {
            verification_mode,
            enrollment_available,
            registry: None,
            status: "none".into(),
            submitted_at: None,
            reviewed_at: None,
            rejection_reason: None,
        },
        Some((status, submitted_at, reviewed_at, rejection_reason)) => {
            let rejection_reason = (status == "rejected").then_some(rejection_reason).flatten();
            KycStatusResponse {
                verification_mode,
                enrollment_available,
                status,
                registry,
                submitted_at: Some(submitted_at),
                reviewed_at,
                rejection_reason,
            }
        }
    }))
}
