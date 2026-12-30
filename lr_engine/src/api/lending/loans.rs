//! GET /loans and POST /loans/history — the caller's own loans with their
//! pinned schedules, collateral state, and guarantor roster. Read-only; every
//! number is the engine's, including the XLM health ratio the liquidation
//! rule watches.
//!
//! Two shapes over the same per-loan detail (`build_loan_views`):
//!   list     legacy full list, or recent activity plus open loans and totals.
//!   history  paginated — the Borrow page's "Your loans" card, since a
//!            long-standing borrower's closed-loan history only grows.

use axum::{Extension, Json, http::HeaderMap};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::domain;
use super::policy::{self, Policy};
use super::pricing;
use super::registry::{self, Recorded, Reservation};
use super::shared::db_err;
use crate::api::users::shared::{E, require_verified_user};

/// An `xlm_collateral` row in SELECT order: wallet_address, required_stroops,
/// principal_centavos, locked_stroops, status, the three pinned price legs with
/// their timestamp, the ratio the position was struck at, its lock hash, its
/// vault, and whether its return is queued.
type PositionRow = (
    Uuid,
    String,
    i64,
    // principal_centavos — what the coins stand behind (034)
    i64,
    i64,
    String,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    i32,
    Option<String>,
    String,
    bool,
);

#[derive(Serialize)]
pub struct ScheduleView {
    pub installment: i16,
    pub due_at: i64,
    pub principal_due: i64,
    pub interest_due: i64,
    pub principal_paid: i64,
    pub interest_paid: i64,
    pub status: String,
}

#[derive(Serialize)]
pub struct CollateralView {
    /// The vault this position locks into. A resumed lock goes here, not to
    /// whatever vault newer loans use.
    pub contract_id: String,
    /// The loan is over and its XLM is still in the vault, waiting to go home.
    pub return_due: bool,
    /// The borrower can sign for that return now. False while `return_due` means
    /// an administrator has to: the position is in an older vault, or this
    /// engine has no key to vouch for repayments with.
    pub can_claim: bool,
    pub lock_tx_hash: Option<String>,
    pub wallet_address: String,
    pub required_stroops: i64,
    /// The principal these coins stand behind — the whole loan on an
    /// `xlm_collateral` product, the borrower's coin share on a guarantor loan.
    /// The vault measures its ratio against THIS, so a resumed lock submits it
    /// rather than `loan.principal`; submitting the principal is what made the
    /// vault refuse every guarantor coin leg (034).
    pub principal_centavos: i64,
    pub locked_stroops: i64,
    pub status: String,
    /// Collateral value as % of outstanding principal at the live rate.
    pub health_pct: Option<i64>,
    /// True when health has fallen below the policy's liquidation threshold.
    pub liquidatable: bool,
    /// The rate `required_stroops` was struck at, and when the feeds behind
    /// it were read. Pinned at issuance and never recomputed — this is what
    /// lets a borrower (or a reviewer) check the conversion they were given
    /// rather than take it on trust. Null on positions predating migration 025.
    pub priced_centavos_per_xlm: Option<i64>,
    pub priced_at: Option<i64>,
    /// The same pinned quote in the shape the vault contract takes it: the
    /// XLM/USD leg it measures against Reflector (scaled 1e8), the USD/PHP
    /// leg the peso rate was crossed through (centavos), and the ratio it
    /// enforces. A borrower resuming an interrupted lock submits THESE, not a
    /// fresh number — the position is priced once, at issuance.
    pub priced_usd_per_xlm_e8: Option<i64>,
    pub priced_usd_php_centavos: Option<i64>,
    pub collateral_ratio_bps: Option<i32>,
}

#[derive(Serialize)]
pub struct GuarantorView {
    pub username: String,
    pub pledge_amount: i64,
    pub status: String,
}

