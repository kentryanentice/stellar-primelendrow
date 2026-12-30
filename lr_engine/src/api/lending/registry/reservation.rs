//! A new loan's place on the contract. It is reserved when the member applies,
//! and until the contract confirms that, no XLM should be locked and nothing is
//! paid out. If the contract refuses, the application ends and gives back
//! whatever it held.
use super::*;
use crate::api::lending::{
    ledger::{EventDraft, commit_event},
    shared::{close_unfunded, ledger_err},
};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The contract hasn't answered yet.
    Waiting,
    Reserved,
    /// The contract said no, so the application was declined.
    Refused,
    /// The application is older than the registry and was never sent to it.
    Missing,
}

/// Where a loan stands with the contract, as its borrower sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reservation {
    pub state: Stage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<&'static str>,
    /// The confirmed reservation on Stellar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tx_hash: Option<String>,
}

impl Reservation {
    pub(crate) const WAITING: Self =
        Self { state: Stage::Waiting, message: None, tx_hash: None };
}

/// The contract's `Error` numbers a new loan can be refused with.
fn refusal(code: i32) -> &'static str {
    match code {
        7 => "The loan registry still shows an earlier loan of yours as open. Contact support before you apply again.",
        8 => "The credit identity contract couldn't confirm your verification. Check it in Settings, then apply again.",
        9 => "That wallet still backs another member's loan. Apply again with a different wallet.",
        10 => "XLM was locked under this loan before it was reserved. Apply again, and lock only once the new loan is reserved.",
        12 => "The loan registry isn't taking new loans yet. Please try again later.",
        _ => "The loan registry didn't accept this loan. Contact support before you apply again.",
    }
}

/// Queue the reservation of a loan that was just saved, exactly as it was saved.
/// Returns false while the registry is off.
pub(crate) async fn reserve(tx: &mut Transaction<'_, Postgres>, loan: Uuid) -> Result<bool, E> {
    let Some(contract) = active()? else {
        return Ok(false);
    };
    type Saved = (Option<String>, String, i64, i32, i16, i64, Option<String>, Option<String>);
    let (member_hash, product, principal, rate_bps, term_months, policy_version, vault, wallet): Saved =
        sqlx::query_as(
            "SELECT encode(l.member_hash,'hex'), l.product, l.principal, l.rate_bps, l.term_months,
                    l.policy_version, c.contract_id, c.wallet_address
               FROM public.loans l LEFT JOIN public.xlm_collateral c ON c.loan_id=l.id WHERE l.id=$1",
        )
        .bind(loan)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| db_err(e, "loan to reserve"))?;
    // The registry runs only beside the credit identity one, and there every
    // new loan names its borrower.
    let member_hash =
        member_hash.ok_or((StatusCode::FORBIDDEN, "Current credit identity verification required"))?;
    let action = Action::Reserve {
        member_hash,
        terms: Terms { product, principal, rate_bps, term_months, policy_version },
        collateral: vault.zip(wallet).map(|(vault, wallet)| XlmLock { vault, wallet }),
    };
    enqueue(tx, &contract, loan, action).await
}

/// Whether this loan may be paid out as far as the contract is concerned: it has
/// confirmed the loan. Always true while the registry is off.
pub(crate) async fn reserved(tx: &mut Transaction<'_, Postgres>, loan: Uuid) -> Result<bool, E> {
    let Some(contract) = active()? else {
        return Ok(true);
    };
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.loan_registry_jobs
          WHERE loan_id=$1 AND contract_id=$2 AND step=0 AND state='confirmed')",
    )
    .bind(loan)
    .bind(contract)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| db_err(e, "loan reservation"))
}

