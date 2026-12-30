//! POST /loans/apply — the shape of every money handler (blueprint §3.2):
//!
//!   L0 transport   require_verified_user (+ CSRF middleware, rate limits)
//!   L1 input       product whitelist, centavos > 0, term in range
//!   L2 domain      PURE checks on locked snapshots: band cap, 90% LTV,
//!                  120% collateral, one-open-loan, the 50% borrower-cover
//!                  floor, pledge coverage
//!   L3 database    row locks + the walls: one-open-loan unique index,
//!                  badge/backing CHECKs, guarantor-cap trigger, balance
//!                  trigger, borrower-cover CHECK
//!
//! The client posts INTENT (product, amount, term, guarantors, and which of
//! its own legs should carry how much); the engine decides legality and price
//! from its own data. Nothing the client sends is believed about money — the
//! cover it asks for is settled against policy by `domain::plan_cover`, the
//! stroops behind an XLM leg are derived from the engine's own agreed rate,
//! and a deposit leg is only real once the lots actually freeze.

use axum::{Extension, Json, http::{HeaderMap, StatusCode}};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::domain;
use super::ledger::{EventDraft, commit_event};
use super::lots;
use super::policy;
use super::pricing;
use super::registry::{self as loan_registry, Reservation};
use super::shared::{
    db_err, disburse, has_unsettled_default, ledger_err, require_cash, validate_centavos, validate_product,
};
use crate::api::kyc::registry::{self, Refusal};
use crate::api::users::shared::{E, require_verified_user};
use crate::api::wallets::identity;
use crate::infra::stellar;

#[derive(Deserialize, Serialize, PartialEq)]
struct AcceptedTerms {
    policy_id: i64,
    rate_bps: i32,
    deposit_hold: i64,
    stroops: i64,
    accepted: bool,
}

#[derive(Deserialize)]
pub struct GuarantorAsk {
    username: String,
    /// Centavos this guarantor is asked to pledge.
    pledge_amount: i64,
}

#[derive(Deserialize)]
pub struct ApplyInput {
    consent: Option<AcceptedTerms>,
    product: String,
    /// Whole centavos.
    amount: i64,
    term_months: i16,
    /// Which of the caller's connected wallets will lock, when a leg of this
    /// loan rests on XLM — the whole of an xlm_collateral loan, or the
    /// borrower's own XLM share of a guarantor loan.
    #[serde(default)]
    wallet_id: Option<Uuid>,
    /// guarantor only: 1..=`guarantors_max` people to invite.
    #[serde(default)]
    guarantors: Vec<GuarantorAsk>,
    /// guarantor only, INTENT: how much of the principal the borrower wants
    /// their own deposit to carry. Centavos.
    #[serde(default)]
    deposit_cover: i64,
    /// guarantor only, INTENT: how much of the principal the borrower wants
    /// their own XLM to carry. Centavos — NOT stroops, and not the
    /// over-collateralized figure. The engine prices it and derives the
    /// stroops that must be locked to carry it at the policy ratio.
    #[serde(default)]
    xlm_cover: i64,
}

#[derive(Serialize)]
pub struct ApplyResponse {
    pub loan_id: Uuid,
    pub status: &'static str,
    pub rate_bps: i32,
    /// The principal recorded, in whole centavos. Echoed back because an
    /// xlm_collateral lock has to name the principal it covers on-chain, and
    /// that number must be the engine's, not the form's.
    pub principal: i64,
    /// xlm_collateral: what the wallet must lock, and where.
    pub required_stroops: Option<i64>,
    /// The principal the coins stand behind, which is NOT always the loan's
    /// principal — a guarantor loan's coin leg covers only the borrower's
    /// share. The vault measures its ratio against this, so the lock must
    /// submit it rather than `principal` (034).
    pub collateral_principal_centavos: Option<i64>,
    pub collateral_contract: Option<String>,
    /// xlm_collateral: the agreed rate that requirement was struck at, when
    /// the feeds were read, and how they were reconciled — pinned, so the
    /// borrower can check the number the engine used rather than trust it.
    pub priced_centavos_per_xlm: Option<i64>,
    pub priced_at: Option<i64>,
    pub price_method: Option<String>,
    /// xlm_collateral: the two legs the vault contract is handed with the
    /// lock — the XLM/USD it measures against Reflector (scaled 1e8) and the
    /// USD/PHP the peso rate was crossed through (centavos) — plus the ratio
    /// it will enforce. The wallet submits these verbatim; the contract
    /// refuses the lock if the feed disagrees or the legs don't support the
    /// peso rate, so there is no number here the client can usefully invent.
    pub priced_usd_per_xlm_e8: Option<i64>,
    pub priced_usd_php_centavos: Option<i64>,
    pub collateral_ratio_bps: Option<i32>,
    /// guarantor: how the loan ended up backed, as the engine settled it.
    /// `cover_required` is the policy floor, the two legs are what the
    /// borrower actually carries, and `guarantor_gap` is what the invitees
    /// must pledge between them. Echoed so the screen shows the engine's
    /// arithmetic rather than repeating its own.
    pub cover_required: Option<i64>,
    pub cover_deposit: Option<i64>,
    pub cover_xlm: Option<i64>,
    pub guarantor_gap: Option<i64>,
    /// The loan has to be reserved on the loan registry before anything is
    /// locked or paid. Left out where there is no registry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reservation: Option<Reservation>,
    pub message: &'static str,
}