#[derive(Serialize)]
pub struct LoanView {
    pub id: Uuid,
    pub product: String,
    pub principal: i64,
    pub rate_bps: i32,
    pub term_months: i16,
    pub status: String,
    pub principal_outstanding: i64,
    /// What a `reconciling` loan still needs before it can be marked settled
    /// (033), in centavos; 0 for every other status.
    ///
    /// Served by the engine rather than summed in the browser, and that is not
    /// just house style — it cannot be derived from anything else in this
    /// response. It is the money guarantors and the reserve are still short
    /// after the default, which lives in `loan_recoveries`. Adding up the
    /// unpaid schedule would bill the borrower for months that were never due
    /// and for their own seized deposit a second time.
    pub arrears: i64,
    pub disbursed_at: Option<i64>,
    pub closed_at: Option<i64>,
    pub created_at: i64,
    /// The credit identity the loan was taken under, in hex (062). None when
    /// the borrower had no credit identity.
    pub member_hash: Option<String>,
    /// Where the loan stands with the on-chain loan registry. Left out where
    /// there is no registry, and for a loan it never took.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reservation: Option<Reservation>,
    /// Where to see the loan on Stellar, once that registry has it. Also for a
    /// loan that is older than the registry and was copied into it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<Recorded>,
    pub schedule: Vec<ScheduleView>,
    pub collateral: Option<CollateralView>,
    pub guarantors: Vec<GuarantorView>,
}

#[derive(Serialize)]
pub struct LoansResponse {
    pub repaid_count: i64,
    pub borrowed_total: i64,
    pub loans: Vec<LoanView>,
}

type LoanRow = (
    Uuid,
    String,
    i64,
    i32,
    i16,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    i64,
    Option<String>,
);

