//! The queue of loan updates for the on-chain loan registry
//! (`lr_contracts/loan_registry`, migration 063).
//!
//! The engine only writes down what the contract has to be told, in the same
//! transaction that changes the loan. The private signer (`worker`) sends it
//! later from its own Testnet account, so no payment ever waits for Stellar and
//! no signing key is ever in the web process.
//!
//! Only a new loan waits for it: `reservation` is what keeps one from being
//! paid out before the contract has taken it.
//!
//! Loans older than the contract are copied into it by `import`, which only a
//! person runs.
//!
//! **Off until `LOAN_REGISTRY_CONTRACT_ID` is set.** Until then nothing here
//! writes, reads or signs, and the table doesn't have to exist.
mod import;
mod reservation;
mod worker;
pub(crate) use import::import;
pub(crate) use reservation::{Reservation, Stage, coins_may_leave, reservations, reserve, reserved};
pub(crate) use worker::drain;

use crate::{
    api::{
        kyc::registry as identity,
        lending::{progress, shared::db_err},
        users::shared::E,
    },
    infra::crypto,
};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use std::{collections::HashMap, env, time::Duration};
use uuid::Uuid;

const UNAVAILABLE: E = (
    StatusCode::SERVICE_UNAVAILABLE,
    "The loan registry is temporarily unavailable. Please try again.",
);

/// The loan registry in use, or `None` while it is off.
fn contract() -> Result<Option<String>, &'static str> {
    let Some(id) = env::var("LOAN_REGISTRY_CONTRACT_ID").ok().filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    // It asks the credit identity registry about every borrower, so one without
    // the other would refuse everybody. This also keeps it on Testnet.
    identity::contract()?;
    if id.parse::<stellar_strkey::Contract>().is_err() {
        return Err("LOAN_REGISTRY_CONTRACT_ID is not a contract address");
    }
    Ok(Some(id))
}

/// The same for a request. `ready` has already refused to start with a wrong
/// setting, so an error here is one nobody expects.
pub(crate) fn active() -> Result<Option<String>, E> {
    contract().map_err(|reason| {
        tracing::error!(reason, "Loan registry misconfigured");
        UNAVAILABLE
    })
}

/// The loan registry in use, once its queue is known to exist and its updates
/// can be sealed. Without this check a repayment could fail for want of a key.
pub(crate) async fn ready(pool: &PgPool) -> Result<Option<String>, &'static str> {
    let Some(contract) = contract()? else {
        return Ok(None);
    };
    if seal("").is_none() {
        return Err("Set KYC_HASH_SECRET before LOAN_REGISTRY_CONTRACT_ID");
    }
    let queue: bool =
        sqlx::query_scalar("SELECT to_regclass('public.loan_registry_jobs') IS NOT NULL")
            .fetch_one(pool)
            .await
            .map_err(|_| "Cannot check the loan registry queue")?;
    if queue {
        Ok(Some(contract))
    } else {
        Err("Apply migration 063 before setting LOAN_REGISTRY_CONTRACT_ID")
    }
}

/// Pinned when the loan is made. `product` is spelled as in `loans.product`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Terms {
    pub product: String,
    pub principal: i64,
    pub rate_bps: i32,
    pub term_months: i16,
    pub policy_version: i64,
}

/// The vault holding a loan's XLM and the wallet that locks it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XlmLock {
    pub vault: String,
    pub wallet: String,
}

/// A whole loan as the contract keeps it, for one that is copied in. `status` is
/// spelled as in `loans.status`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub member_hash: String,
    pub terms: Terms,
    pub collateral: Option<XlmLock>,
    pub status: String,
    pub principal_outstanding: i64,
    pub unsettled: i64,
    pub created_at: i64,
    pub disbursed_at: Option<i64>,
    pub defaulted_at: Option<i64>,
    pub closed_at: Option<i64>,
}

/// One call to the contract, named as the contract names it. `outstanding` and
/// `unsettled` in a payment are the balances before it, so the contract can
/// tell a repeat from a second payment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "name", content = "args", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Reserve {
        /// The borrower's public identity hash, in hex.
        member_hash: String,
        terms: Terms,
        collateral: Option<XlmLock>,
    },
    ImportLoan(Record),
    Activate { disbursed_at: i64 },
    ReducePrincipal { outstanding: i64, amount: i64 },
    Close { closed_at: i64 },
    Decline,
    Cancel,
    MarkDefaulted { defaulted_at: i64 },
    Reopen { unsettled: i64 },
    Settle { unsettled: i64, amount: i64 },
    Reconcile { closed_at: i64 },
}

impl Action {
    fn name(&self) -> &'static str {
        match self {
            Self::Reserve { .. } => "reserve",
            Self::ImportLoan(_) => "import_loan",
            Self::Activate { .. } => "activate",
            Self::ReducePrincipal { .. } => "reduce_principal",
            Self::Close { .. } => "close",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
            Self::MarkDefaulted { .. } => "mark_defaulted",
            Self::Reopen { .. } => "reopen",
            Self::Settle { .. } => "settle",
            Self::Reconcile { .. } => "reconcile",
        }
    }
}

