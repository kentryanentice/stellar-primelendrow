//! Only authenticated server evidence and a consumed wallet challenge reach this module.
//! The isolated signer receives a private authenticated decision. Only the public
//! digests, revision and timestamps go into the Soroban invocation.
mod dispatch;
mod worker;
#[cfg(test)]
pub(super) use dispatch::resume;
pub(crate) use dispatch::{handoff, launch, spawn_recovery};
pub(crate) use worker::{Work, call_signer, envelope_hash, run};
#[cfg(test)]
pub(super) use worker::{Job, confirm, simulated_step, unresolved_step};

use super::{
    evidence::Mode,
    shared::{EXPIRED, INVALID, UNAVAILABLE, db},
};
use crate::{
    api::{users::shared::E, wallets},
    infra::{crypto, stellar::identity},
};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use std::env;
use uuid::Uuid;

pub(super) struct Policy {
    pub contract: String,
    pub verifier: &'static str,
    pub threshold: f32,
    pub ttl: i64,
}

pub(crate) fn contract() -> Result<String, &'static str> {
    if !matches!(
        env::var("STELLAR_NETWORK").as_deref(),
        Ok("testnet") | Err(env::VarError::NotPresent)
    ) {
        return Err("Credit identity issuance is Testnet only");
    }
    env::var("CREDIT_IDENTITY_CONTRACT_ID")
        .ok()
        .filter(|s| s.parse::<stellar_strkey::Contract>().is_ok())
        .ok_or("Set CREDIT_IDENTITY_CONTRACT_ID to the Testnet registry")
}

// Keep repayment and history available after expiry. Only new obligations
// and funding use this gate. A previously confirmed receipt survives a failed renewal.
pub(crate) async fn require_current(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
) -> Result<(), E> {
    let allowed = if env::var_os("CREDIT_IDENTITY_CONTRACT_ID").is_none() {
        // Preserve pre-registry manual accounts only on deployments without the registry.
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.kyc_submissions
            WHERE user_id=$1 AND status='approved' AND member_reference IS NULL)",
        )
        .bind(user)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?
    } else {
        let pinned = contract().map_err(|_| UNAVAILABLE)?;
        current_at(tx, user, &pinned, chrono::Utc::now().timestamp()).await?
    };
    if allowed {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            "Current credit identity verification required",
        ))
    }
}

/// Why a member can't take a loan, or be paid one, right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// There is no confirmed result for this member on the contract.
    Unconfirmed,
    Expired,
    /// Nobody could say, which is never taken as a yes.
    Unavailable,
}

impl Refusal {
    /// What the borrower is told.
    pub(crate) fn borrower(self) -> E {
        match self {
            Self::Unconfirmed => (
                StatusCode::FORBIDDEN,
                "Your identity isn't confirmed on the contract yet.",
            ),
            Self::Expired => (
                StatusCode::FORBIDDEN,
                "Your verification has expired. Renew it before borrowing.",
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "We can't check your verification right now. Please try again.",
            ),
        }
    }
}

/// The credit identity contract's yes for one member. Only `check_contract`
/// makes one, so nothing can pay out a loan without having asked.
pub(crate) struct ContractCheck {
    user: Uuid,
    /// Nothing on a deployment without the registry.
    answer: Option<serde_json::Value>,
}

impl ContractCheck {
    pub(crate) fn is_for(&self, user: Uuid) -> bool {
        self.user == user
    }

    /// Which contract said yes, when, and at which ledger, for the loan's own
    /// history. Never published.
    pub(crate) fn evidence(&self) -> Option<&serde_json::Value> {
        self.answer.as_ref()
    }
}

/// Ask the contract itself whether `user` is verified, before a new loan and
/// again before its payout. This is in addition to `require_current`, never
/// instead of it: both have to agree. It talks to the network, so it comes
/// before the transaction that acts on the answer.
pub(crate) async fn check_contract(pool: &PgPool, user: Uuid) -> Result<ContractCheck, Refusal> {
    if env::var_os("CREDIT_IDENTITY_CONTRACT_ID").is_none() {
        return Ok(ContractCheck { user, answer: None });
    }
    let unavailable = |reason: &str| {
        tracing::error!(%user, reason, "Credit identity contract check failed");
        Refusal::Unavailable
    };
    let contract = contract().map_err(unavailable)?;
    let known: Option<(Vec<u8>, i64, i64)> = sqlx::query_as(
        "SELECT c.member_hash, c.expires_at, c.ledger FROM public.credit_identities c
        JOIN public.kyc_submissions k ON k.id=c.submission_id
        WHERE c.user_id=$1 AND k.status='approved' AND c.contract_id=$2 AND c.revision>0",
    )
    .bind(user)
    .bind(&contract)
    .fetch_optional(pool)
    .await
    .map_err(|e| unavailable(&e.to_string()))?;
    let (member, expires_at, confirmed_at) = known.ok_or(Refusal::Unconfirmed)?;
    let now = chrono::Utc::now().timestamp();
    if expires_at <= now {
        return Err(Refusal::Expired);
    }
    let said = identity::status(&contract, &member).await.map_err(unavailable)?;
    // A node that hasn't reached the confirmed result yet can't speak for it.
    if i64::from(said.ledger) < confirmed_at {
        return Err(unavailable("Node is behind the confirmed result"));
    }
    match said.status {
        identity::Status::Verified => Ok(ContractCheck {
            user,
            answer: Some(serde_json::json!({
                "contract": contract, "status": "verified",
                "ledger": said.ledger, "checked_at": now
            })),
        }),
        identity::Status::Expired => Err(Refusal::Expired),
        identity::Status::Unknown => {
            tracing::error!(%user, "Credit identity contract doesn't know a confirmed member");
            Err(Refusal::Unconfirmed)
        }
    }
}

