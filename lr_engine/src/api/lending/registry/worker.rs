//! Sends queued loan updates to the contract, one at a time. Runs only in the
//! private signer (`lr_engine identity-worker`), never in the web process.
//!
//! An update is signed, stored, sent, looked up and compared with the
//! contract's own record. It counts as confirmed only after all of that. If it
//! can be shown that it never reached the ledger, the same update is signed
//! again. If that can't be shown, it is only looked up again.
use super::*;
use identity::{Work, call_signer, envelope_hash};
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

const CHECK: &str = "Check the loan registry signer, Stellar RPC and queue. Retry the job.";
const INVALID: E = (StatusCode::UNPROCESSABLE_ENTITY, "Loan registry update can't be verified");
/// How long a signed transaction may take to reach the ledger.
const WINDOW: i64 = 300;
/// Allowed on top for a slow RPC node.
const GRACE: i64 = 60;
/// How long the signing process may take, and how long its job stays claimed.
const PATIENCE: Duration = Duration::from_secs(32);
const LEASE: i64 = 45;

#[derive(sqlx::FromRow)]
struct Job {
    id: i64,
    loan_id: Uuid,
    contract_id: String,
    step: i32,
    action: String,
    call: String,
    call_mac: String,
    state: String,
    tx_hash: Option<String>,
    envelope: Option<String>,
    valid_until: Option<i64>,
    attempts: i32,
    leased_until: i64,
    retry_at: i64,
    created_at: i64,
}

impl Job {
    fn authenticate(&self, pinned: &str) -> Result<Call, E> {
        let mac = seal(&self.call).ok_or(UNAVAILABLE)?;
        if !bool::from(mac.as_bytes().ct_eq(self.call_mac.as_bytes())) {
            return Err(INVALID);
        }
        let call: Call = serde_json::from_str(&self.call).map_err(|_| INVALID)?;
        if call.network != "testnet"
            || call.contract != pinned
            || call.contract != self.contract_id
            || call.loan_id != self.loan_id
            || call.step != self.step
            || call.action.name() != self.action
        {
            return Err(INVALID);
        }
        Ok(call)
    }

    /// 15 seconds, then twice as long after each try, up to an hour.
    fn backoff(&self) -> i64 {
        (15 << self.attempts.clamp(0, 8)).min(3600)
    }
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Prepared { tx_hash: String, envelope: String },
    /// Sent, or not known yet.
    Pending,
    /// It changed nothing and never will.
    Lost,
    /// The contract won't accept it. The number is its error code.
    Refused { code: i32 },
    Confirmed { tx_hash: String, ledger: u32 },
}

/// Take the next update and move it one step on.
///
/// All updates share one signing account, so only one signed transaction may be
/// on its way at a time. The transaction-long lock covers the choice alone;
/// `leased_until` keeps other runs away during the calls to Stellar.
async fn step(pool: &PgPool, pinned: &str, process: Command) -> Result<Work, E> {
    let failed = |e| db_err(e, "loan registry queue");
    let mut tx = pool.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED").await.map_err(failed)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(pinned)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    let now = chrono::Utc::now().timestamp();
    // First whatever another run holds, then a transaction on its way, then the
    // oldest update that nothing earlier holds up. A transaction nobody can
    // account for is looked up last and holds up only its own member.
    let job: Option<Job> = sqlx::query_as(&format!(
        "SELECT * FROM public.loan_registry_jobs j
          WHERE contract_id=$1 AND state IN ('queued','prepared')
            AND (leased_until>$2 OR retry_at<=$2 OR (state='prepared' AND valid_until>=$3))
            AND {SENDABLE}
          ORDER BY (leased_until>$2) DESC, (state='prepared' AND valid_until>=$3) DESC,
                   (state='queued') DESC, id
          LIMIT 1 FOR UPDATE"
    ))
    .bind(pinned)
    .bind(now)
    .bind(now - GRACE)
    .fetch_optional(&mut *tx)
    .await
    .map_err(failed)?;
    let Some(job) = job else {
        tx.commit().await.map_err(failed)?;
        return Ok(Work::Idle);
    };
    if job.leased_until > now || job.retry_at > now {
        tx.commit().await.map_err(failed)?;
        return Ok(Work::Leased);
    }
    sqlx::query("UPDATE public.loan_registry_jobs SET leased_until=$2 WHERE id=$1")
        .bind(job.id)
        .bind(now + LEASE)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    tx.commit().await.map_err(failed)?;

    let result = advance(pool, pinned, &job, now, process).await;
    if let Err((_, reason)) = result {
        tracing::error!(loan = %job.loan_id, step = job.step, action = job.action, reason, "Loan registry update not processed");
        // One bad update must not be the first in line on every run. A signed
        // one is looked up again soon, because the others wait for it.
        let on_its_way = job.valid_until.is_some_and(|until| until >= now - GRACE);
        put_back(pool, &job, now + if on_its_way { 3 } else { job.backoff() }).await?;
    }
    result.map(|()| Work::Advanced)
}

