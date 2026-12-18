//! Opt-in for the Sprint 2 demonstration only. The server and signer use the
//! same database guard before serving a request or processing a job.
use super::{registry, scan};
use lr_kyc_engine::Error;
use sqlx::PgPool;
use std::env;
use uuid::Uuid;

fn validate(
    flag: Option<&str>,
    network: Option<&str>,
    external: bool,
    live: bool,
) -> Result<bool, &'static str> {
    match flag {
        None | Some("false") => Ok(false),
        Some("true") if network != Some("testnet") => {
            Err("Set STELLAR_NETWORK=testnet explicitly for Testnet enrollment")
        }
        Some("true") if external => {
            Err("Testnet enrollment cannot be combined with signed or service verification")
        }
        Some("true") if live => {
            Err("Testnet enrollment requires sandbox payments or disabled payment rails")
        }
        Some("true") => Ok(true),
        _ => Err("KYC_TESTNET_ENROLLMENT must be true or false"),
    }
}

pub(super) fn enabled() -> Result<bool, &'static str> {
    let flag = env::var_os("KYC_TESTNET_ENROLLMENT");
    let flag = flag
        .as_deref()
        .map(|s| s.to_str().ok_or("Invalid Testnet setting"))
        .transpose()?;
    let external = [
        "KYC_VERIFIER_URL",
        "KYC_VERIFIER_TOKEN",
        "KYC_ATTESTATION_PUBLIC_KEY",
    ]
    .iter()
    .any(|key| env::var_os(key).is_some());
    let stripe = env::var("STRIPE_SECRET_KEY").unwrap_or_default();
    let live =
        (!stripe.is_empty() && !stripe.starts_with("sk_test_") && !stripe.starts_with("rk_test_"))
            || env::var("PAYPAL_ENV").is_ok_and(|v| v.eq_ignore_ascii_case("live"));
    validate(
        flag,
        env::var("STELLAR_NETWORK").ok().as_deref(),
        external,
        live,
    )
}

pub(crate) async fn check_database(pool: &PgPool) -> Result<(), &'static str> {
    let pinned = if enabled()? {
        Some(registry::contract()?)
    } else {
        None
    };
    check_binding(pool, pinned.as_deref()).await
}

pub(super) async fn check_binding(pool: &PgPool, pinned: Option<&str>) -> Result<(), &'static str> {
    let marked: bool =
        sqlx::query_scalar("SELECT to_regclass('public.kyc_testnet_registry') IS NOT NULL")
            .fetch_one(pool)
            .await
            .map_err(|_| "Cannot check KYC database isolation")?;
    if pinned.is_some() != marked {
        return Err(
            "KYC_TESTNET_ENROLLMENT and the database must match. Check the optional Testnet registry setting in migration 058",
        );
    }
    if let Some(pinned) = pinned {
        let matches: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM public.kyc_testnet_registry WHERE contract_id=$1)
              AND to_regclass('public.kyc_testnet_rejections') IS NOT NULL",
        )
        .bind(pinned)
        .fetch_one(pool)
        .await
        .map_err(|_| "Cannot check Testnet registry")?;
        if !matches {
            return Err("Testnet database belongs to a different registry");
        }
    }
    Ok(())
}

pub(super) fn reason(err: &Error) -> Option<&'static str> {
    Some(match err {
        Error::NoFace => "FACE_NOT_DETECTED",
        Error::Face => "FACE_UNUSABLE",
        Error::FaceMismatch => "FACE_MISMATCH",
        Error::FaceInconsistent => "FACE_INCONSISTENT",
        Error::Motion => "LIVENESS_FAILED",
        Error::Presentation => "PRESENTATION_REJECTED",
        Error::Document | Error::Rejected(_) => "DOCUMENT_REJECTED",
        Error::Configuration | Error::Image => return None,
    })
}

// Never derive a rejection category from request fields or error strings.
// A reporting failure cannot change the rejection into a successful check.
pub(super) async fn record(pool: &PgPool, id: Uuid, stage: &'static str, reason: &'static str) {
    let Some(threshold) = scan::testnet_threshold() else {
        return;
    };
    let result = sqlx::query(
        "INSERT INTO public.kyc_testnet_rejections
            (attempt_id,stage,reason,id_type,face_threshold,confirmed_revision,confirmed_expiry)
         SELECT a.id,$2,$3,a.doc_type,$4,c.revision,c.expires_at
         FROM public.kyc_attempts a LEFT JOIN public.credit_identities c
           ON c.user_id=a.user_id AND c.revision>0
         WHERE a.id=$1 ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(stage)
    .bind(reason)
    .bind(threshold)
    .execute(pool)
    .await;
    if result.is_err() {
        tracing::error!("Testnet rejection reporting unavailable");
    }
}

pub(super) async fn closed_session(
    pool: &PgPool,
    id: Uuid,
    user: Uuid,
    session: &[u8],
    capture: &[u8],
    stage: &'static str,
) {
    if scan::testnet_threshold().is_none() {
        return;
    }
    // Ignore unknown attempts, other sessions and invalid capture receipts.
    let state = sqlx::query_as::<_, (bool, bool)>(
        "SELECT expires_at <= $5, state='spent' OR ($6 AND state IN ('checking','verified'))
         FROM public.kyc_attempts WHERE id=$1 AND user_id=$2 AND session_hash IN ($3,$4)",
    )
    .bind(id)
    .bind(user)
    .bind(session)
    .bind(capture)
    .bind(chrono::Utc::now().timestamp())
    .bind(stage != "submit")
    .fetch_optional(pool)
    .await;
    let reason = match state {
        Ok(Some((true, _))) => "SESSION_EXPIRED",
        Ok(Some((false, true))) => "SESSION_REUSED",
        Err(_) => {
            tracing::error!("Testnet session reporting unavailable");
            return;
        }
        _ => return,
    };
    record(pool, id, stage, reason).await;
}

pub(super) async fn document_conflict(pool: &PgPool, id: Uuid, index: &str, legacy: &str) {
    if scan::testnet_threshold().is_none() {
        return;
    }
    let duplicate = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM public.kyc_attempts a
           JOIN public.kyc_submissions k ON k.user_id<>a.user_id
           LEFT JOIN public.credit_documents d USING(member_hash)
           WHERE a.id=$1 AND a.state='checking' AND a.wallet_nonce IS NULL AND a.expires_at>$4
             AND ((k.status<>'rejected' AND k.id_number_hash=$3)
               OR d.document_index=$2 OR d.legacy_index=$3))",
    )
    .bind(id)
    .bind(index)
    .bind(legacy)
    .bind(chrono::Utc::now().timestamp())
    .fetch_one(pool)
    .await;
    match duplicate {
        Ok(true) => record(pool, id, "verify", "DOCUMENT_DUPLICATE").await,
        Err(_) => tracing::error!("Testnet duplicate reporting unavailable"),
        Ok(false) => (),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_testnet_only_no_downgrade() {
        assert_eq!(validate(None, None, false, false), Ok(false));
        assert_eq!(validate(Some("false"), None, true, true), Ok(false));
        for network in [None, Some("mainnet"), Some("public"), Some("TESTNET")] {
            assert!(validate(Some("true"), network, false, false).is_err());
        }
        assert!(validate(Some("yes"), Some("testnet"), false, false).is_err());
        assert!(validate(Some("true"), Some("testnet"), true, false).is_err());
        assert!(validate(Some("true"), Some("testnet"), false, true).is_err());
        assert_eq!(
            validate(Some("true"), Some("testnet"), false, false),
            Ok(true)
        );
    }
}