pub(super) async fn current_at(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    pinned: &str,
    now: i64,
) -> Result<bool, E> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.credit_identities c
        JOIN public.kyc_submissions k ON k.id=c.submission_id
        WHERE c.user_id=$1 AND k.status='approved' AND c.contract_id=$2 AND c.revision>0 AND c.expires_at>$3)")
        .bind(user).bind(pinned).bind(now).fetch_one(&mut **tx).await.map_err(db)
}

impl Policy {
    pub(super) fn configured(mode: Mode, threshold: f32) -> Result<Self, &'static str> {
        dispatch::configured()?;
        let ttl = env::var("KYC_VERIFICATION_TTL_SECONDS")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|v| *v > 0 && *v <= i64::from(u32::MAX))
            .ok_or("Set a positive KYC_VERIFICATION_TTL_SECONDS")?;
        Ok(Self {
            contract: contract()?,
            verifier: mode.enrollment().ok_or("Enrollment policy required")?,
            ttl,
            threshold,
        })
    }
}

pub(super) fn document_index(kind: &str, number: &str) -> Option<String> {
    let (issuer, code) = match kind {
        "passport" => ("PHL-DFA", "PASSPORT"),
        "philsys" => ("PHL-PSA", "PHILID"),
        "drivers-license" => ("PHL-LTO", "DRIVERS_LICENSE"),
        _ => return None,
    };
    let normalized: String = number
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if normalized.is_empty() {
        return None;
    }
    crypto::kyc_index(
        format!("PrimeLendRow/document/v1\0{issuer}\0{code}\0{normalized}").as_bytes(),
    )
}

#[derive(sqlx::FromRow)]
pub(super) struct Proof {
    pub doc_type: String,
    pub doc_hash: String,
    pub document_index: String,
    pub subject_hash: String,
    pub wallet_nonce: Uuid,
    pub expires_at: i64,
    pub policy_until: i64,
    pub registry_contract: String,
    pub verifier: String,
    pub face_threshold: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    policy: u32,
    verifier: String,
    doc_type: String,
    face_threshold: f32,
    id_checked: bool,
    liveness: bool,
    face_match: bool,
    wallet_proven: bool,
    user: Uuid,
    wallet: String,
    attempt: Uuid,
    invocation: Invocation,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Invocation {
    network: String,
    contract: String,
    member_hash: String,
    session_hash: String,
    expected_revision: i64,
    verified_at: i64,
    valid_until: i64,
    expires_at: i64,
}

fn session_hash(attempt: Uuid) -> String {
    hex::encode(
        Sha256::new()
            .chain_update(b"PrimeLendRow/session/v1")
            .chain_update(attempt.as_bytes())
            .finalize(),
    )
}

fn receipt_mac(receipt: &str) -> Option<String> {
    crypto::kyc_index(format!("PrimeLendRow/verification-receipt/v1\0{receipt}").as_bytes())
}

/// Whether this process seals with the secret the last confirmed identity was
/// sealed with. Something sealed with another one is never signed. True when
/// there is nothing to compare with.
pub(crate) async fn same_secret(pool: &PgPool) -> Result<bool, &'static str> {
    let last: Option<(String, String)> = sqlx::query_as(
        "SELECT receipt, receipt_mac FROM public.identity_registry_jobs
          WHERE state='confirmed' ORDER BY ledger DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|_| "Cannot check KYC_HASH_SECRET")?;
    Ok(last.is_none_or(|(receipt, mac)| receipt_mac(&receipt) == Some(mac)))
}

#[derive(sqlx::FromRow)]
struct Member {
    submission_id: Uuid,
    member_hash: Vec<u8>,
    contract_id: Option<String>,
    revision: i64,
    expires_at: Option<i64>,
    pending: bool,
    subject_hash: String,
    status: String,
    wallet_address: String,
}

