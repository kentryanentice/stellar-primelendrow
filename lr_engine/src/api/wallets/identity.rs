//! The signed-in member's confirmed credit identity, resolved on the server.
//! Wallet and loan requests never accept an owner ID or member hash from the client.

use sqlx::PgExecutor;
use uuid::Uuid;

/// The Testnet registry this deployment confirms identities against, if one
/// is configured. Without it no member counts as confirmed.
pub(crate) fn registry() -> Option<String> {
    crate::api::kyc::registry::contract().ok()
}

/// The 32-byte public member hash of `user`, if the member has an approved
/// submission with a positive confirmed revision in `registry`. Verification
/// expiry is deliberately not checked here: it decides lending eligibility,
/// not which member a wallet belongs to.
pub(crate) async fn confirmed_member<'e, X: PgExecutor<'e>>(
    executor: X,
    user: Uuid,
    registry: &str,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.member_hash FROM public.credit_identities c
           JOIN public.kyc_submissions k ON k.id = c.submission_id
          WHERE c.user_id = $1 AND k.status = 'approved' AND c.revision > 0
            AND c.contract_id = $2",
    )
    .bind(user)
    .bind(registry)
    .fetch_optional(executor)
    .await
}
