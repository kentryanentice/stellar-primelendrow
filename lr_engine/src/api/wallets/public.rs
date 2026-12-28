//! GET /public/credit-identities/{member_hash}/wallets — a confirmed
//! member's verification and the addresses they chose to publish. No session;
//! GET only; the route sets `Cache-Control: no-store` so a removed link
//! disappears at once.
//!
//! The verification part repeats what the registry contract already answers to
//! anyone who holds the hash: whether it is current, and each confirmation with
//! its dates and transaction. A renewal that is waiting or failed is not there,
//! so it isn't here either.
//!
//! The wallet part is the active, consented addresses, each with how many paid
//! and unpaid loans it backed for this member, and for each of them its ID and
//! the Stellar transactions that locked, returned or seized the XLM. A loan is
//! here only when the identity hash saved on it (062) is this member's. The
//! public loan book (`lending::public`) never says whose a loan is, but it shows
//! the same transactions, so a listed wallet could already be matched to its
//! loans there, and the signed listing says so. The ID opens that same record.
//! No amount or date is added here, and no labels, account details, signatures
//! or KYC data. An unknown member and one whose identity isn't confirmed get the
//! same empty response. The website shows it at /identity/{member_hash}.

use axum::{
    Extension, Json,
    extract::Path,
    http::StatusCode,
};
use chrono::Utc;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::identity;
use super::proof::LOANS_DISCLOSED_FROM;
use crate::api::users::shared::E;

#[derive(Serialize)]
pub struct PublicWallets {
    pub member_hash: String,
    /// The deployment's registry contract, whoever the hash belongs to, so it
    /// says nothing about whether the member exists.
    pub registry: Option<String>,
    /// None when no identity is confirmed for this hash in `registry`.
    pub verification: Option<PublicVerification>,
    /// The addresses in `wallets`, for a website from before it was added.
    pub addresses: Vec<String>,
    pub wallets: Vec<PublicWallet>,
}

#[derive(Serialize)]
pub struct PublicVerification {
    /// `verified` or `expired`, by the registry contract's own rule.
    pub status: &'static str,
    pub expires_at: i64,
    pub renewals: i64,
    /// The first verification, then each renewal.
    pub history: Vec<Confirmation>,
}

/// One confirmed record in the registry.
#[derive(Serialize, sqlx::FromRow)]
pub struct Confirmation {
    /// 1 for the first verification, one more for each renewal.
    pub revision: i64,
    pub verified_at: i64,
    pub expires_at: i64,
    pub tx_hash: String,
}

#[derive(Serialize)]
pub struct PublicWallet {
    pub address: String,
    /// None until this wallet signs a listing that mentions its loans.
    pub loans: Option<PublicLoans>,
}

/// Loans this member backed with XLM locked from the address.
#[derive(Default, Serialize)]
pub struct PublicLoans {
    /// Being repaid, defaulted, or being settled after a default.
    pub unpaid: i64,
    /// Repaid in full, or settled after a default.
    pub paid: i64,
    /// The same loans, oldest first, with what happened to their XLM.
    pub xlm: Vec<LoanXlm>,
}

/// One loan, and the confirmed Stellar transactions that moved its XLM.
#[derive(Serialize)]
pub struct LoanXlm {
    /// Opens the loan's public record, at `/public/loans/{loan_id}`.
    pub loan_id: Uuid,
    /// `unpaid` or `paid`, as counted in `PublicLoans`.
    pub status: &'static str,
    pub lock_tx_hash: Option<String>,
    /// Back to the wallet. None while the return is still waiting.
    pub return_tx_hash: Option<String>,
    /// Out of the vault after a default. None while it is still waiting.
    pub seizure_tx_hash: Option<String>,
}

pub async fn public_wallets(
    Extension(pool): Extension<PgPool>,
    Path(member_hash): Path<String>,
) -> Result<Json<PublicWallets>, E> {
    let hash = parse_member_hash(&member_hash).ok_or((
        StatusCode::BAD_REQUEST,
        "Use the 64-character lowercase hexadecimal member reference",
    ))?;
    lookup(&pool, &hash, identity::registry(), Utc::now().timestamp())
        .await
        .map(Json)
        .map_err(|e| {
            tracing::error!("DB public wallets: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Unable to load public wallets",
            )
        })
}

fn parse_member_hash(text: &str) -> Option<Vec<u8>> {
    (text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| hex::decode(text).ok())
        .flatten()
}

/// The whole answer for `hash`, with an explicit clock so tests can check the
/// exact expiry second.
pub(super) async fn lookup(
    pool: &PgPool,
    hash: &[u8],
    registry: Option<String>,
    now: i64,
) -> Result<PublicWallets, sqlx::Error> {
    let (verification, wallets) = match &registry {
        Some(registry) => (
            verification(pool, hash, registry, now).await?,
            published(pool, hash, registry).await?,
        ),
        None => (None, Vec::new()),
    };
    Ok(PublicWallets {
        member_hash: hex::encode(hash),
        registry,
        verification,
        addresses: wallets.iter().map(|w| w.address.clone()).collect(),
        wallets,
    })
}

