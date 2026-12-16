use super::{
    evidence::Mode,
    shared::{EXPIRED, INVALID, UNAVAILABLE, binding, db},
};
use crate::api::users::shared::{E, require_user};
use crate::api::wallets::{parse_address, verify_stellar_signature};
use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitInput {
    attempt: Uuid,
    wallet_address: String,
    wallet_signature: String,
}

pub(super) fn wallet_message(attempt: Uuid, nonce: Uuid, expires: i64) -> String {
    format!(
        "PrimeLendRow identity verification\nLink this wallet to my verified account.\nAttempt: {attempt}\nNonce: {nonce}\nExpires: {expires}\nThis will not move funds."
    )
}

pub(super) fn check_message(attempt: Uuid, nonce: Uuid, expires: i64) -> String {
    format!(
        "PrimeLendRow wallet ownership check\nAttempt: {attempt}\nNonce: {nonce}\nExpires: {expires}\nThis signature only checks wallet ownership. No account changes or funds transfers."
    )
}

#[derive(Serialize)]
pub struct SubmitResult {
    activated: bool,
    message: &'static str,
}

#[derive(sqlx::FromRow)]
struct Proof {
    doc_type: String,
    doc_hash: String,
    subject_hash: String,
    wallet_nonce: Uuid,
    expires_at: i64,
}

pub async fn submit(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<SubmitInput>,
) -> Result<(StatusCode, Json<SubmitResult>), E> {
    complete(&pool, &headers, p, super::scan::mode().ok_or(UNAVAILABLE)?).await
}

pub(super) async fn complete(
    pool: &PgPool,
    headers: &HeaderMap,
    p: SubmitInput,
    mode: Mode,
) -> Result<(StatusCode, Json<SubmitResult>), E> {
    let user = require_user(pool, headers).await?;
    let key = parse_address(&p.wallet_address).map_err(|_| INVALID)?;
    if mode == Mode::Local {
        // This query cannot consume an enrollment proof. No code on this
        // branch writes a wallet, a submission, an approval or a user role.
        let (nonce, expires): (Uuid, i64) = sqlx::query_as(
            "UPDATE public.kyc_attempts SET state='spent'
             WHERE id=$1 AND user_id=$2 AND session_hash=$3 AND state='checking'
               AND wallet_nonce IS NOT NULL AND doc_hash IS NULL AND subject_hash IS NULL
               AND expires_at>$4 RETURNING wallet_nonce,expires_at",
        )
        .bind(p.attempt)
        .bind(user)
        .bind(binding(headers)?)
        .bind(Utc::now().timestamp())
        .fetch_optional(pool)
        .await
        .map_err(db)?
        .ok_or(EXPIRED)?;
        let message = check_message(p.attempt, nonce, expires);
        verify_stellar_signature(&key, &message, &p.wallet_signature).map_err(|_| INVALID)?;
        return Ok((
            StatusCode::OK,
            Json(SubmitResult {
                activated: false,
                message: "Wallet ownership confirmed. Your account remains pending and your wallet was not linked.",
            }),
        ));
    }
    let mut tx = pool.begin().await.map_err(db)?;
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM public.users WHERE id=$1 AND role IN ('Pending','User') FOR UPDATE",
    )
    .bind(user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or(EXPIRED)?;
    let now = Utc::now().timestamp();
    let proof: Proof = sqlx::query_as(
        "UPDATE public.kyc_attempts SET state='spent'
        WHERE id=$1 AND user_id=$2 AND session_hash=$3 AND state='verified' AND expires_at>$4
        RETURNING doc_type,doc_hash,subject_hash,wallet_nonce,expires_at",
    )
    .bind(p.attempt)
    .bind(user)
    .bind(binding(headers)?)
    .bind(now)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or(EXPIRED)?;
    let message = wallet_message(p.attempt, proof.wallet_nonce, proof.expires_at);
    if verify_stellar_signature(&key, &message, &p.wallet_signature).is_err() {
        tx.commit().await.map_err(db)?;
        return Err(INVALID);
    }

    // No role change can outlive a failed wallet link, duplicate identity or audit write.
    let reference: [u8; 32] = rand::random();
    sqlx::query(
        "INSERT INTO public.kyc_submissions
         (id,user_id,status,id_type,id_number_hash,subject_hash,member_reference,
          wallet_address,wallet_proven_at,liveness_passed,reviewed_at,created_at,updated_at)
         VALUES ($1,$2,'approved',$3,$4,$5,$6,$7,$8,true,$8,$8,$8)",
    )
    .bind(p.attempt)
    .bind(user)
    .bind(proof.doc_type)
    .bind(proof.doc_hash)
    .bind(proof.subject_hash)
    .bind(reference.as_slice())
    .bind(&p.wallet_address)
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    let wallet: Uuid = sqlx::query_scalar(
        "INSERT INTO public.wallets
         (user_id,address,source,status,connected_at,created_at,updated_at)
         VALUES ($1,$2,'kyc_verified','active',$3,$3,$3) RETURNING id",
    )
    .bind(user)
    .bind(&p.wallet_address)
    .bind(now)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query(
        "INSERT INTO public.wallet_audit_log(wallet_id,user_id,address,action)
         VALUES ($1,$2,$3,'connected')",
    )
    .bind(wallet)
    .bind(user)
    .bind(&p.wallet_address)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query(
        "INSERT INTO public.kyc_audit_log(submission_id,user_id,action)
         VALUES ($1,$2,'automated_approval')",
    )
    .bind(p.attempt)
    .bind(user)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query("UPDATE public.users SET role='User',updated_at=$1 WHERE id=$2")
        .bind(now)
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok((
        StatusCode::CREATED,
        Json(SubmitResult {
            activated: true,
            message: "Identity verified and wallet linked",
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_browser_scores_or_identity_fields() {
        for key in [
            "face_match_score",
            "liveness_passed",
            "id_number",
            "selfie_image",
            "identity",
            "approved",
        ] {
            let mut v = serde_json::json!({"attempt":Uuid::new_v4(),"wallet_address":"G","wallet_signature":"sig"});
            v[key] = true.into();
            assert!(serde_json::from_value::<SubmitInput>(v).is_err())
        }
    }
}
