#[cfg(test)]
pub(super) mod browser_inputs;
pub(super) mod capture;
use super::{
    evidence::{Attestation, Mode, Outcome, Verifier},
    registry::{self, Policy},
    shared::*,
    submit::{check_message, wallet_message},
    testnet,
};
use crate::{
    api::users::shared::{E, require_user},
    infra::crypto,
};
use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use lr_kyc_engine::{Engine, Error, Identity};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{path::PathBuf, sync::OnceLock};
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scan {
    id_image: String,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    mode: Mode,
    attempt: Uuid,
    image_hash: [u8; 32],
    /// Quarter turns that make the ID photo upright.
    #[serde(default)]
    turns: u8,
    progress: capture::Progress,
    identity: Identity,
}

#[derive(Serialize)]
pub struct Scanned {
    paper_ephilid: bool,
    verification_mode: Mode,
    attempt: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<&'static str>,
    prompt: Option<lr_kyc_engine::Pose>,
    receipt: String,
    identity: Identity,
    expires_at: i64,
    /// Seconds left. The browser counts down from this, since a phone clock
    /// can be minutes off.
    expires_in: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verify {
    attempt: Uuid,
    receipt: String,
    id_image: String,
    captures: [String; 3],
    attestation: Option<Attestation>,
}

#[derive(Serialize)]
pub struct Verified {
    activation_eligible: bool,
    message: String,
    expires_at: i64,
    expires_in: i64,
}

// Inference is CPU intensive. Never run it on an async executor or queue
// unbounded numbers of decoded documents behind a worker.
struct Runtime {
    engine: Mutex<Engine>,
    verifier: Verifier,
    threshold: f32,
    policy: Option<Policy>,
}
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub async fn initialize(pool: &PgPool) -> Result<&'static str, &'static str> {
    let verifier = Verifier::configured()?;
    let threshold = std::env::var("KYC_FACE_THRESHOLD")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|t| (0.363..1.).contains(t))
        .ok_or("Set KYC_FACE_THRESHOLD from 0.363 up to but excluding 1")?;
    if !crypto::is_configured() {
        return Err("Check KYC_ENC_KEY");
    }
    if crypto::kyc_index(b"").is_none() {
        return Err("Check KYC_HASH_SECRET");
    }
    let policy = if verifier.mode() == Mode::Local {
        None
    } else {
        Some(Policy::configured(verifier.mode(), threshold)?)
    };
    sqlx::query("SELECT a.wallet_nonce,k.member_reference FROM public.kyc_attempts a,public.kyc_submissions k LIMIT 0")
        .execute(pool).await.map_err(|_|"Check the database connection and migration 057")?;
    if policy.is_some() {
        sqlx::query("SELECT a.document_index, c.member_hash FROM public.kyc_attempts a, public.credit_identities c LIMIT 0")
            .execute(pool).await.map_err(|_|"Apply credit identity migration 058")?;
    }
    let dir = std::env::var_os("KYC_MODEL_DIR")
        .map(PathBuf::from)
        .ok_or("Set KYC_MODEL_DIR")?;
    let mut engine = tokio::task::spawn_blocking(move || Engine::load(&dir))
        .await
        .map_err(|_| "KYC inference worker failed to start")?
        .map_err(
            |_| "Unable to load KYC models. Check KYC_MODEL_DIR and run bash scripts/kyc_models.sh",
        )?;
    if let Some(key) = std::env::var_os("KYC_EPHILID_PUBLIC_KEY") {
        let invalid = "KYC_EPHILID_PUBLIC_KEY must be a trusted Ed25519 issuer public key in hex";
        engine
            .set_ephil_key(key.to_str().ok_or(invalid)?)
            .map_err(|_| invalid)?;
        tracing::info!("Printed ePhilID PH1 signature checks enabled");
    } else {
        tracing::warn!("No ePhilID issuer key configured. PH1 fields are extraction only.");
    }
    let status = match verifier.mode() {
        Mode::Testnet => "Testnet enrollment enabled. Server checks only, no issuer verification.",
        Mode::Local => {
            "Local KYC checks ready. Wallet testing enabled. Account activation disabled."
        }
        Mode::Signed => {
            "Local KYC ready. Signed issuer and capture evidence required for activation."
        }
        Mode::Service => "KYC ready. The configured HTTPS verifier is required for activation.",
    };
    RUNTIME
        .set(Runtime {
            engine: Mutex::new(engine),
            verifier,
            threshold,
            policy,
        })
        .map_err(|_| "KYC already initialized")?;
    Ok(status)
}

pub(super) fn mode() -> Option<Mode> {
    RUNTIME.get().map(|runtime| runtime.verifier.mode())
}