/// Four bounded round trips for all the related data, shared by both list shapes,
/// and two more where there is a loan registry.
async fn build_loan_views(
    pool: &PgPool,
    rules: &Policy,
    rows: Vec<LoanRow>,
) -> Result<Vec<LoanView>, E> {
    use std::collections::HashMap;
    if rows.is_empty() {
        return Ok(vec![]);
    }
    let ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    type ScheduleRow = (Uuid, i16, i64, i64, i64, i64, i64, String);
    let schedules: Vec<ScheduleRow> = sqlx::query_as(
        "SELECT loan_id, installment, due_at, principal_due, interest_due, principal_paid, interest_paid, status
           FROM public.loan_schedule WHERE loan_id = ANY($1) ORDER BY loan_id, installment",
    ).bind(&ids).fetch_all(pool).await.map_err(|e| db_err(e, "schedules"))?;
    let now = chrono::Utc::now().timestamp();
    let mut by_loan = HashMap::<Uuid, Vec<ScheduleView>>::new();
    for (
        id,
        installment,
        due_at,
        principal_due,
        interest_due,
        principal_paid,
        interest_paid,
        mut status,
    ) in schedules
    {
        if status == "scheduled"
            && due_at < now
            && (principal_due > principal_paid || interest_due > interest_paid)
        {
            status = "late".into();
        }
        by_loan.entry(id).or_default().push(ScheduleView {
            installment,
            due_at,
            principal_due,
            interest_due,
            principal_paid,
            interest_paid,
            status,
        });
    }
    let positions: Vec<PositionRow> = sqlx::query_as(
        "SELECT loan_id, wallet_address, required_stroops, principal_centavos, locked_stroops, status,
                priced_centavos_per_xlm, priced_at, priced_usd_per_xlm_e8, priced_usd_php_centavos,
                collateral_ratio_bps, lock_tx_hash, contract_id,
                status = 'locked' AND EXISTS (SELECT 1 FROM public.collateral_actions a
                    WHERE a.collateral_id = c.id AND a.action = 'release' AND a.status = 'queued')
           FROM public.xlm_collateral c WHERE loan_id = ANY($1)",
    ).bind(&ids).fetch_all(pool).await.map_err(|e| db_err(e,"collateral"))?;
    let fx = if positions.iter().any(|p| p.5 == "locked") {
        pricing::for_display(pool)
            .await
            .ok()
            .filter(|p| p.live)
            .map(|p| p.centavos_per_xlm)
    } else {
        None
    };
    let mut positions: HashMap<_, _> = positions.into_iter().map(|p| (p.0, p)).collect();
    let guarantees: Vec<(Uuid,String,i64,String)> = sqlx::query_as(
        "SELECT g.loan_id, u.username, g.pledge_amount, g.status FROM public.loan_guarantors g
           JOIN public.users u ON u.id = g.guarantor_id WHERE g.loan_id = ANY($1) ORDER BY g.created_at, g.id",
    ).bind(&ids).fetch_all(pool).await.map_err(|e| db_err(e,"guarantors"))?;
    let mut guarantors = HashMap::<Uuid, Vec<GuarantorView>>::new();
    for (id, username, pledge_amount, status) in guarantees {
        guarantors.entry(id).or_default().push(GuarantorView {
            username,
            pledge_amount,
            status,
        });
    }
    let balances: Vec<(Uuid,i64)> = sqlx::query_as(
        "SELECT loan_id, SUM(amount-refunded)::BIGINT FROM public.loan_recoveries
           WHERE loan_id = ANY($1) AND source IN ('guarantor_deposit','recovery_fund','reserve_fund') GROUP BY loan_id",
    ).bind(&ids).fetch_all(pool).await.map_err(|e| db_err(e,"loan arrears"))?;
    let arrears: HashMap<_, _> = balances.into_iter().collect();
    let mut reservations = registry::reservations(pool, &ids).await?;
    let mut recorded = registry::recorded(pool, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let (
                id,
                product,
                principal,
                rate_bps,
                term_months,
                status,
                outstanding,
                disbursed_at,
                closed_at,
                created_at,
                member_hash,
            ) = row;
            let collateral = positions.remove(&id).map(
                |(
                    _,
                    wallet_address,
                    required_stroops,
                    principal_centavos,
                    locked_stroops,
                    c_status,
                    priced_centavos_per_xlm,
                    priced_at,
                    priced_usd_per_xlm_e8,
                    priced_usd_php_centavos,
                    collateral_ratio_bps,
                    lock_tx_hash,
                    contract_id,
                    return_due,
                )| {
                    // Health = collateral value / outstanding, at the live rate.
                    // Display + liquidation watch; the seize decision itself is an
                    // admin action against the vault, never automatic here.
                    let health_pct = fx.and_then(|rate| {
                        domain::collateral_health(
                            locked_stroops,
                            rate,
                            outstanding,
                            principal,
                            principal_centavos,
                        )
                    });
                    let liquidatable = c_status == "locked"
                        && health_pct.is_some_and(|h| h < rules.params.xlm_liquidation_pct);
                    CollateralView {
                        can_claim: return_due && super::claim::open_for(&contract_id),
                        contract_id,
                        return_due,
                        lock_tx_hash,
                        wallet_address,
                        required_stroops,
                        principal_centavos,
                        locked_stroops,
                        status: c_status,
                        health_pct,
                        liquidatable,
                        priced_centavos_per_xlm,
                        priced_at,
                        priced_usd_per_xlm_e8,
                        priced_usd_php_centavos,
                        collateral_ratio_bps: Some(collateral_ratio_bps),
                    }
                },
            );
            LoanView {
                id,
                product,
                principal,
                rate_bps,
                term_months,
                arrears: if status == "reconciling" {
                    arrears.get(&id).copied().unwrap_or(0)
                } else {
                    0
                },
                status,
                principal_outstanding: outstanding,
                disbursed_at,
                closed_at,
                created_at,
                member_hash,
                reservation: reservations.remove(&id),
                recorded: recorded.remove(&id),
                schedule: by_loan.remove(&id).unwrap_or_default(),
                collateral,
                guarantors: guarantors.remove(&id).unwrap_or_default(),
            }
        })
        .collect())
}