async fn advance(
    pool: &PgPool,
    pinned: &str,
    job: &Job,
    now: i64,
    process: Command,
) -> Result<(), E> {
    let call = job.authenticate(pinned)?;
    let valid_until = job.valid_until.unwrap_or(now + WINDOW);
    // A node that hasn't reached this ledger can't speak for the loan.
    let min_ledger: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(ledger), 0) FROM public.loan_registry_jobs WHERE contract_id=$1",
    )
    .bind(pinned)
    .fetch_one(pool)
    .await
    .map_err(|e| db_err(e, "latest loan registry ledger"))?;
    let input = json!({
        "call": call, "valid_until": valid_until, "created_at": job.created_at,
        "min_ledger": min_ledger, "envelope": job.envelope, "tx_hash": job.tx_hash,
    });
    let Ok(Ok(reply)) = timeout(PATIENCE, call_signer::<Reply>(&input, process)).await else {
        return Err(UNAVAILABLE);
    };
    match reply {
        // Nothing is sent before the signed envelope is stored.
        Reply::Prepared { tx_hash, envelope } if job.state == "queued" => {
            if envelope_hash(&envelope)? != tx_hash {
                return Err(INVALID);
            }
            let stored = sqlx::query(
                "UPDATE public.loan_registry_jobs
                    SET state='prepared', tx_hash=$3, envelope=$4, valid_until=$5, leased_until=0, retry_at=0
                  WHERE id=$1 AND state='queued' AND call_mac=$2",
            )
            .bind(job.id)
            .bind(&job.call_mac)
            .bind(tx_hash)
            .bind(envelope)
            .bind(valid_until)
            .execute(pool)
            .await;
            changed_one(stored)
        }
        Reply::Confirmed { tx_hash, ledger }
            if job.state == "prepared" && job.tx_hash.as_ref() == Some(&tx_hash) =>
        {
            let confirmed = sqlx::query(
                "UPDATE public.loan_registry_jobs
                    SET state='confirmed', ledger=$4, envelope=NULL, leased_until=0
                  WHERE id=$1 AND state='prepared' AND call_mac=$2 AND tx_hash=$3",
            )
            .bind(job.id)
            .bind(&job.call_mac)
            .bind(tx_hash)
            .bind(i64::from(ledger))
            .execute(pool)
            .await;
            changed_one(confirmed)
        }
        Reply::Pending if job.state == "prepared" => {
            let on_its_way = valid_until >= now - GRACE;
            put_back(pool, job, now + if on_its_way { 3 } else { job.backoff() }).await
        }
        Reply::Lost if job.state == "prepared" => {
            tracing::warn!(loan = %job.loan_id, step = job.step, tx_hash = job.tx_hash, "Loan registry update didn't take effect, signing it again");
            let lost = sqlx::query(
                "UPDATE public.loan_registry_jobs
                    SET state='queued', tx_hash=NULL, envelope=NULL, valid_until=NULL,
                        attempts=attempts+1, leased_until=0, retry_at=$4
                  WHERE id=$1 AND state='prepared' AND call_mac=$2 AND tx_hash=$3",
            )
            .bind(job.id)
            .bind(&job.call_mac)
            .bind(&job.tx_hash)
            .bind(now + job.backoff())
            .execute(pool)
            .await;
            changed_one(lost)
        }
        Reply::Refused { code } if job.state == "queued" => refuse(pool, job, code).await,
        _ => Err(INVALID),
    }
}