pub(super) fn enrollment_policy() -> Option<&'static Policy> {
    RUNTIME.get()?.policy.as_ref()
}

pub(super) fn testnet_threshold() -> Option<f32> {
    RUNTIME
        .get()
        .filter(|r| r.verifier.mode() == Mode::Testnet)
        .map(|r| r.threshold)
}

fn reserve() -> Result<(&'static Runtime, MutexGuard<'static, Engine>), E> {
    let runtime = RUNTIME.get().ok_or(UNAVAILABLE)?;
    let worker = runtime.engine.try_lock().map_err(|_| BUSY)?;
    Ok((runtime, worker))
}

enum CheckError {
    Request(E),
    Engine(Error),
}

impl From<E> for CheckError {
    fn from(err: E) -> Self {
        Self::Request(err)
    }
}

impl From<Error> for CheckError {
    fn from(err: Error) -> Self {
        Self::Engine(err)
    }
}

async fn run<T: Send + 'static>(
    pool: &PgPool,
    id: Uuid,
    stage: &'static str,
    mut engine: MutexGuard<'static, Engine>,
    f: impl FnOnce(&mut Engine) -> Result<T, CheckError> + Send + 'static,
) -> Result<T, E> {
    match tokio::task::spawn_blocking(move || f(&mut engine))
        .await
        .map_err(|_| UNAVAILABLE)?
    {
        Ok(value) => Ok(value),
        Err(CheckError::Request(e)) => Err(e),
        Err(CheckError::Engine(err)) => {
            if let Some(reason) = testnet::reason(&err) {
                testnet::record(pool, id, stage, reason).await;
            }
            Err(failure(err))
        }
    }
}

/// Why an ID scan was refused, for the server log. Shows which IDs fail and
/// at which check. Never add a name, number, date, account or attempt here.
fn refusal(err: &Error) -> (String, &'static str) {
    match err {
        Error::Rejected(issue) => (
            format!("{:?}", issue.code),
            issue.id_type.unwrap_or("unknown"),
        ),
        other => (format!("{other:?}"), "unknown"),
    }
}

fn failure(err: Error) -> E {
    match err {
        Error::Configuration => UNAVAILABLE,
        Error::Rejected(issue) => (StatusCode::UNPROCESSABLE_ENTITY, issue.message),
        Error::Image => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Use a clear, upright photo with the entire ID visible.",
        ),
        Error::Document => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "We could not read a valid Philippine ID. Check the dates, focus and lighting.",
        ),
        Error::Face | Error::NoFace | Error::FaceMismatch | Error::FaceInconsistent => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "We could not verify one clear face. Please scan your ID again.",
        ),
        Error::Motion => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Please scan again and follow the head-turn prompts in order.",
        ),
        Error::Presentation => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "We couldn’t confirm a live face. Use even lighting and keep your full face in view, then scan again.",
        ),
    }
}

pub(super) async fn begin(
    pool: &PgPool,
    user: Uuid,
    session: &[u8],
    left: bool,
    now: i64,
) -> Result<Uuid, E> {
    let mut tx = pool.begin().await.map_err(db)?;
    // Serialize concurrent requests before counting. Even unreadable scans
    // consume an attempt, across tabs, sign-ins and application replicas.
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM public.users WHERE id=$1 AND role IN ('Pending','User') FOR UPDATE",
    )
    .bind(user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or(EXPIRED)?;
    let blocked = if mode() == Some(Mode::Local) {
        "SELECT EXISTS(SELECT 1 FROM public.kyc_submissions WHERE user_id=$1 AND status<>'rejected')"
    } else {
        "SELECT EXISTS(SELECT 1 FROM public.kyc_submissions WHERE user_id=$1 AND status<>'rejected'
                AND member_reference IS NULL)
             OR EXISTS(SELECT 1 FROM public.credit_identities WHERE user_id=$1 AND pending)"
    };
    if sqlx::query_scalar::<_, bool>(blocked)
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?
    {
        return Err((
            StatusCode::CONFLICT,
            "Verification is already submitted. Check Settings.",
        ));
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.kyc_attempts WHERE user_id=$1 AND started_at>$2",
    )
    .bind(user)
    .bind(now - 900)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if count >= 5 {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "Too many ID scans. Wait 15 minutes and try again.",
        ));
    }
    sqlx::query("UPDATE public.kyc_attempts SET state='spent' WHERE user_id=$1 AND state!='spent'")
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO public.kyc_attempts(id,user_id,session_hash,turn_left,started_at,expires_at,state)
        VALUES($1,$2,$3,$4,$5,$6,'scanning')")
        .bind(id).bind(user).bind(session).bind(left).bind(now).bind(now+300)
        .execute(&mut *tx).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(id)
}