/// Everything the signer acts on. Stored as text and sealed, so a row that was
/// changed or added by anything but the engine is never signed.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    network: String,
    contract: String,
    loan_id: Uuid,
    step: i32,
    action: Action,
}

fn seal(call: &str) -> Option<String> {
    crypto::kyc_index(format!("PrimeLendRow/loan-registry-call/v1\0{call}").as_bytes())
}

/// Queue one change to a loan, in the transaction that makes the change. The
/// caller holds the lock on the loan's row. Returns whether the contract will
/// hear about it: not while the registry is off, and not for a loan it never
/// took, such as one older than the contract.
pub(crate) async fn record(
    tx: &mut Transaction<'_, Postgres>,
    loan: Uuid,
    action: Action,
) -> Result<bool, E> {
    match active()? {
        Some(contract) => enqueue(tx, &contract, loan, action).await,
        None => Ok(false),
    }
}

async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    contract: &str,
    loan: Uuid,
    action: Action,
) -> Result<bool, E> {
    let (last, refused): (Option<i32>, bool) = sqlx::query_as(
        "SELECT max(step), coalesce(bool_or(step=0 AND state='refused'), false)
           FROM public.loan_registry_jobs WHERE loan_id=$1 AND contract_id=$2",
    )
    .bind(loan)
    .bind(contract)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| db_err(e, "loan registry queue"))?;
    // What puts a loan on the contract comes first, and only once.
    let starts = matches!(action, Action::Reserve { .. } | Action::ImportLoan(_));
    let step = match last {
        None if starts => 0,
        Some(_) if starts => {
            return Err((StatusCode::CONFLICT, "This loan was already sent to the loan registry"));
        }
        Some(last) if !refused => last + 1,
        _ => return Ok(false),
    };
    let name = action.name();
    let call = serde_json::to_string(&Call {
        network: "testnet".into(),
        contract: contract.into(),
        loan_id: loan,
        step,
        action,
    })
    .map_err(|_| UNAVAILABLE)?;
    let call_mac = seal(&call).ok_or(UNAVAILABLE)?;
    sqlx::query(
        "INSERT INTO public.loan_registry_jobs (loan_id, contract_id, step, action, call, call_mac)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(loan)
    .bind(contract)
    .bind(step)
    .bind(name)
    .bind(call)
    .bind(call_mac)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(e, "queue loan registry update"))?;
    Ok(true)
}

/// Where a loan can be looked up on Stellar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Recorded {
    pub contract_id: String,
    /// What put the loan on the contract: its reservation, or its copy if it is
    /// older than the contract.
    pub tx_hash: String,
}

/// Those of these loans that the contract has. Empty while the registry is off.
/// The transaction names the borrower's credit identity. Only the borrower
/// and Operations get that hash. Public records take just the contract ID.
pub(crate) async fn recorded(pool: &PgPool, loans: &[Uuid]) -> Result<HashMap<Uuid, Recorded>, E> {
    let Some(contract) = active()? else {
        return Ok(HashMap::new());
    };
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT loan_id, tx_hash FROM public.loan_registry_jobs
          WHERE loan_id=ANY($1) AND contract_id=$2 AND step=0 AND state='confirmed'",
    )
    .bind(loans)
    .bind(&contract)
    .fetch_all(pool)
    .await
    .map_err(|e| db_err(e, "recorded loans"))?;
    Ok(rows
        .into_iter()
        .map(|(loan, tx_hash)| (loan, Recorded { contract_id: contract.clone(), tx_hash }))
        .collect())
}

/// Where a repayment can be looked up on Stellar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecordedPayment {
    pub contract_id: String,
    /// `None` until the update is confirmed.
    pub tx_hash: Option<String>,
}