pub(super) async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    attempt: Uuid,
    wallet: &str,
    proof: Proof,
    now: i64,
) -> Result<(), E> {
    // The caller holds the user lock. The unique live-submission, subject,
    // document and wallet indexes arbitrate requests by different accounts.
    let member: Option<Member> = sqlx::query_as(
        "SELECT c.*, k.subject_hash,k.status,k.wallet_address FROM public.credit_identities c
         JOIN public.kyc_submissions k ON k.id=c.submission_id WHERE c.user_id=$1 FOR UPDATE OF k",
    )
    .bind(user)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let (submission, hash, revision) = if let Some(m) = member {
        if m.pending
            || m.subject_hash.trim_end() != proof.subject_hash.trim_end()
            || m.contract_id
                .as_ref()
                .is_some_and(|c| c != &proof.registry_contract)
            || m.expires_at.is_some_and(|v| v >= proof.policy_until)
        {
            return Err(EXPIRED);
        }
        // A renewal proves an existing link. It cannot attach a different wallet.
        if m.status == "approved" {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM public.wallets WHERE user_id=$1
                AND address=$2 AND status='active' FOR UPDATE",
            )
            .bind(user)
            .bind(wallet)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db)?
            .ok_or(INVALID)?;
        } else if m.wallet_address != wallet {
            return Err(INVALID);
        }
        (m.submission_id, m.member_hash, m.revision)
    } else {
        // The first link follows the same address rule as every other claim.
        // A refusal rolls back the whole submit, so the verified attempt is
        // not spent and can still be completed with another wallet.
        if let Some(refusal) = wallets::claim(tx, user, wallet).await.map_err(db)? {
            tracing::info!(%user, reason = refusal.as_str(), "enrollment wallet claim refused");
            return Err(wallets::UNAVAILABLE_ADDRESS);
        }
        let reference: [u8; 32] = rand::random();
        let hash: Vec<u8> = sqlx::query_scalar(
            "INSERT INTO public.kyc_submissions
            (id,user_id,status,id_type,id_number_hash,subject_hash,member_reference,
             wallet_address,wallet_proven_at,liveness_passed,created_at,updated_at)
             VALUES ($1,$2,'registering',$3,$4,$5,$6,$7,$8,true,$8,$8) RETURNING member_hash",
        )
        .bind(attempt)
        .bind(user)
        .bind(&proof.doc_type)
        .bind(&proof.doc_hash)
        .bind(&proof.subject_hash)
        .bind(reference.as_slice())
        .bind(wallet)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        sqlx::query("INSERT INTO public.wallets(user_id,address,source,status,connected_at,created_at,updated_at)
                     VALUES ($1,$2,'kyc_verified','registering',$3,$3,$3)")
            .bind(user).bind(wallet).bind(now).execute(&mut **tx).await.map_err(db)?;
        (attempt, hash, 0)
    };
    // Include legacy-only cases and close the race between challenge and submit.
    let inserted=sqlx::query("INSERT INTO public.credit_documents(document_index,legacy_index,member_hash)
        SELECT $1,$2,$3 WHERE NOT EXISTS (SELECT 1 FROM public.kyc_submissions WHERE
          status<>'rejected' AND id_number_hash=$2 AND user_id<>$4)
        ON CONFLICT(document_index) DO UPDATE SET document_index=excluded.document_index
          WHERE credit_documents.member_hash=excluded.member_hash AND credit_documents.legacy_index=excluded.legacy_index")
        .bind(&proof.document_index).bind(&proof.doc_hash).bind(&hash).bind(user)
        .execute(&mut **tx).await.map_err(db)?;
    if inserted.rows_affected() != 1 {
        return Err(EXPIRED);
    }
    // Five minutes from the wallet signature, the most the registry accepts.
    // Signing late in the challenge must not leave the signer only seconds.
    let valid_until = (now + 300).min(proof.policy_until);
    let decision = Decision {
        policy: 1,
        verifier: proof.verifier,
        doc_type: proof.doc_type,
        face_threshold: proof.face_threshold,
        id_checked: true,
        liveness: true,
        face_match: true,
        wallet_proven: true,
        user,
        wallet: wallet.into(),
        attempt,
        invocation: Invocation {
            network: "testnet".into(),
            contract: proof.registry_contract,
            member_hash: hex::encode(&hash),
            session_hash: session_hash(attempt),
            expected_revision: revision,
            verified_at: now,
            valid_until,
            expires_at: proof.policy_until,
        },
    };
    let receipt = serde_json::to_string(&decision).map_err(|_| UNAVAILABLE)?;
    let tag = receipt_mac(&receipt).ok_or(UNAVAILABLE)?;
    sqlx::query("INSERT INTO public.identity_registry_jobs
        (attempt_id,member_hash,contract_id,expected_revision,verified_at,valid_until,expires_at,receipt,receipt_mac)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(attempt).bind(hash).bind(&decision.invocation.contract).bind(revision).bind(now)
        .bind(valid_until).bind(proof.policy_until).bind(receipt).bind(tag)
        .execute(&mut **tx).await.map_err(db)?;
    sqlx::query("INSERT INTO public.kyc_audit_log(submission_id,user_id,action) VALUES($1,$2,'registry_queued')")
        .bind(submission).bind(user).execute(&mut **tx).await.map_err(db)?;
    Ok(())
}