/// Every confirmation of the member `hash` in `registry`, and where the latest
/// one stands at `now`.
async fn verification(
    pool: &PgPool,
    hash: &[u8],
    registry: &str,
    now: i64,
) -> Result<Option<PublicVerification>, sqlx::Error> {
    let history: Vec<Confirmation> = sqlx::query_as(
        "SELECT j.expected_revision + 1 AS revision, j.verified_at, j.expires_at, j.tx_hash
           FROM public.credit_identities c
           JOIN public.kyc_submissions k ON k.id = c.submission_id
           JOIN public.identity_registry_jobs j
             ON j.member_hash = c.member_hash AND j.contract_id = c.contract_id
          WHERE c.member_hash = $1 AND c.contract_id = $2
            AND k.status = 'approved' AND j.state = 'confirmed'
          ORDER BY j.expected_revision",
    )
    .bind(hash)
    .bind(registry)
    .fetch_all(pool)
    .await?;
    Ok(history.last().map(|latest| (latest.expires_at, latest.revision - 1)).map(
        |(expires_at, renewals)| PublicVerification {
            status: if expires_at > now { "verified" } else { "expired" },
            expires_at,
            renewals,
            history,
        },
    ))
}

/// Active, consented links of the confirmed member `hash` in `registry`. An
/// address can pass to another member once its loans are cleared, so only
/// loans of the member who holds it now are included, and only those that were
/// saved with that member's identity hash.
pub(super) async fn published(
    pool: &PgPool,
    hash: &[u8],
    registry: &str,
) -> Result<Vec<PublicWallet>, sqlx::Error> {
    // One row per loan, or a single row without one. A queued vault action has
    // moved nothing yet, and a mark_* action never moves XLM.
    let rows: Vec<LoanRow> = sqlx::query_as(
        "SELECT w.address, w.disclosure_version >= $3 AS disclosed, x.id AS loan_id, x.paid,
                x.lock_tx_hash, x.return_tx_hash, x.seizure_tx_hash
           FROM public.wallet_identity_links w
           LEFT JOIN LATERAL (
                SELECT l.id, l.created_at, l.status IN ('closed', 'reconciled') AS paid,
                       c.lock_tx_hash,
                       max(a.tx_hash) FILTER (WHERE a.action = 'release') AS return_tx_hash,
                       max(a.tx_hash) FILTER (WHERE a.action = 'seize') AS seizure_tx_hash
                  FROM public.xlm_collateral c
                  JOIN public.loans l ON l.id = c.loan_id
                  LEFT JOIN public.collateral_actions a
                    ON a.collateral_id = c.id AND a.status = 'done'
                 WHERE c.wallet_address = w.address AND c.user_id = w.user_id
                   AND l.member_hash = w.member_hash AND w.disclosure_version >= $3
                   AND l.status IN ('active', 'defaulted', 'reconciling', 'closed', 'reconciled')
                 GROUP BY l.id, c.id
           ) x ON true
          WHERE w.member_hash = $1 AND w.contract_id = $2
            AND w.status = 'active' AND w.public_since IS NOT NULL
          ORDER BY w.public_since, w.address, x.created_at, x.id",
    )
    .bind(hash)
    .bind(registry)
    .bind(LOANS_DISCLOSED_FROM)
    .fetch_all(pool)
    .await?;
    let mut wallets: Vec<PublicWallet> = Vec::new();
    for row in rows {
        if wallets.last().is_none_or(|w| w.address != row.address) {
            wallets.push(PublicWallet {
                address: row.address,
                loans: row.disclosed.then(PublicLoans::default),
            });
        }
        let loans = wallets.last_mut().and_then(|w| w.loans.as_mut());
        if let (Some(loans), Some(loan_id), Some(paid)) = (loans, row.loan_id, row.paid) {
            *(if paid { &mut loans.paid } else { &mut loans.unpaid }) += 1;
            loans.xlm.push(LoanXlm {
                loan_id,
                status: if paid { "paid" } else { "unpaid" },
                lock_tx_hash: row.lock_tx_hash,
                return_tx_hash: row.return_tx_hash,
                seizure_tx_hash: row.seizure_tx_hash,
            });
        }
    }
    Ok(wallets)
}

/// One listed address with one of its loans. `loan_id` and `paid` are None
/// without a loan.
#[derive(sqlx::FromRow)]
struct LoanRow {
    address: String,
    disclosed: bool,
    loan_id: Option<Uuid>,
    paid: Option<bool>,
    lock_tx_hash: Option<String>,
    return_tx_hash: Option<String>,
    seizure_tx_hash: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::parse_member_hash;

    #[test]
    fn only_a_lowercase_64_character_reference_is_accepted() {
        let good = "f8".repeat(32);
        assert_eq!(parse_member_hash(&good), Some(vec![0xf8; 32]));
        assert!(parse_member_hash(&good.to_uppercase()).is_none());
        assert!(parse_member_hash(&good[..62]).is_none());
        assert!(parse_member_hash(&format!("{}zz", &good[..62])).is_none());
        assert!(parse_member_hash("").is_none());
    }
}
