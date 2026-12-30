//! Separate process and credentials. Never expose a route for signing or confirming.
use super::*;
use chrono::Utc;
use serde_json::json;
use sqlx::PgPool;
use std::{process::Stdio, time::Duration};
use stellar_xdr::{Limits, ReadXdr, TransactionEnvelope};
use subtle::ConstantTimeEq;
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{sleep, timeout},
};

#[derive(sqlx::FromRow)]
pub(crate) struct Job {
    attempt_id: Uuid,
    member_hash: Vec<u8>,
    contract_id: String,
    expected_revision: i64,
    verified_at: i64,
    valid_until: i64,
    expires_at: i64,
    receipt: String,
    receipt_mac: String,
    retry_at: i64,
    tx_hash: Option<String>,
    envelope: Option<String>,
}
impl Job {
    fn authenticate(&self, pinned: &str) -> Result<Decision, E> {
        let mac = receipt_mac(&self.receipt).ok_or(UNAVAILABLE)?;
        if !bool::from(mac.as_bytes().ct_eq(self.receipt_mac.as_bytes())) {
            return Err(INVALID);
        }
        let d: Decision = serde_json::from_str(&self.receipt).map_err(|_| INVALID)?;
        let expected = Invocation {
            network: "testnet".into(),
            contract: pinned.into(),
            member_hash: hex::encode(&self.member_hash),
            session_hash: session_hash(self.attempt_id),
            expected_revision: self.expected_revision,
            verified_at: self.verified_at,
            valid_until: self.valid_until,
            expires_at: self.expires_at,
        };
        let demo = crate::api::kyc::testnet::enabled().map_err(|_| UNAVAILABLE)?;
        let allowed = if demo {
            d.verifier == "testnet" && contract().as_deref() == Ok(pinned)
        } else {
            matches!(d.verifier.as_str(), "signed" | "service")
        };
        if self.contract_id != pinned
            || d.invocation != expected
            || d.attempt != self.attempt_id
            || d.policy != 1
            || !allowed
            || !(0.363..1.).contains(&d.face_threshold)
            || !(d.id_checked && d.liveness && d.face_match && d.wallet_proven)
        {
            return Err(INVALID);
        }
        Ok(d)
    }
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Prepared { tx_hash: String, envelope: String },
    Pending,
    Failed,
    Confirmed { tx_hash: String, ledger: u32 },
}

async fn invoke(job: &Job, decision: &Decision, process: Command) -> Result<Reply, E> {
    let input =
        json!({"invocation":decision.invocation,"envelope":job.envelope,"tx_hash":job.tx_hash});
    call_signer(&input, process).await
}

/// Hand one job to a signing process and read its reply. Also used for loans.
pub(crate) async fn call_signer<T: serde::de::DeserializeOwned>(
    input: &serde_json::Value,
    mut process: Command,
) -> Result<T, E> {
    process
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = process.spawn().map_err(|_| UNAVAILABLE)?;
    child
        .stdin
        .take()
        .ok_or(UNAVAILABLE)?
        .write_all(input.to_string().as_bytes())
        .await
        .map_err(|_| UNAVAILABLE)?;
    let output = child.wait_with_output().await.map_err(|_| UNAVAILABLE)?;
    if !output.status.success() {
        return Err(UNAVAILABLE);
    }
    serde_json::from_slice(&output.stdout).map_err(|_| UNAVAILABLE)
}

/// The Testnet hash of a signed envelope, worked out here and not taken from
/// the signing process.
pub(crate) fn envelope_hash(envelope: &str) -> Result<String, E> {
    let limits = Limits {
        depth: 64,
        len: 256 * 1024,
    };
    let tx = TransactionEnvelope::from_xdr_base64(envelope, limits).map_err(|_| INVALID)?;
    let network = Sha256::digest(b"Test SDF Network ; September 2015").into();
    tx.hash(network).map(hex::encode).map_err(|_| INVALID)
}

#[derive(Debug, PartialEq)]
pub(crate) enum Work {
    Idle,
    Leased,
    Advanced,
}

