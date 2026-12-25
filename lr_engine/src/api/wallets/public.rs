//! GET /public/credit-identities/{member_hash}/wallets — the addresses a
//! confirmed member chose to publish. No session; GET only; the route sets
//! `Cache-Control: no-store` so a removed link disappears at once.
//!
//! Returns only the public hash, the configured registry contract and the
//! active, consented addresses of an identity confirmed in it. No labels,
//! account details, signatures, KYC data or financial history. An unknown
//! member and a member with no public links get the same empty response. The
//! website shows it at /identity/{member_hash}.

use axum::{
    Extension, Json,
    extract::Path,
    http::StatusCode,
};
use serde::Serialize;
use sqlx::PgPool;

use super::identity;
use crate::api::users::shared::E;

#[derive(Serialize)]
pub struct PublicWallets {
    pub member_hash: String,
    /// The deployment's registry contract, whoever the hash belongs to, so it
    /// says nothing about whether the member exists.
    pub registry: Option<String>,
    pub addresses: Vec<String>,
}

pub async fn public_wallets(
    Extension(pool): Extension<PgPool>,
    Path(member_hash): Path<String>,
) -> Result<Json<PublicWallets>, E> {
    let hash = parse_member_hash(&member_hash).ok_or((
        StatusCode::BAD_REQUEST,
        "Use the 64-character lowercase hexadecimal member reference",
    ))?;
    let registry = identity::registry();
    let addresses = match &registry {
        Some(registry) => published(&pool, &hash, registry).await.map_err(|e| {
            tracing::error!("DB public wallets: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Unable to load public wallets",
            )
        })?,
        None => Vec::new(),
    };
    Ok(Json(PublicWallets {
        member_hash,
        registry,
        addresses,
    }))
}

fn parse_member_hash(text: &str) -> Option<Vec<u8>> {
    (text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| hex::decode(text).ok())
        .flatten()
}

/// Active, consented links of the confirmed member `hash` in `registry`.
pub(super) async fn published(
    pool: &PgPool,
    hash: &[u8],
    registry: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT address FROM public.wallet_identity_links
          WHERE member_hash = $1 AND contract_id = $2
            AND status = 'active' AND public_since IS NOT NULL
          ORDER BY public_since, address",
    )
    .bind(hash)
    .bind(registry)
    .fetch_all(pool)
    .await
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