/// What the borrower must lock on chain, and the pinned numbers the wallet
/// submits with the lock.
struct XlmLeg {
    /// What this leg stands behind; echoed to the client for the lock.
    covered_centavos: i64,
    required_stroops: i64,
    contract: String,
    ratio_bps: i32,
    usd_per_xlm_e8: i64,
    usd_php_centavos: i64,
}

/// Opens the borrower's XLM position for `covered_centavos` of principal.
///
/// Extracted because two products now take a leg on coins: an xlm_collateral
/// loan, where the leg carries the whole principal, and a guarantor loan,
/// where it carries whatever share of the borrower's own 50% they chose to
/// put in XLM. The over-collateralization applies to the leg, not to the
/// loan — 120% of what these coins are standing behind — so passing the
/// covered amount is the whole difference between the two callers.
async fn open_xlm_position(
    tx: &mut Transaction<'_, Postgres>,
    loan_id: Uuid,
    user_id: Uuid,
    wallet_id: Option<Uuid>,
    covered_centavos: i64,
    params: &policy::PolicyParams,
    priced: &pricing::Priced,
) -> Result<XlmLeg, E> {
    let contract = stellar::contract_id().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "XLM collateral is not enabled on this deployment yet",
    ))?;
    let wallet_id = wallet_id.ok_or((
        StatusCode::UNPROCESSABLE_ENTITY,
        "Choose which connected wallet will lock the collateral",
    ))?;
    // Only a KYC-anchored, ownership-proven wallet may collateralize. The
    // wallet row and its address stay locked until this position commits, so
    // an unlink waits for it and another member's claim then sees it.
    let address = crate::api::wallets::reserve_for_collateral(tx, user_id, wallet_id)
        .await
        .map_err(|e| db_err(e, "wallet lookup"))?;
    let address = address.ok_or((
        StatusCode::UNPROCESSABLE_ENTITY,
        "That wallet isn't connected to your account",
    ))?;

    // Both legs, or no loan: the vault contract measures the dollar leg
    // against Reflector and refuses a peso rate the legs don't support, so a
    // quote missing one is a lock the chain would bounce. `for_issuance` has
    // already refused this case — this is the wall behind it, not a second
    // opinion.
    let (usd_per_xlm_e8, usd_php_centavos) = priced.checkable_legs().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "XLM pricing is unavailable — no independent price feeds agree right now",
    ))?;
    let required_stroops = domain::required_collateral_stroops(
        covered_centavos,
        params.xlm_min_collateral_pct,
        priced.centavos_per_xlm,
    );
    // The contract counts the ratio in basis points; policy states it in whole
    // percent. The vault enforces its OWN configured ratio, so if policy is
    // raised without reconfiguring the contract the engine simply asks for
    // more than the chain requires — never less. Lowering policy below the
    // vault's ratio is what would strand borrowers at the lock, and the vault
    // is the wall there by design.
    let ratio_bps = (params.xlm_min_collateral_pct * 100) as i32;

    // The rate is pinned with the position, not looked up again later:
    // "priced at issuance" (SOW §3.8) means a later price move never rewrites
    // what this borrower was asked to lock.
    let collateral_id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.xlm_collateral
            (loan_id, user_id, wallet_address, required_stroops, status,
             priced_centavos_per_xlm, priced_at,
             priced_usd_per_xlm_e8, priced_usd_php_centavos, collateral_ratio_bps,
             principal_centavos, contract_id)
         VALUES ($1, $2, $3, $4, 'pending', $5, $6, $7, $8, $9, $10, $11)
         RETURNING id",
    )
    .bind(loan_id)
    .bind(user_id)
    .bind(&address)
    .bind(required_stroops)
    .bind(priced.centavos_per_xlm)
    .bind(priced.as_of)
    .bind(usd_per_xlm_e8)
    .bind(usd_php_centavos)
    .bind(ratio_bps)
    // What these coins stand behind — the whole loan on an `xlm_collateral`
    // product, the borrower's coin share on a guarantor loan. Recorded so the
    // lock can submit the same number `required_stroops` was sized against;
    // submitting the full principal for a guarantor leg is what made the vault
    // refuse every one of them (034).
    .bind(covered_centavos)
    // The vault it locks into stays with it for life, whatever vault later
    // loans use (061).
    .bind(&contract)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| db_err(e, "insert collateral"))?;

    // Which feed said what, one row each (027). This is the evidence the
    // borrower's custody record and the proof page read back, and it is kept
    // queryable — "how often did this feed sit outside the band" is a question
    // the database should be able to answer, not one that needs every row
    // unpacked in application code.
    for source in &priced.sources {
        sqlx::query(
            "INSERT INTO public.collateral_price_sources
                (collateral_id, name, centavos_per_xlm, leg, deviation_bps, used)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(collateral_id)
        .bind(&source.name)
        .bind(source.centavos_per_xlm)
        .bind(source.leg)
        .bind(source.deviation_bps)
        .bind(source.used)
        .execute(&mut **tx)
        .await
        .map_err(|e| db_err(e, "insert price source"))?;
    }

    // The summary in the notebook (D9): the agreed number, when it was read,
    // and how much of the principal these coins are standing behind — which on
    // a guarantor loan is a share, not the whole.
    commit_event(
        tx,
        EventDraft {
            kind: "collateral_priced",
            user_id: Some(user_id),
            loan_id: Some(loan_id),
            deposit_id: None,
            rail_ref: None,
            payload: serde_json::json!({
                "centavos_per_xlm": priced.centavos_per_xlm,
                "usd_php_centavos": priced.usd_php_centavos,
                "usd_per_xlm_e8": usd_per_xlm_e8,
                "as_of": priced.as_of,
                "method": priced.method,
                "covered_centavos": covered_centavos,
                "min_collateral_pct": params.xlm_min_collateral_pct,
                "collateral_ratio_bps": ratio_bps,
                "required_stroops": required_stroops,
                "sources_used": priced.sources.iter().filter(|s| s.used).count(),
                "sources_read": priced.sources.len(),
                "unavailable": priced.failures.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            }),
            actor_id: Some(user_id),
        },
        &[],
    )
    .await
    .map_err(|e| ledger_err(e, "collateral_priced"))?;

    Ok(XlmLeg {
        covered_centavos,
        required_stroops,
        contract,
        ratio_bps,
        usd_per_xlm_e8,
        usd_php_centavos,
    })
}