/// Those of these repayments (`loan_payments.id`) that the contract has or will
/// be told about. Empty while the registry is off, and nothing for a payment
/// from before its loan was on the contract, or behind an update the contract
/// refused. Repayment actions carry the loan reference and amounts, so the
/// public loan detail can show their proofs without the reservation hash.
///
/// The queue doesn't name the payment, but the balance before it does: a loan
/// has each balance once.
pub(crate) async fn recorded_payments(
    pool: &PgPool,
    payments: &[i64],
) -> Result<HashMap<i64, RecordedPayment>, E> {
    let Some(contract) = active()? else {
        return Ok(HashMap::new());
    };
    let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT p.id, CASE WHEN j.state='confirmed' THEN j.tx_hash END
           FROM public.loan_payments p
           JOIN public.loans l ON l.id=p.loan_id
           JOIN public.loan_registry_jobs j ON j.loan_id=p.loan_id AND j.contract_id=$2
          CROSS JOIN LATERAL (SELECT j.call::jsonb #> '{action,args}' AS args) c
          WHERE p.id=ANY($1)
            AND ((j.action='reduce_principal' AND p.principal_paid>0
                  AND (c.args->>'amount')::bigint=p.principal_paid
                  AND (c.args->>'outstanding')::bigint=l.principal-(
                      SELECT coalesce(sum(e.principal_paid),0) FROM public.loan_payments e
                       WHERE e.loan_id=p.loan_id AND e.id<p.id))
              OR (j.action='settle' AND p.principal_paid=0 AND p.interest_paid=0
                  AND (c.args->>'unsettled')::bigint=p.amount_received))
            AND (j.state='confirmed' OR (j.state IN ('queued','prepared') AND NOT EXISTS (
                SELECT 1 FROM public.loan_registry_jobs r
                 WHERE r.loan_id=j.loan_id AND r.contract_id=j.contract_id
                   AND r.step<j.step AND r.state='refused')))",
    )
    .bind(payments)
    .bind(&contract)
    .fetch_all(pool)
    .await
    .map_err(|e| db_err(e, "recorded payments"))?;
    Ok(rows
        .into_iter()
        .map(|(payment, tx_hash)| (payment, RecordedPayment { contract_id: contract.clone(), tx_hash }))
        .collect())
}

/// Whether an update `j` could be sent now. It waits for the earlier updates of
/// its own loan. A reservation also waits for the member's earlier loans, or
/// the contract would refuse it only because their last update hasn't landed.
/// An update behind a refused one isn't waited for: it isn't going anywhere, and
/// the contract itself says whether the member may borrow again.
const SENDABLE: &str = "NOT EXISTS (SELECT 1 FROM public.loan_registry_jobs e
         WHERE e.loan_id=j.loan_id AND e.contract_id=j.contract_id
           AND e.step<j.step AND e.state<>'confirmed')
     AND (j.step>0 OR NOT EXISTS (
        SELECT 1 FROM public.loans this
          JOIN public.loans other ON other.borrower_id=this.borrower_id AND other.id<>this.id
          JOIN public.loan_registry_jobs e ON e.loan_id=other.id AND e.contract_id=j.contract_id
         WHERE this.id=j.loan_id AND e.id<j.id AND e.state IN ('queued','prepared')
           AND NOT EXISTS (SELECT 1 FROM public.loan_registry_jobs r
                            WHERE r.loan_id=e.loan_id AND r.contract_id=e.contract_id
                              AND r.step<e.step AND r.state='refused')))";

/// Start the signer now, because somebody is waiting for their reservation. If
/// it doesn't start, the check below does it within two minutes.
pub(crate) async fn wake(pool: &PgPool) {
    if let Ok(Some(contract)) = contract() {
        // Already logged.
        let _ = start(pool, &contract, identity::launch()).await;
    }
}

async fn start(
    pool: &PgPool,
    contract: &str,
    launch: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    let mut tx = pool.begin().await.map_err(|e| db_err(e, "start registry signer"))?;
    identity::handoff(&mut tx, contract, launch).await?;
    tx.commit().await.map_err(|e| db_err(e, "start registry signer"))
}

/// Starts the signer for updates that are waiting, and pays out reserved loans
/// whose borrower has left the page. Nothing else has to notice a launch that
/// failed or a signer that stopped halfway.
pub(crate) fn spawn_recovery(pool: PgPool) {
    let Ok(Some(contract)) = contract() else {
        return;
    };
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        // An idle Cloud Run instance gets no CPU. Don't make up for lost checks.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            // Already logged. The work stays where it is for the next check.
            let _ = progress::pay_reserved(&pool, &contract).await;
            let _ = resume(&pool, &contract, identity::launch()).await;
        }
    });
}

/// Start the signer if an update could be sent now and nobody has touched it
/// for a while. One that waits for another doesn't count, or a refused one would
/// start the signer every minute.
async fn resume(
    pool: &PgPool,
    contract: &str,
    launch: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    let now = chrono::Utc::now().timestamp();
    // Marking the work in the same statement keeps other API instances from
    // starting the signer too.
    let due = sqlx::query(&format!(
        "UPDATE public.loan_registry_jobs j SET retry_at=$2
          WHERE contract_id=$1 AND state IN ('queued','prepared') AND leased_until<=$2
            AND greatest(created_at,retry_at)<=$2-50 AND {SENDABLE}"
    ))
    .bind(contract)
    .bind(now)
    .execute(pool)
    .await
    .map_err(|e| db_err(e, "waiting loan registry updates"))?
    .rows_affected();
    if due == 0 {
        return Ok(());
    }
    tracing::info!(due, "Starting the registry signer for waiting loan updates");
    start(pool, contract, launch).await
}

#[cfg(test)]
mod flow;
#[cfg(test)]
mod regression;