// Each execution can drain the same queue. Serialize the claim across
// instances and prefer an existing lease, even when an older scan commits
// later. Never hold a transaction over the Stellar RPC calls.
async fn step(pool: &PgPool, pinned: &str, process: Command) -> Result<Work, E> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await
        .map_err(db)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(pinned)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let now = Utc::now().timestamp();
    // A signed transaction can't reach the ledger after its window. Allow a
    // slow RPC node one more minute. From then on it is only looked up, after
    // all other work, and never holds the queue while it waits.
    let closed = now - 60;
    let job: Option<Job> = sqlx::query_as(
        "SELECT * FROM public.identity_registry_jobs
         WHERE state IN ('queued','prepared') AND contract_id=$1
           AND NOT (state='prepared' AND valid_until<$3 AND retry_at>$2)
         ORDER BY (state='prepared' AND valid_until<$3),
           (state='prepared') DESC,(retry_at>$2) DESC,verified_at,attempt_id
         LIMIT 1 FOR UPDATE",
    )
    .bind(pinned)
    .bind(now)
    .bind(closed)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(job) = job else {
        tx.commit().await.map_err(db)?;
        return Ok(Work::Idle);
    };
    if job.retry_at > now {
        tx.commit().await.map_err(db)?;
        return Ok(Work::Leased);
    }
    sqlx::query("UPDATE public.identity_registry_jobs SET retry_at=$1 WHERE attempt_id=$2")
        .bind(now + 45)
        .bind(job.attempt_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    let decision = job.authenticate(pinned)?;
    let reply = if job.envelope.is_none() && job.valid_until <= now {
        Reply::Failed
    } else {
        timeout(Duration::from_secs(32), invoke(&job, &decision, process))
            .await
            .map_err(|_| UNAVAILABLE)??
    };
    match reply {
        Reply::Prepared { tx_hash, envelope } => {
            if envelope_hash(&envelope)? != tx_hash {
                return Err(INVALID);
            }
            // No network write before durable storage of the signed envelope.
            sqlx::query("UPDATE public.identity_registry_jobs SET state='prepared',tx_hash=$2,envelope=$3,retry_at=0
                WHERE attempt_id=$1 AND state='queued' AND receipt_mac=$4")
                .bind(job.attempt_id).bind(tx_hash).bind(envelope).bind(job.receipt_mac)
                .execute(pool).await.map_err(db)?;
        }
        Reply::Confirmed { tx_hash, ledger } => {
            confirm(pool, &job, pinned, &tx_hash, ledger).await?
        }
        Reply::Pending | Reply::Failed => {
            let failed = matches!(reply, Reply::Failed);
            sqlx::query(
                "UPDATE public.identity_registry_jobs SET retry_at=$2,
                 state=CASE WHEN $3 THEN 'failed' ELSE state END,
                 envelope=CASE WHEN $3 THEN NULL ELSE envelope END
                 WHERE attempt_id=$1 AND state IN ('queued','prepared')
                 AND tx_hash IS NOT DISTINCT FROM $4 AND receipt_mac=$5",
            )
            .bind(job.attempt_id)
            // Longer than one step can take, so a run looks it up only once.
            .bind(now + if job.valid_until < closed { 60 } else { 3 })
            .bind(failed)
            .bind(job.tx_hash)
            .bind(job.receipt_mac)
            .execute(pool)
            .await
            .map_err(db)?;
        }
    }
    Ok(Work::Advanced)
}

// Only the worker can call this after matching a successful ledger envelope
// and reading the expected identity, times and revision from that registry.
pub(crate) async fn confirm(
    pool: &PgPool,
    job: &Job,
    pinned: &str,
    hash: &str,
    ledger: u32,
) -> Result<(), E> {
    let d = job.authenticate(pinned)?;
    if ledger == 0 || job.tx_hash.as_deref() != Some(hash) {
        return Err(INVALID);
    }
    let mut tx = pool.begin().await.map_err(db)?;
    let now = Utc::now().timestamp();
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM public.users WHERE id=$1 AND role IN ('Pending','User') FOR UPDATE",
    )
    .bind(d.user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    .ok_or(EXPIRED)?;
    let (id,status):(Uuid,String)=sqlx::query_as("SELECT k.id,k.status FROM public.kyc_submissions k
        JOIN public.credit_identities c ON c.submission_id=k.id WHERE k.user_id=$1 AND c.member_hash=$2
        AND c.revision=$3 AND (c.contract_id IS NULL OR c.contract_id=$4) FOR UPDATE OF k")
        .bind(d.user).bind(&job.member_hash).bind(job.expected_revision).bind(pinned)
        .fetch_optional(&mut *tx).await.map_err(db)?.ok_or(EXPIRED)?;
    let update = sqlx::query(
        "UPDATE public.identity_registry_jobs SET state='confirmed',ledger=$3,envelope=NULL
        WHERE attempt_id=$1 AND tx_hash=$2 AND receipt_mac=$4 AND state='prepared'
          AND expected_revision=$5 AND member_hash=$6 AND contract_id=$7 AND expires_at=$8
          AND verified_at=$9 AND valid_until=$10 AND receipt=$11",
    )
    .bind(job.attempt_id)
    .bind(hash)
    .bind(i64::from(ledger))
    .bind(&job.receipt_mac)
    .bind(job.expected_revision)
    .bind(&job.member_hash)
    .bind(pinned)
    .bind(job.expires_at)
    .bind(job.verified_at)
    .bind(job.valid_until)
    .bind(&job.receipt)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    if update.rows_affected() != 1 {
        return Err(EXPIRED);
    }
    if status == "registering" {
        let wallet:Uuid=sqlx::query_scalar("UPDATE public.wallets SET status='active',connected_at=$3,updated_at=$3
             WHERE user_id=$1 AND address=$2 AND status='registering' AND source='kyc_verified' RETURNING id")
            .bind(d.user).bind(&d.wallet).bind(now).fetch_optional(&mut *tx).await.map_err(db)?.ok_or(INVALID)?;
        sqlx::query("INSERT INTO public.wallet_audit_log(wallet_id,user_id,address,action) VALUES($1,$2,$3,'connected')")
            .bind(wallet).bind(d.user).bind(&d.wallet).execute(&mut *tx).await.map_err(db)?;
        sqlx::query("UPDATE public.users SET role='User',updated_at=$1 WHERE id=$2")
            .bind(now)
            .bind(d.user)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    sqlx::query("UPDATE public.kyc_submissions SET status='approved',reviewed_at=$1,updated_at=$1 WHERE id=$2")
        .bind(now).bind(id).execute(&mut *tx).await.map_err(db)?;
    sqlx::query("INSERT INTO public.kyc_audit_log(submission_id,user_id,action) VALUES($1,$2,$3)")
        .bind(id)
        .bind(d.user)
        .bind(if job.expected_revision == 0 {
            "automated_approval"
        } else {
            "registry_renewed"
        })
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)
}

async fn drain(pool: &PgPool, pinned: &str) -> Result<(), &'static str> {
    loop {
        let mut process = Command::new("node");
        process.arg("scripts/identity_registry.mjs").env_clear();
        for name in [
            "PATH",
            "SOROBAN_RPC_URL",
            "CREDIT_IDENTITY_SIGNER_SECRET",
            "CREDIT_IDENTITY_CONTRACT_ID",
        ] {
            if let Some(value) = env::var_os(name) {
                process.env(name, value);
            }
        }
        match step(pool, pinned, process).await {
            Ok(Work::Idle) => return Ok(()),
            Ok(Work::Advanced) => continue,
            Ok(Work::Leased) => sleep(Duration::from_secs(2)).await,
            Err(_) => return Err("Check signer, Stellar RPC and registry queue. Retry the job."),
        }
    }
}

// Loans wait in a queue of their own, signed by an account of their own. A
// problem in one queue is reported but doesn't keep the other waiting.
async fn drain_all(pool: &PgPool, pinned: &str) -> Result<(), &'static str> {
    let identities = drain(pool, pinned).await;
    let loans = crate::api::lending::registry::drain(pool).await;
    identities.and(loans)
}

pub(crate) async fn run(pool: PgPool) -> Result<(), &'static str> {
    let pinned = contract()?;
    if crypto::kyc_index(b"").is_none()
        || !env::var("CREDIT_IDENTITY_SIGNER_SECRET")
            .is_ok_and(|s| s.parse::<stellar_strkey::ed25519::PrivateKey>().is_ok())
    {
        return Err("Check worker KYC_HASH_SECRET and CREDIT_IDENTITY_SIGNER_SECRET");
    }
    // The deployed job never listens on a port and exits on an empty queue.
    if env::args().nth(2).as_deref() != Some("--listen") {
        tracing::info!("Processing pending Testnet credit identities");
        return drain_all(&pool, &pinned).await;
    }
    if env::var_os("CLOUD_RUN_JOB").is_some() || env::var_os("K_SERVICE").is_some() {
        return Err("--listen is only for local development");
    }
    // Subscribe before draining to cover submissions during startup. On
    // connection loss, recheck durable work even if a notification was lost.
    let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
        .await
        .map_err(|_| "Cannot connect to the local listener")?;
    listener
        .listen("plr_identity_ready")
        .await
        .map_err(|_| "Cannot listen for registrations")?;
    loop {
        drain_all(&pool, &pinned).await?;
        listener
            .try_recv()
            .await
            .map_err(|_| "Registry listener disconnected")?;
    }
}

#[cfg(test)]
pub(crate) async fn simulated_step(pool: &PgPool, pinned: &str) -> Result<(), E> {
    let mut process = Command::new("node");
    process
        .arg("scripts/identity_registry.fixture.mjs")
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default());
    step(pool, pinned, process).await.map(|_| ())
}

// One step against a node that can't tell what became of the transaction.
#[cfg(test)]
pub(crate) async fn unresolved_step(pool: &PgPool, pinned: &str) -> Result<Work, E> {
    let mut process = Command::new("sh");
    process
        .arg("-c")
        .arg(r#"cat >/dev/null; printf '{"state":"pending"}'"#);
    step(pool, pinned, process).await
}