pub async fn scan(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(input): Json<Scan>,
) -> Result<Response, E> {
    let user = require_user(&pool, &headers).await?;
    let (runtime, worker) = reserve()?;
    let left = rand::random();
    let now = Utc::now().timestamp();
    let session = binding(&headers)?;
    let attempt = begin(&pool, user, &session, left, now).await?;
    let result = run(&pool, attempt, "scan", worker, move |engine| {
        let (image, _, _) = decode_image(&input.id_image).map_err(|_| INVALID)?;
        let (identity, paper_ephilid, turns) =
            match engine.scan_with_source(&image, Utc::now().date_naive()) {
                Ok(found) => found,
                Err(err) => {
                    let (reason, id_type) = refusal(&err);
                    tracing::info!(reason, id_type, "ID scan refused");
                    return match err {
                        Error::Rejected(issue) => Ok(Err(issue)),
                        err => Err(err.into()),
                    };
                }
            };
        let payload = Receipt {
            mode: runtime.verifier.mode(),
            attempt,
            image_hash: Sha256::digest(&image).into(),
            turns,
            progress: capture::Progress::start(
                runtime.verifier.mode(),
                Utc::now().timestamp_millis(),
            ),
            identity,
        };
        let receipt = payload.seal()?;
        Ok(Ok(Scanned {
            paper_ephilid,
            verification_mode: runtime.verifier.mode(),
            attempt,
            turn: (payload.mode == Mode::Signed).then_some(if left { "left" } else { "right" }),
            prompt: payload.progress.prompt(left),
            receipt,
            identity: payload.identity,
            expires_at: now + 300,
            expires_in: now + 300 - Utc::now().timestamp(),
        }))
    })
    .await;
    if !matches!(result, Ok(Ok(_))) {
        sqlx::query(
            "UPDATE public.kyc_attempts SET state='spent' WHERE id=$1 AND state='scanning'",
        )
        .bind(attempt)
        .execute(&pool)
        .await
        .map_err(db)?;
    }
    let result = match result? {
        Ok(scan) => scan,
        Err(issue) => {
            testnet::record(&pool, attempt, "scan", "DOCUMENT_REJECTED").await;
            return Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(issue)).into_response());
        }
    };
    capture::publish_scan(
        &pool,
        attempt,
        &session,
        &result.receipt,
        &result.identity.id_type,
    )
    .await?;
    Ok(Json(result).into_response())
}

pub async fn verify(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(input): Json<Verify>,
) -> Result<Json<Verified>, E> {
    let user = require_user(&pool, &headers).await?;
    let (runtime, worker) = reserve()?;
    let attestation = input.attestation;
    let id = input.attempt;
    // Consume BEFORE inference. Failed challenges cannot be retried with different frames.
    let left = capture::claim_for(
        &pool,
        id,
        user,
        &binding(&headers)?,
        &input.receipt,
        "verify",
    )
    .await?;
    let threshold = runtime.threshold;
    let (identity, document, frames) = run(&pool, id, "verify", worker, move |engine| {
        let mode = runtime.verifier.mode();
        let receipt = Receipt::open(&input.receipt, id, mode)?;
        let (document, _, _) = decode_image(&input.id_image).map_err(|_| INVALID)?;
        if Sha256::digest(&document)[..] != receipt.image_hash {
            return Err(INVALID.into());
        }
        if receipt.identity.expiry.as_deref().is_some_and(|date| {
            date.parse::<chrono::NaiveDate>()
                .ok()
                .is_none_or(|d| d < Utc::now().date_naive())
        }) {
            return Err(INVALID.into());
        }
        let [a, b, c] = input
            .captures
            .map(|frame| decode_image(&frame).map(|v| v.0).map_err(|_| INVALID));
        let frames = [a?, b?, c?];
        receipt.progress.authorize(mode, &frames)?;
        engine.compare(
            &document,
            receipt.turns,
            &frames,
            runtime.verifier.mode().challenge(left),
            threshold,
        )?;
        Ok((receipt.identity, document, frames))
    })
    .await?;
    let outcome = runtime
        .verifier
        .check(id, left, &identity, &document, &frames, attestation)
        .await?;
    let until = identity
        .expiry
        .as_deref()
        .map(|d| {
            d.parse::<chrono::NaiveDate>()
                .ok()?
                .succ_opt()?
                .and_hms_opt(0, 0, 0)
                .map(|v| v.and_utc().timestamp())
        })
        .unwrap_or(Some(i64::MAX))
        .ok_or(INVALID)?;
    issue_wallet_challenge(
        &pool,
        id,
        &identity.id_number,
        &identity.id_type,
        outcome,
        runtime.policy.as_ref().map(|policy| (policy, until)),
    )
    .await
}

