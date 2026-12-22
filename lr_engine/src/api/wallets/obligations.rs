//! One address rule for every path that can attach an address to an account:
//! Settings and replacement (`connect`), first enrollment
//! (`kyc::registry::enqueue`), and the XLM leg of a loan application
//! (`lending::apply`).
//!
//! Lock order, everywhere: the account row (`users ... FOR UPDATE`) first,
//! then the address. The address lock is a transaction-scoped advisory lock,
//! so it also covers a first link that has no wallet row yet. The partial
//! unique indexes on `wallets.address` remain the final safeguard.

use axum::http::StatusCode;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::api::users::shared::E;

/// What a different member sees. The underlying reason stays in the logs
/// and the restricted test evidence.
pub(crate) const UNAVAILABLE_ADDRESS: E = (
    StatusCode::CONFLICT,
    "This wallet address can't be linked to your account",
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Another account holds the address active or registering.
    Held,
    /// Another account's loan or vault position on this address is unresolved.
    Obligation,
}

impl Refusal {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Refusal::Held => "held by another account",
            Refusal::Obligation => "unresolved obligation of another account",
        }
    }
}

/// Serializes every claim on `address` across accounts until the
/// transaction ends.
pub(crate) async fn lock_address(
    tx: &mut Transaction<'_, Postgres>,
    address: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("PrimeLendRow/wallet-address/v1/{address}"))
        .execute(&mut **tx)
        .await
        .map(|_| ())
}

/// Locks the address, then decides whether `claimer` may hold it. Call with
/// the claimer's account row already locked.
///
/// A position of another account blocks the claim while its loan is
/// pending, active (including partially repaid), defaulted (even after
/// seizure) or reconciling; while its XLM is still pending or locked; or
/// while any release or seizure is queued. A clean cancellation, and a
/// closed or reconciled loan whose release or seizure is confirmed, no
/// longer block. The claimer's own positions never block: the original
/// member can always re-prove an address without moving the debt.
pub(crate) async fn claim(
    tx: &mut Transaction<'_, Postgres>,
    claimer: Uuid,
    address: &str,
) -> Result<Option<Refusal>, sqlx::Error> {
    lock_address(tx, address).await?;
    let (held, owed): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM public.wallets
                         WHERE address = $1 AND user_id <> $2
                           AND status IN ('registering', 'active')),
                EXISTS (SELECT 1 FROM public.xlm_collateral c
                          JOIN public.loans l ON l.id = c.loan_id
                         WHERE c.wallet_address = $1 AND c.user_id <> $2
                           AND (l.status IN ('pending', 'active', 'defaulted', 'reconciling')
                                OR c.status IN ('pending', 'locked')
                                OR EXISTS (SELECT 1 FROM public.collateral_actions a
                                            WHERE a.collateral_id = c.id
                                              AND a.status = 'queued')))",
    )
    .bind(address)
    .bind(claimer)
    .fetch_one(&mut **tx)
    .await?;
    Ok(if held {
        Some(Refusal::Held)
    } else if owed {
        Some(Refusal::Obligation)
    } else {
        None
    })
}

/// The address of the caller's active wallet `wallet_id`, locked so that a
/// concurrent unlink waits until the XLM position is recorded (or sees the
/// wallet gone). Used by the XLM leg of a loan application.
pub(crate) async fn reserve_for_collateral(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    wallet_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let address: Option<String> = sqlx::query_scalar(
        "SELECT address FROM public.wallets
          WHERE id = $1 AND user_id = $2 AND status = 'active' FOR UPDATE",
    )
    .bind(wallet_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(address) = &address {
        lock_address(tx, address).await?;
    }
    Ok(address)
}