pub async fn apply(
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    Json(p): Json<ApplyInput>,
) -> Result<Json<ApplyResponse>, E> {
    // L0
    let user_id = require_verified_user(&pool, &headers).await?;

    // L1
    let product = validate_product(p.product.trim())?;
    let amount = validate_centavos(p.amount)?;

    let rules = policy::active(&pool).await?;
    let params = rules.params.clone();
    if p.term_months < params.term_months.min || p.term_months > params.term_months.max {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "Term must be between 3 and 12 months"));
    }
    if amount < params.min_loan {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "Amount is below the minimum loan"));
    }

    // The credit identity contract has to say yes before a loan is written down.
    // Network I/O, so it is asked before the transaction, like the price below.
    let check = registry::check_contract(&pool, user_id).await.map_err(Refusal::borrower)?;

    // XLM collateral is priced from live feeds, and reading feeds is network
    // I/O: it happens BEFORE the transaction opens, never with row locks held
    // (blueprint §3.3, the same rule the Horizon call in collateral.rs
    // follows). Fails closed — no agreement between independent feeds, no
    // loan, rather than a loan struck at a price nobody can vouch for.
    //
    // Two products can rest on XLM now: the whole of an xlm_collateral loan,
    // and the borrower's own share of a guarantor loan when they choose to
    // carry part of it in coins. Both need a price agreed before the
    // transaction opens, and both refuse the loan if no feeds agree.
    let needs_xlm_leg =
        product == "xlm_collateral" || (product == "guarantor" && p.xlm_cover > 0);
    let priced = if needs_xlm_leg {
        // Cheap refusals first: no point asking six providers for a price
        // for a leg this deployment can't issue anyway.
        stellar::contract_id().ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "XLM collateral is not enabled on this deployment yet",
        ))?;
        Some(pricing::for_issuance(&pool).await?)
    } else {
        None
    };

    let mut tx = pool.begin().await.map_err(|e| db_err(e, "begin apply"))?;

    // L3 first (locks before decisions): the borrower row serializes
    // concurrent applies by the same account; the one-open-loan unique index
    // is the wall behind it.
    sqlx::query("SELECT id FROM public.users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| db_err(e, "lock borrower"))?;
    registry::require_current(&mut tx, user_id).await?;
    // The credit identity this loan is recorded under for life (062), read here
    // and never taken from the request. It is the member's, so it doesn't change
    // with the wallet or with a renewal. Without a registry, members were
    // approved by hand and have none; the check above already refused a registry
    // that is set but unusable.
    let member_hash = match identity::registry() {
        None => None,
        Some(registry) => Some(
            identity::confirmed_member(&mut *tx, user_id, &registry)
                .await
                .map_err(|e| db_err(e, "borrower identity"))?
                .ok_or((StatusCode::FORBIDDEN, "Current credit identity verification required"))?,
        ),
    };

    // An unsettled obligation of any shape blocks a new loan. Two of these are
    // not "open" in the everyday sense but are obligations all the same:
    //
    //   `reconciling` — a defaulted loan an admin reopened for settlement (033).
    //     The borrower is still working it down, and lending to them again
    //     mid-settlement is exactly what this rule exists to prevent.
    //   `defaulted`   — walked away from and never made good. This one used to
    //     fall through: a borrower who defaulted and was never reopened could
    //     apply again the same day, which made default the cheapest way to
    //     stop paying. A default is settled by reconciling it, not by waiting.
    //
    // `closed` and `reconciled` both mean the obligation is discharged — repaid
    // as agreed, or settled after default — and neither blocks. That is the
    // whole point of settling.
    let has_open: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.loans
          WHERE borrower_id = $1
            AND status IN ('pending','active','reconciling','defaulted'))",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db_err(e, "open loan check"))?;
    if has_open {
        return Err((
            StatusCode::CONFLICT,
            "You have an outstanding loan — settle it before borrowing again",
        ));
    }

    // L2: everything below is a pure function of data we just locked/loaded.
    let score: i16 = sqlx::query_scalar("SELECT score FROM public.credit_scores WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| db_err(e, "credit score"))?
        .unwrap_or(50);
    let band = domain::band_for(score, &params).ok_or((
        StatusCode::FORBIDDEN,
        "Your credit score doesn't qualify for a loan yet",
    ))?;
    let rate = domain::rate_bps(product, band);
    let cap = domain::cap_for(product, band, &params);
    if amount > cap {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "Amount exceeds your credit-score cap for this product"));
    }

    // The 50% rule (SOW §4.1), settled before the loan row exists because the
    // borrower's own share is part of what the loan IS. Pure arithmetic on
    // policy and the client's stated intent — the client says how much each of
    // its legs should carry, and every consequence below is derived from the
    // plan this returns, never from a number the client sent.
    let cover = if product == "guarantor" {
        Some(
            domain::plan_cover(amount, p.deposit_cover, p.xlm_cover, params.borrower_cover_min_pct)
                .map_err(|e| match e {
                    // The numbers themselves stay out of the message, as with
                    // the guarantor cap above: the floor is policy data and the
                    // quote endpoint already shows the live figure.
                    domain::CoverError::BelowFloor { .. } => (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "You must cover at least half of this loan yourself, from your own deposit or your own XLM",
                    ),
                    domain::CoverError::NoGapLeft => (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "You're covering the whole loan yourself — apply for a deposit-backed or XLM loan instead",
                    ),
                    domain::CoverError::Invalid => (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Your cover can't be negative or add up to more than the loan",
                    ),
                })?,
        )
    } else {
        None
    };
    let cover_total = cover.as_ref().map(|c| c.total).unwrap_or(0);

    let terms = AcceptedTerms {
        policy_id: rules.id,
        rate_bps: rate,
        deposit_hold: if product == "deposit_backed" {
            domain::required_deposit_collateral(amount, params.deposit_ltv_pct)
        } else { cover.as_ref().map_or(0, |v| v.deposit) },
        stroops: priced.as_ref().map_or(0, |price| {
            let leg = cover.as_ref().map_or(amount, |v| v.xlm);
            domain::required_collateral_stroops(leg, params.xlm_min_collateral_pct, price.centavos_per_xlm)
        }),
        accepted: true,
    };
    if p.consent.as_ref() != Some(&terms) {
        return Err((StatusCode::CONFLICT, "Review the latest quote and confirm the amounts before applying."));
    }

    let loan_id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.loans
            (borrower_id, product, principal, rate_bps, term_months, policy_version,
             borrower_cover_centavos, member_hash, status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'pending')
         RETURNING id",
    )
    .bind(user_id)
    .bind(product)
    .bind(amount)
    .bind(rate)
    .bind(p.term_months)
    .bind(rules.id)
    .bind(cover_total)
    .bind(&member_hash)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if e.as_database_error().is_some_and(|d| d.is_unique_violation()) {
            // idx_loans_one_open_per_borrower beat a race the row lock missed.
            // That index covers pending/active only; the wider check above is
            // what catches an unsettled default, and it runs under the
            // borrower row lock, so it needs no index behind it.
            return (
                StatusCode::CONFLICT,
                "You have an outstanding loan — settle it before borrowing again",
            );
        }
        db_err(e, "insert loan")
    })?;

    // Consent + application recorded as an event (D1): the exact terms the
    // borrower saw and accepted, in the notebook forever.
    commit_event(
        &mut tx,
        EventDraft {
            kind: "loan_applied",
            user_id: Some(user_id),
            loan_id: Some(loan_id),
            deposit_id: None,
            rail_ref: None,
            payload: serde_json::json!({
                "product": product, "amount": amount, "term_months": p.term_months,
                "rate_bps": rate, "score": score, "consent": terms, "wallet_id": p.wallet_id,
                "deposit_cover": p.deposit_cover, "xlm_cover": p.xlm_cover,
                "member_hash": member_hash.as_ref().map(hex::encode),
                "identity_check": check.evidence(),
                "pledges": p.guarantors.iter().map(|g| g.pledge_amount).collect::<Vec<_>>()
            }),
            actor_id: Some(user_id),
        },
        &[],
    )
    .await
    .map_err(|e| ledger_err(e, "loan_applied"))?;

    let has_registry = loan_registry::active()?.is_some();
    let mut response = match product {
        "deposit_backed" => {
            // Freeze >= amount/LTV of the borrower's own deposit as collateral,
            // then fund immediately — the pool risks (almost) nothing. With a
            // loan registry the payout waits for it (`progress`), and an
            // amount the pool can't lend is still refused right here.
            let required = domain::required_deposit_collateral(amount, params.deposit_ltv_pct);
            lots::freeze_user_lots(&mut tx, user_id, required, "collateral", loan_id)
                .await
                .map_err(|_| (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Not enough withdrawable deposit — you can borrow up to 90% of what you've deposited",
                ))?;
            if has_registry {
                require_cash(&mut tx, amount).await?;
            } else {
                disburse(&mut tx, &check, loan_id, user_id, amount, rate, p.term_months).await?;
            }
            ApplyResponse {
                loan_id,
                status: if has_registry { "pending" } else { "active" },
                rate_bps: rate,
                principal: amount,
                required_stroops: None,
                collateral_principal_centavos: None,
                collateral_contract: None,
                priced_centavos_per_xlm: None,
                priced_at: None,
                price_method: None,
                priced_usd_per_xlm_e8: None,
                priced_usd_php_centavos: None,
                collateral_ratio_bps: None,
                cover_required: None,
                cover_deposit: None,
                cover_xlm: None,
                guarantor_gap: None,
                reservation: None,
                message: "Loan approved and disbursed — your backing deposit is locked until it's repaid",
            }
        }
        "xlm_collateral" => {
            let priced = priced.expect("xlm_collateral is priced before the transaction opens");
            // The leg carries the whole principal on this product.
            let leg = open_xlm_position(
                &mut tx, loan_id, user_id, p.wallet_id, amount, &params, &priced,
            )
            .await?;

            ApplyResponse {
                loan_id,
                status: "pending",
                rate_bps: rate,
                principal: amount,
                required_stroops: Some(leg.required_stroops),
                collateral_principal_centavos: Some(leg.covered_centavos),
                collateral_contract: Some(leg.contract),
                priced_centavos_per_xlm: Some(priced.centavos_per_xlm),
                priced_at: Some(priced.as_of),
                priced_usd_per_xlm_e8: Some(leg.usd_per_xlm_e8),
                priced_usd_php_centavos: Some(leg.usd_php_centavos),
                collateral_ratio_bps: Some(leg.ratio_bps),
                price_method: Some(priced.method),
                cover_required: None,
                cover_deposit: None,
                cover_xlm: None,
                guarantor_gap: None,
                reservation: None,
                message: "Lock the required XLM from your wallet, then confirm — the loan disburses once the chain shows it",
            }
        }
        "guarantor" => {
            let cover = cover.expect("guarantor cover is planned before the loan row is written");

            // ---- the borrower's own half, before anyone is asked to vouch --
            //
            // Deposit leg first: it settles synchronously, so a borrower who
            // cannot actually cover what they claimed is refused here rather
            // than after invitations have gone out.
            if cover.deposit > 0 {
                lots::freeze_user_lots(&mut tx, user_id, cover.deposit, "collateral", loan_id)
                    .await
                    .map_err(|_| (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Not enough withdrawable deposit for the share you're covering yourself",
                    ))?;
            }
            // Coin leg: priced and pinned now, locked on chain afterwards. The
            // 120% ratio applies to this leg alone — the share it stands
            // behind — not to the whole loan.
            let xlm_leg = if cover.xlm > 0 {
                let priced = priced
                    .as_ref()
                    .expect("an XLM cover leg is priced before the transaction opens");
                Some(open_xlm_position(
                    &mut tx, loan_id, user_id, p.wallet_id, cover.xlm, &params, priced,
                )
                .await?)
            } else {
                None
            };

            if p.guarantors.is_empty() || p.guarantors.len() as i64 > params.guarantors_max {
                // Deliberately doesn't name the exact number: the cap is
                // policy data (D8) and can change (guarantors_max 3 -> 2 in
                // migration 024) without this &'static str being able to
                // follow along — the quote/apply forms already show the
                // live number, this message only needs to explain the shape
                // of the rejection.
                return Err((StatusCode::UNPROCESSABLE_ENTITY, "Invite at least 1 guarantor, up to your policy's guarantor limit"));
            }
            let mut total_pledged: i64 = 0;
            let mut seen: Vec<Uuid> = Vec::new();
            for ask in &p.guarantors {
                let pledge = validate_centavos(ask.pledge_amount)?;
                // No one guarantor is asked for more than the whole uncovered
                // share: past that, a pledge only freezes more of their deposit
                // than any default could ever claim. The total may still run
                // above the gap — an extra guarantor is what lets the loan
                // survive one of them declining.
                if pledge > cover.guarantor_gap {
                    return Err((
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "A guarantor can't be asked to pledge more than the share you aren't covering yourself",
                    ));
                }
                total_pledged += pledge;
                // A guarantor must be a real, KYC-verified member — the same
                // gate the borrower passed.
                let matches: Vec<(Uuid, bool)> = sqlx::query_as(
                    "SELECT u.id, u.role='Admin' OR (u.role='User' AND EXISTS (
                         SELECT 1 FROM public.kyc_submissions k WHERE k.user_id=u.id AND k.status='approved'
                     )) FROM public.users u WHERE lower(btrim(username)) = lower(btrim($1)) LIMIT 2",
                )
                .bind(ask.username.trim()).fetch_all(&mut *tx).await.map_err(|e| db_err(e,"guarantor lookup"))?;
                let gid = match matches.as_slice() {
                    [(id, true)] => *id,
                    _ => return Err((StatusCode::UNPROCESSABLE_ENTITY,
                        "This username does not identify one verified guarantor. Confirm it before continuing.")),
                };
                if gid == user_id {
                    return Err((StatusCode::UNPROCESSABLE_ENTITY, "You can't guarantee your own loan"));
                }
                // Says only that they can't, not why: whether someone else
                // has defaulted is theirs to tell, not this form's.
                if has_unsettled_default(&mut tx, gid).await? {
                    return Err((
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "A guarantor you named can't guarantee a loan right now",
                    ));
                }
                if seen.contains(&gid) {
                    return Err((StatusCode::UNPROCESSABLE_ENTITY, "Each guarantor can only be invited once"));
                }
                seen.push(gid);

                sqlx::query(
                    "INSERT INTO public.loan_guarantors (loan_id, guarantor_id, pledge_amount)
                     VALUES ($1, $2, $3)",
                )
                .bind(loan_id)
                .bind(gid)
                .bind(pledge)
                .execute(&mut *tx)
                .await
                .map_err(|e| db_err(e, "insert guarantor"))?;
            }
            // Guarantors carry only what the borrower did not: the gap left
            // after their own deposit and coins, never the whole principal.
            if total_pledged < cover.guarantor_gap {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Guarantor pledges must add up to the share you aren't covering yourself",
                ));
            }

            ApplyResponse {
                loan_id,
                status: "pending",
                rate_bps: rate,
                principal: amount,
                required_stroops: xlm_leg.as_ref().map(|l| l.required_stroops),
                collateral_principal_centavos: xlm_leg.as_ref().map(|l| l.covered_centavos),
                collateral_contract: xlm_leg.as_ref().map(|l| l.contract.clone()),
                priced_centavos_per_xlm: priced.as_ref().map(|q| q.centavos_per_xlm),
                priced_at: priced.as_ref().map(|q| q.as_of),
                price_method: priced.as_ref().map(|q| q.method.clone()),
                priced_usd_per_xlm_e8: xlm_leg.as_ref().map(|l| l.usd_per_xlm_e8),
                priced_usd_php_centavos: xlm_leg.as_ref().map(|l| l.usd_php_centavos),
                collateral_ratio_bps: xlm_leg.as_ref().map(|l| l.ratio_bps),
                cover_required: Some(cover.required),
                cover_deposit: Some(cover.deposit),
                cover_xlm: Some(cover.xlm),
                guarantor_gap: Some(cover.guarantor_gap),
                reservation: None,
                message: if xlm_leg.is_some() {
                    "Invitations sent — lock your XLM, and the loan disburses once that and your guarantors' pledges are both in"
                } else {
                    "Invitations sent — the loan disburses once your guarantors accept and their pledges cover the rest"
                },
            }
        }
        _ => unreachable!("validate_product whitelists"),
    };

    // The registry is told exactly what was just saved, in the same transaction:
    // there is no loan it doesn't hear about, and none it hears about twice.
    let reserving = loan_registry::reserve(&mut tx, loan_id).await?;
    if reserving {
        response.reservation = Some(Reservation::WAITING);
        response.message = match (product, response.required_stroops) {
            ("deposit_backed", _) => "Application received — we're reserving your loan on Stellar, and it's paid out right after",
            ("guarantor", None) => "Invitations sent — your loan is being reserved on Stellar, and is paid out once your guarantors accept",
            ("guarantor", Some(_)) => "Invitations sent — we're reserving your loan on Stellar, and then you can lock your XLM",
            _ => "Application received — we're reserving your loan on Stellar, and then you can lock your XLM",
        };
    }

    tx.commit().await.map_err(|e| db_err(e, "commit apply"))?;
    tracing::info!(%user_id, %loan_id, product, amount, "loan application recorded");
    if reserving {
        loan_registry::wake(&pool).await;
    }
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        kyc::regression as kyc,
        lending::{admin, deposit, loans, public, rails, regression},
    };
    use axum::extract::{Path, Query};
    use serde_json::{from_value, json};

    /// Has its own run in scripts/check_integration.sh. A loan takes a credit
    /// identity only where a registry is configured, and the other checks run
    /// without one.
    #[tokio::test]
    #[ignore = "requires a disposable PLR_TEST_DATABASE_URL and the test registry in CREDIT_IDENTITY_CONTRACT_ID"]
    async fn a_loan_keeps_its_borrowers_credit_identity() {
        let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap()).await.unwrap();
        let registry = identity::registry().unwrap();
        assert_eq!(registry, kyc::test_registry());
        let network = stellar::stand_in::Network::start(&pool).await;
        let rules = policy::active(&pool).await.unwrap().id;
        // The hash in the request is not the borrower's. Nothing may read it.
        let borrow = async |h: &HeaderMap| {
            let input = json!({"product":"deposit_backed","amount":60000,"term_months":3,"member_hash":"00".repeat(32),
                "consent":{"policy_id":rules,"rate_bps":200,"deposit_hold":66667,"stroops":0,"accepted":true}});
            apply(Extension(pool.clone()), h.clone(), Json(from_value(input).unwrap())).await.map(|r| r.0.loan_id)
        };
        // What the loan and its application event say.
        let recorded = async |loan: Uuid| -> (Option<Vec<u8>>, Option<String>) {
            sqlx::query_as(
                "SELECT l.member_hash, (SELECT e.payload->>'member_hash' FROM ledger_events e
                    WHERE e.loan_id=l.id AND e.kind='loan_applied') FROM loans l WHERE l.id=$1",
            )
            .bind(loan)
            .fetch_one(&pool)
            .await
            .unwrap()
        };

        // Approved by hand, so there is no identity: no loan either.
        let (by_hand, _, by_hand_h) = regression::member(&pool, "User").await;
        assert_eq!(borrow(&by_hand_h).await.unwrap_err().0, StatusCode::FORBIDDEN);
        let refused: i64 = sqlx::query_scalar("SELECT count(*) FROM loans WHERE borrower_id=$1")
            .bind(by_hand)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(refused, 0);

        let (user, h, _) = kyc::enroll(&pool, "loan-doc-210", "loan-person-210", 210, 500).await;
        let (other, _, _) = kyc::enroll(&pool, "loan-doc-211", "loan-person-211", 211, 501).await;
        let hash = identity::confirmed_member(&pool, user, &registry).await.unwrap().unwrap();
        network.says(&hash, Some("Verified"));
        let others = identity::confirmed_member(&pool, other, &registry).await.unwrap().unwrap();
        assert_ne!(hash, others);
        let hex = hex::encode(&hash);
        let (claim, payment) = regression::payment(&pool, user, None).await;
        deposit::credit(&pool, user, &claim, rails::Captured { payment, rail: "stripe" }).await.unwrap();

        let first = borrow(&h).await.unwrap();
        assert_eq!(recorded(first).await, (Some(hash.clone()), Some(hex.clone())));

        // Settled, renewed through a second wallet, and the first one removed:
        // the next loan is still under the same identity.
        sqlx::query("UPDATE loans SET status='closed',principal_outstanding=0 WHERE id=$1")
            .bind(first)
            .execute(&pool)
            .await
            .unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&[212; 32]);
        let second_wallet = stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes());
        sqlx::query("INSERT INTO wallets(user_id,address,source,status) VALUES($1,$2,'user_added','active')")
            .bind(user)
            .bind(format!("{second_wallet}"))
            .execute(&pool)
            .await
            .unwrap();
        let (attempt, proof) = kyc::renewal(&pool, user, &h, "loan-doc-210", "loan-person-210", 212).await;
        assert_eq!(kyc::finish(&pool, &h, &proof).await, StatusCode::ACCEPTED);
        kyc::confirmed(&pool, attempt, 502).await;
        sqlx::query("UPDATE wallets SET status='disconnected',disconnected_at=1 WHERE user_id=$1 AND address<>$2")
            .bind(user)
            .bind(format!("{second_wallet}"))
            .execute(&pool)
            .await
            .unwrap();
        let revision: i64 = sqlx::query_scalar("SELECT revision FROM credit_identities WHERE user_id=$1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(revision, 2);
        let second = borrow(&h).await.unwrap();
        assert_eq!(recorded(second).await, (Some(hash.clone()), Some(hex.clone())));

        // The database refuses another member's identity, and any change.
        let set = async |loan: Uuid, to: Option<&Vec<u8>>| {
            sqlx::query("UPDATE loans SET member_hash=$2 WHERE id=$1").bind(loan).bind(to).execute(&pool).await
        };
        let old_loan = async |to: Option<&Vec<u8>>| {
            sqlx::query_scalar::<_, Uuid>(
                "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,status,member_hash)
                 VALUES($1,'deposit_backed',60000,200,3,$2,'closed',$3) RETURNING id",
            )
            .bind(user)
            .bind(rules)
            .bind(to)
            .fetch_one(&pool)
            .await
        };
        assert!(set(second, Some(&others)).await.is_err());
        assert!(set(second, None).await.is_err());
        assert!(old_loan(Some(&others)).await.is_err());
        // A loan from before 062 can be filled in once, with the borrower's own.
        let old = old_loan(None).await.unwrap();
        assert!(set(old, Some(&others)).await.is_err());
        set(old, Some(&hash)).await.unwrap();
        assert!(set(old, None).await.is_err());

        // The borrower and Operations see it. The public loan book doesn't.
        let ext = || Extension(pool.clone());
        let recent = Query(from_value(json!({"recent":true})).unwrap());
        let mine = loans::list(ext(), h.clone(), recent).await.unwrap().0.loans;
        let page = loans::history(ext(), h.clone(), Json(from_value(json!({})).unwrap())).await.unwrap().0.items;
        assert_eq!((mine.len(), page.len()), (3, 3));
        assert!(mine.iter().chain(&page).all(|l| l.member_hash.as_ref() == Some(&hex)));
        // Both lists come in pages, and the other checks left loans here too.
        let (_, _, admin_h) = regression::member(&pool, "Admin").await;
        let mut book = Vec::new();
        for page in 1.. {
            let input = Json(from_value(json!({"filter":"open","page":page})).unwrap());
            let listed = admin::loans::list(ext(), admin_h.clone(), input).await.unwrap().0;
            book.extend(listed.items);
            if page >= listed.total_pages {
                break;
            }
        }
        assert_eq!(book.iter().find(|l| l.id == second).unwrap().member_hash.as_ref(), Some(&hex));
        let mut published = String::new();
        for page in 1.. {
            let listed = public::list(ext(), Query(from_value(json!({"page":page})).unwrap())).await.unwrap().0;
            published += &json!(listed).to_string();
            if page >= listed.total_pages {
                break;
            }
        }
        assert!(published.contains(&second.to_string()));
        published += &json!(public::detail(ext(), Path(second)).await.unwrap().0).to_string();
        assert!(!published.contains(&hex) && !published.contains("member_hash"));

        println!(
            "loan-check | 1.1 | two loans, one before and one after renewing through another wallet | same member hash | without an identity 403 | another member's hash and later changes refused | not on the public loan book"
        );
    }
}