pub(super) async fn issue_wallet_challenge(
    pool: &PgPool,
    id: Uuid,
    number: &str,
    kind: &str,
    outcome: Outcome,
    policy: Option<(&Policy, i64)>,
) -> Result<Json<Verified>, E> {
    let now = Utc::now().timestamp();
    let nonce = Uuid::new_v4();
    let expires_at = policy.map_or(now + 300, |(p, end)| (now + 300).min(now + p.ttl).min(end));
    let (rows, message, activation_eligible) = match outcome {
        // No document/subject indexes, no verified state. A local check can
        // only redeem a purpose-specific, non-enrolling wallet signature.
        Outcome::Checked => {
            let rows = sqlx::query(
                "UPDATE public.kyc_attempts SET wallet_nonce=$2,expires_at=$3
                WHERE id=$1 AND state='checking' AND wallet_nonce IS NULL AND expires_at>$4",
            )
            .bind(id)
            .bind(nonce)
            .bind(expires_at)
            .bind(now)
            .execute(pool)
            .await
            .map_err(db)?;
            (rows, check_message(id, nonce, expires_at), false)
        }
        Outcome::Testnet | Outcome::Authenticated { .. } => {
            let (policy, document_until) = policy.ok_or(UNAVAILABLE)?;
            let until = document_until.min(now + policy.ttl);
            if expires_at <= now {
                return Err(EXPIRED);
            }
            let index = registry::document_index(kind, number).ok_or(UNAVAILABLE)?;
            let doc_hash = crypto::blind_index(number).ok_or(UNAVAILABLE)?;
            // Demo renewals require the same document. Never represent this
            // document-scoped reference as an issuer-authenticated person.
            let subject_hash = match outcome {
                Outcome::Testnet if policy.verifier == "testnet" => crypto::kyc_index(
                    format!("PrimeLendRow/testnet-document/v1\0{index}").as_bytes(),
                ),
                Outcome::Authenticated { subject }
                    if matches!(policy.verifier, "signed" | "service") =>
                {
                    crypto::kyc_index(format!("PrimeLendRow/person/v1\0{subject}").as_bytes())
                }
                _ => return Err(INVALID),
            }
            .ok_or(UNAVAILABLE)?;
            let rows = sqlx::query(
                "UPDATE public.kyc_attempts a SET state='verified',doc_type=$2,doc_hash=$3,
                subject_hash=$4,wallet_nonce=$5,expires_at=$6,document_index=$8,
                policy_until=$9,registry_contract=$10,verifier=$11,face_threshold=$12
                WHERE id=$1 AND state='checking'
                AND expires_at>$7 AND wallet_nonce IS NULL
                AND NOT EXISTS (SELECT 1 FROM public.kyc_submissions k
                    WHERE k.status <> 'rejected' AND (
                      (k.user_id<>a.user_id AND (k.id_number_hash=$3 OR k.subject_hash=$4))
                      OR (k.user_id=a.user_id AND k.subject_hash IS DISTINCT FROM $4)))
                AND NOT EXISTS (SELECT 1 FROM public.credit_documents d JOIN public.kyc_submissions k USING(member_hash)
                     WHERE (d.document_index=$8 OR d.legacy_index=$3) AND k.user_id<>a.user_id)",
            )
            .bind(id)
            .bind(kind)
            .bind(&doc_hash)
            .bind(subject_hash)
            .bind(nonce)
            .bind(expires_at)
            .bind(now)
            .bind(&index)
            .bind(until)
            .bind(&policy.contract)
            .bind(policy.verifier)
            .bind(policy.threshold)
            .execute(pool)
            .await
            .map_err(db)?;
            if rows.rows_affected() == 0 {
                testnet::document_conflict(pool, id, &index, &doc_hash).await;
            }
            (
                rows,
                wallet_message(id, nonce, expires_at, &policy.contract),
                true,
            )
        }
    };
    if rows.rows_affected() != 1 {
        return Err(EXPIRED);
    }
    Ok(Json(Verified {
        activation_eligible,
        message,
        expires_at,
        expires_in: expires_at - now,
    }))
}

#[test]
fn refusal_log_has_only_the_reason_and_id_type() {
    use lr_kyc_engine::{Reason, ScanIssue};
    let issue = |id_type| {
        Error::Rejected(ScanIssue {
            code: Reason::PassportChecks,
            id_type,
            message: Reason::PassportChecks.message(),
            fields_read: vec!["ID number"],
        })
    };
    assert_eq!(
        refusal(&issue(Some("passport"))),
        ("PassportChecks".into(), "passport")
    );
    assert_eq!(refusal(&issue(None)), ("PassportChecks".into(), "unknown"));
    assert_eq!(refusal(&Error::Image), ("Image".into(), "unknown"));
}