fn changed_one(result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>) -> Result<(), E> {
    match result.map_err(|e| db_err(e, "loan registry update"))?.rows_affected() {
        1 => Ok(()),
        _ => Err(INVALID),
    }
}

/// Leave the update as it is and let go of it until `retry_at`.
async fn put_back(pool: &PgPool, job: &Job, retry_at: i64) -> Result<(), E> {
    let released = sqlx::query(
        "UPDATE public.loan_registry_jobs SET attempts=attempts+1, leased_until=0, retry_at=$2
          WHERE id=$1 AND state IN ('queued','prepared')",
    )
    .bind(job.id)
    .bind(retry_at)
    .execute(pool)
    .await;
    changed_one(released)
}

/// The contract said no. A refused reservation means the loan isn't on the
/// contract, so nothing else about it is sent, and an application still open
/// ends in the same transaction. After that, a refusal means the
/// engine and the contract disagree: the rest of that loan's updates wait until
/// somebody has looked at it.
async fn refuse(pool: &PgPool, job: &Job, code: i32) -> Result<(), E> {
    let failed = |e| db_err(e, "refused loan registry update");
    let mut tx = pool.begin().await.map_err(failed)?;
    // The engine holds this lock while it queues an update for the loan.
    sqlx::query("SELECT 1 FROM public.loans WHERE id=$1 FOR UPDATE")
        .bind(job.loan_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    let refused = sqlx::query(
        "UPDATE public.loan_registry_jobs SET state='refused', refusal=$3, leased_until=0
          WHERE id=$1 AND state='queued' AND call_mac=$2",
    )
    .bind(job.id)
    .bind(&job.call_mac)
    .bind(code)
    .execute(&mut *tx)
    .await;
    changed_one(refused)?;
    if job.step == 0 {
        sqlx::query(
            "UPDATE public.loan_registry_jobs SET state='dropped'
              WHERE loan_id=$1 AND contract_id=$2 AND state='queued'",
        )
        .bind(job.loan_id)
        .bind(&job.contract_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        reservation::decline(&mut tx, job.loan_id, code).await?;
        tracing::warn!(loan = %job.loan_id, code, "Loan registry refused the loan");
    } else {
        tracing::error!(loan = %job.loan_id, step = job.step, action = job.action, code,
            "Loan registry refused an update. The engine and the contract disagree about this loan");
    }
    tx.commit().await.map_err(failed)
}

/// Send everything that can be sent now. Does nothing while the registry is off.
pub(crate) async fn drain(pool: &PgPool) -> Result<(), &'static str> {
    let Some(pinned) = ready(pool).await? else {
        return Ok(());
    };
    let secret = env::var("LOAN_REGISTRY_SIGNER_SECRET").unwrap_or_default();
    if secret.parse::<stellar_strkey::ed25519::PrivateKey>().is_err() {
        return Err("Check worker LOAN_REGISTRY_SIGNER_SECRET");
    }
    // Two queues on one account would use each other's sequence numbers.
    if env::var("CREDIT_IDENTITY_SIGNER_SECRET").is_ok_and(|other| other == secret) {
        return Err("The loan registry needs a Stellar account of its own");
    }
    loop {
        let mut process = Command::new("node");
        process.arg("scripts/loan_registry.mjs").env_clear();
        for name in
            ["PATH", "SOROBAN_RPC_URL", "LOAN_REGISTRY_SIGNER_SECRET", "LOAN_REGISTRY_CONTRACT_ID"]
        {
            if let Some(value) = env::var_os(name) {
                process.env(name, value);
            }
        }
        match step(pool, &pinned, process).await {
            Ok(Work::Idle) => return Ok(()),
            Ok(Work::Advanced) => continue,
            Ok(Work::Leased) => sleep(Duration::from_secs(2)).await,
            Err(_) => return Err(CHECK),
        }
    }
}

/// One step with a stand-in for the signing process.
#[cfg(test)]
pub(super) async fn step_with(pool: &PgPool, pinned: &str, process: Command) -> Result<Work, E> {
    step(pool, pinned, process).await
}