#[derive(Deserialize, Default)]
pub struct Scope {
    #[serde(default)]
    recent: bool,
}

pub async fn list(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    axum::extract::Query(scope): axum::extract::Query<Scope>,
) -> Result<Json<LoansResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;

    let rules = policy::active(&pool).await?;

    let loan_rows: Vec<LoanRow> = sqlx::query_as(
        "SELECT id, product, principal, rate_bps, term_months, status,
                principal_outstanding, disbursed_at, closed_at, created_at, encode(member_hash, 'hex')
           FROM public.loans
          WHERE borrower_id = $1 AND (NOT $2
            OR status IN ('active','pending','reconciling','defaulted')
            -- However old: its XLM is still waiting to be signed for.
            OR id IN (SELECT c.loan_id FROM public.xlm_collateral c
                       JOIN public.collateral_actions a ON a.collateral_id = c.id
                       WHERE c.user_id = $1 AND c.status = 'locked'
                         AND a.action = 'release' AND a.status = 'queued')
            OR id IN (SELECT id FROM public.loans WHERE borrower_id=$1
                       ORDER BY created_at DESC, id LIMIT 6)
            OR id IN (SELECT id FROM public.loans WHERE borrower_id=$1 AND disbursed_at IS NOT NULL
                       ORDER BY disbursed_at DESC, id LIMIT 6))
          ORDER BY created_at DESC, id",
    )
    .bind(user_id)
    .bind(scope.recent)
    .fetch_all(&pool)
    .await
    .map_err(|e| db_err(e, "loans"))?;

    let loans = build_loan_views(&pool, &rules, loan_rows).await?;

    let (repaid_count, borrowed_total) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status='closed'),
                COALESCE(SUM(principal) FILTER (WHERE disbursed_at IS NOT NULL),0)::BIGINT
           FROM public.loans WHERE borrower_id=$1",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .map_err(|e| db_err(e, "lifetime totals"))?;
    Ok(Json(LoansResponse {
        loans,
        repaid_count,
        borrowed_total,
    }))
}

// ---- history: paginated, for the Borrow page's "Your loans" card ----

fn default_page() -> i64 {
    1
}
/// Fixed server-side, same rationale as deposits_list::PAGE_SIZE.
const PAGE_SIZE: i64 = 6;

#[derive(Deserialize)]
pub struct HistoryRequest {
    #[serde(default = "default_page")]
    page: i64,
}

#[derive(Serialize)]
pub struct LoansHistoryResponse {
    pub items: Vec<LoanView>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    pub total_pages: i64,
}

pub async fn history(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(q): Json<HistoryRequest>,
) -> Result<Json<LoansHistoryResponse>, E> {
    let user_id = require_verified_user(&pool, &headers).await?;

    let rules = policy::active(&pool).await?;

    let page = q.page.max(1);
    let offset = (page - 1) * PAGE_SIZE;

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.loans WHERE borrower_id = $1")
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .map_err(|e| db_err(e, "loans count"))?;

    let loan_rows: Vec<LoanRow> = sqlx::query_as(
        "SELECT id, product, principal, rate_bps, term_months, status,
                principal_outstanding, disbursed_at, closed_at, created_at, encode(member_hash, 'hex')
           FROM public.loans
          WHERE borrower_id = $1
          ORDER BY created_at DESC, id
          LIMIT $2 OFFSET $3",
    )
    .bind(user_id)
    .bind(PAGE_SIZE)
    .bind(offset)
    .fetch_all(&pool)
    .await
    .map_err(|e| db_err(e, "loans page"))?;

    let items = build_loan_views(&pool, &rules, loan_rows).await?;

    let total_pages = if total == 0 {
        1
    } else {
        (total + PAGE_SIZE - 1) / PAGE_SIZE
    };

    Ok(Json(LoansHistoryResponse {
        items,
        total,
        page,
        page_size: PAGE_SIZE,
        total_pages,
    }))
}
