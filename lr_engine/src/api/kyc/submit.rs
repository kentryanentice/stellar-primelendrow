use super::{
    evidence::Mode,
    registry::{self, Proof},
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

pub(super) fn wallet_message(attempt: Uuid, nonce: Uuid, expires: i64, contract: &str) -> String {
    format!(
        "PrimeLendRow identity verification\nRegister or renew my credit identity and confirm this wallet on Stellar Testnet.\nRegistry: {contract}\nAttempt: {attempt}\nNonce: {nonce}\nExpires: {expires}\nThis will not move funds."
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
    registry_pending: bool,
    message: &'static str,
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
    complete_with(pool, headers, p, mode, registry::launch()).await
}

pub(super) async fn complete_with(
    pool: &PgPool,
    headers: &HeaderMap,
    p: SubmitInput,
    mode: Mode,
    launch: impl Future<Output = Result<(), E>>,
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
                registry_pending: false,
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
    let session = binding(headers)?;
    let proof: Option<Proof> = sqlx::query_as(
        "UPDATE public.kyc_attempts SET state='spent'
        WHERE id=$1 AND user_id=$2 AND session_hash=$3 AND state='verified' AND expires_at>$4
        AND verifier=$5 AND policy_until>=expires_at AND registry_contract IS NOT NULL AND document_index IS NOT NULL
        RETURNING doc_type,doc_hash,document_index,subject_hash,wallet_nonce,expires_at,policy_until,
          registry_contract,verifier,face_threshold",
    )
    .bind(p.attempt)
    .bind(user)
    .bind(&session)
    .bind(now)
    .bind(mode.enrollment().ok_or(INVALID)?)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(proof) = proof else {
        tx.rollback().await.map_err(db)?;
        super::testnet::closed_session(pool, p.attempt, user, &session, &session, "submit").await;
        return Err(EXPIRED);
    };
    // A new API revision can receive an attempt from an older instance.
    // Never sign for a retired registry or a weaker verification policy.
    if let Some(active) = super::scan::enrollment_policy()
        && (proof.registry_contract != active.contract
            || proof.face_threshold < active.threshold
            || proof.policy_until > now + active.ttl)
    {
        return Err(EXPIRED);
    }
    let message = wallet_message(
        p.attempt,
        proof.wallet_nonce,
        proof.expires_at,
        &proof.registry_contract,
    );
    if verify_stellar_signature(&key, &message, &p.wallet_signature).is_err() {
        tx.commit().await.map_err(db)?;
        super::testnet::record(pool, p.attempt, "submit", "WALLET_SIGNATURE_INVALID").await;
        return Err(INVALID);
    }

    let pinned = proof.registry_contract.clone();
    registry::enqueue(&mut tx, user, p.attempt, &p.wallet_address, proof, now).await?;
    registry::handoff(&mut tx, &pinned, launch).await?;
    tx.commit().await.map_err(db)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SubmitResult {
            activated: false,
            registry_pending: true,
            message: "Waiting for Stellar Testnet confirmation",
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
            "activated",
            "member_hash",
            "registry_contract",
            "tx_hash",
            "ledger",
            "receipt",
            "verification_mode",
        ] {
            let mut v = serde_json::json!({"attempt":Uuid::new_v4(),"wallet_address":"G","wallet_signature":"sig"});
            v[key] = true.into();
            assert!(serde_json::from_value::<SubmitInput>(v).is_err())
        }
    }
}