/// What to show about the reservation of each of these loans. Empty while the
/// registry is off. A finished loan the contract never took isn't in it, and
/// neither is one that was copied in, because it was never reserved.
pub(crate) async fn reservations(
    pool: &PgPool,
    loans: &[Uuid],
) -> Result<HashMap<Uuid, Reservation>, E> {
    let Some(contract) = active()? else {
        return Ok(HashMap::new());
    };
    type Row = (Uuid, bool, Option<String>, Option<i32>, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT l.id, l.status='pending', j.state, j.refusal, j.tx_hash
           FROM public.loans l LEFT JOIN public.loan_registry_jobs j
             ON j.loan_id=l.id AND j.contract_id=$2 AND j.action='reserve'
          WHERE l.id=ANY($1)",
    )
    .bind(loans)
    .bind(contract)
    .fetch_all(pool)
    .await
    .map_err(|e| db_err(e, "loan reservations"))?;
    let view = |state, message, tx_hash| Some(Reservation { state, message, tx_hash });
    Ok(rows
        .into_iter()
        .filter_map(|(loan, pending, state, code, tx_hash)| {
            let reservation = match state.as_deref() {
                Some("confirmed") => view(Stage::Reserved, None, tx_hash),
                Some("refused") => view(Stage::Refused, Some(refusal(code.unwrap_or(0))), None),
                Some(_) if pending => Some(Reservation::WAITING),
                None if pending => view(
                    Stage::Missing,
                    Some("This application was made before loans were recorded on Stellar, so it can't be paid out. Cancel it and apply again."),
                    None,
                ),
                _ => None,
            };
            reservation.map(|reservation| (loan, reservation))
        })
        .collect())
}

/// The contract records a payout only while the vault holds the loan's XLM. So
/// nobody is given what they need to take the XLM out before that is recorded.
pub(crate) async fn coins_may_leave(pool: &PgPool, loan: Uuid) -> Result<(), E> {
    let Some(contract) = active()? else {
        return Ok(());
    };
    let recording: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.loan_registry_jobs
          WHERE loan_id=$1 AND contract_id=$2 AND action='activate' AND state IN ('queued','prepared'))",
    )
    .bind(loan)
    .bind(contract)
    .fetch_one(pool)
    .await
    .map_err(|e| db_err(e, "recorded payout"))?;
    if recording {
        return Err((
            StatusCode::CONFLICT,
            "This loan is still being recorded on Stellar. Please try again in a few minutes.",
        ));
    }
    Ok(())
}

/// End an application the contract refused. Nothing was paid out, so nothing is
/// owed: the deposit and pledges are free again, and XLM that was already locked
/// is queued to go back. One the borrower has cancelled is left as it is. The
/// caller holds the lock on the loan's row.
pub(super) async fn decline(
    tx: &mut Transaction<'_, Postgres>,
    loan: Uuid,
    code: i32,
) -> Result<(), E> {
    let borrower: Option<Uuid> =
        sqlx::query_scalar("SELECT borrower_id FROM public.loans WHERE id=$1 AND status='pending'")
            .bind(loan)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| db_err(e, "refused loan"))?;
    let Some(borrower) = borrower else {
        return Ok(());
    };
    let now = chrono::Utc::now().timestamp();
    close_unfunded(tx, loan, now).await?;
    // Nothing is waiting for a lock any more, so the wallet is free as well.
    sqlx::query(
        "UPDATE public.xlm_collateral SET status='cancelled', updated_at=$1
          WHERE loan_id=$2 AND status='pending'",
    )
    .bind(now)
    .bind(loan)
    .execute(&mut **tx)
    .await
    .map_err(|e| db_err(e, "cancel collateral position"))?;
    commit_event(
        tx,
        EventDraft {
            kind: "loan_refused_by_registry",
            user_id: Some(borrower),
            loan_id: Some(loan),
            deposit_id: None,
            rail_ref: None,
            payload: serde_json::json!({ "refusal": code }),
            actor_id: None,
        },
        &[],
    )
    .await
    .map_err(|e| ledger_err(e, "loan_refused_by_registry"))?;
    Ok(())
}
