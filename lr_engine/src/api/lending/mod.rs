//! The lending pool: deposits, three loan products, guarantors, XLM
//! collateral. Structure follows the blueprint's layers, folded into the
//! codebase's existing per-feature module style:
//!
//!   domain   — PURE rules (pricing, caps, LTV, schedules, rounding)
//!   policy   — the versioned rulebook loader (D8)
//!   pricing  — the live XLM/PHP rate: many feeds in, one agreed number out
//!   ledger   — the ONE writer + balance reads (D9)
//!   lots     — badge moves on deposit lots, always under row locks
//!   shared   — error mapping + the single disburse routine
//!   admin    — the operator's endpoints, all `require_admin` (see admin/mod)
//!   the rest — one file per endpoint, same as api::wallets

pub mod admin;
mod apply;
mod cancel;
mod claim;
mod collateral;
mod credit_history;
mod custody;
mod drift;
mod deposit;
mod deposits_list;
pub(crate) mod domain;
mod guarantors;
pub(crate) mod intents;
pub(crate) mod ledger;
mod loans;
mod lots;
mod payments;
mod payout;
pub(crate) mod policy;
mod pool;
mod pricing;
mod proceeds;
mod progress;
mod public;
mod quote;
mod rails;
mod recovery;
// The queue of loan updates for the on-chain loan registry (063).
pub(crate) mod registry;
pub(crate) mod repay;
mod score;
pub(crate) mod shared;
mod transactions;
mod withdraw;

// The operator's surface, re-exported flat so `routes::api_routes` keeps
// naming handlers the way it always has — the folder is for the people reading
// the code, not a reshuffle of the route table.
pub use admin::actions::{confirm as action_confirm, list as actions_list, prepare as action_prepare};
pub use admin::default::declare as loan_default;
pub use admin::fx::set_fx_rate;
pub use admin::interest::list as admin_interest;
pub use admin::loans::list as admin_loans;
// Settling a defaulted loan (033): reopening it for payment and accepting it as
// settled are two separate admin decisions, so they are two separate handlers.
pub use admin::reconcile::{mark_paid as loan_mark_paid, reopen as loan_reopen};
pub use apply::apply;
pub use cancel::cancel as loan_cancel;
// What the page asks while the loan registry is taking a new loan.
pub use progress::progress as loan_progress;
// The borrower signing for the return of their own XLM once the loan is settled.
pub use claim::{confirm as claim_confirm, prepare as claim_prepare};
pub use collateral::confirm as collateral_confirm;
// A member's own score explained — what moved it, what is due, what is at
// stake. Lives here rather than in `api::credit` because every number it shows
// is a lending rule.
pub use credit_history::history as credit_history;
pub use custody::record as collateral_record;
// The database-against-chain report behind `lr_engine reconcile` (see `drift`).
pub use drift::report as drift_report;
pub use deposit::deposit;
// The Stripe webhook credits through the same routine the redirect does, so a
// member who never comes back to the app is still credited.
pub(crate) use deposit::credit as credit_deposit;
pub(crate) use rails::Captured;

/// A Stripe session id as the payment reference the lending handlers take.
pub(crate) fn rails_ref_for_session(session_id: &str) -> rails::PaymentRef {
    rails::PaymentRef { order_id: None, session_id: Some(session_id.to_string()) }
}
pub use deposits_list::list as deposits_list;
pub use guarantors::{invites as guarantor_invites, respond as guarantor_respond};
pub use loans::{history as loans_history, list as loans_list};
pub use payments::list as payments_list;
pub use payout::{list as payouts_list, request as payout_request};
// The retry sweep in `infra::payouts` submits over whichever rail a row was
// created for, and this is the one description of how to do that — exported
// rather than reimplemented so a request-time submission and a retry can never
// disagree about which provider, or which idempotency key, a payout uses.
pub(crate) use payout::submit_to as submit_payout;
pub use pool::summary as pool_summary;
// Settles payments interrupted mid-capture; started at boot beside the other
// sweeps (see `intents::spawn_capture_recovery`).
pub use intents::spawn_capture_recovery;
// The anonymised loan book — the only lending reads that take no session.
pub use public::{detail as public_loan, list as public_loans};
pub use quote::quote as loan_quote;
pub use repay::repay;
// Pays the credit-score rise once a loan's term has elapsed; started at boot
// beside the other sweeps (see `score`).
pub use score::spawn_term_end_scores;
// Moves proceeds that pre-050 loans never paid out into the borrowers' pool
// balances; started at boot beside the other sweeps (see `proceeds`).
pub use proceeds::spawn_legacy_proceeds;
pub use transactions::list as transactions_list;
pub use withdraw::withdraw;
// The sweep calls this whenever a payout reaches a terminal state it never
// arrived from. It no-ops for loan proceeds, so both call sites can call it
// unconditionally rather than each deciding what a failure means.
pub(crate) use withdraw::refund_if_failed as refund_failed_withdrawal;

#[cfg(test)]
mod identity_check;
#[cfg(test)]
pub(crate) mod regression;
