//! Signed wallet actions. A challenge commits to one action on one address
//! for one member, in the session that asked for it, on this deployment's
//! network and registry, and, for a link, to the member's public-listing
//! choice. Redeeming rebuilds the message from the stored row: nothing the
//! client echoes back is trusted, and a proof made for anything else fails.
//! Enrollment proofs stay separate, bound to the KYC attempt.

use axum::http::{HeaderMap, StatusCode};
use chrono::Utc;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::identity;
use super::shared::{CHALLENGE_TTL_SECS, parse_address, verify_stellar_signature};
use crate::api::users::shared::{E, extract_session_id};

/// Bump when the public-listing wording in `Context::message` changes. Each
/// public link records the version its member signed. Version 1 covered the
/// address only, and version 2 the loan counts but not the transactions.
pub(super) const DISCLOSURE_VERSION: i16 = 3;
/// The first version that covers everything the lookup says about the loans an
/// address backed. A link signed before it shows its address alone.
pub(super) const LOANS_DISCLOSED_FROM: i16 = 3;

pub(super) const EXPIRED: E = (
    StatusCode::BAD_REQUEST,
    "Verification challenge expired or invalid — try again",
);
pub(super) const MISMATCH: E = (
    StatusCode::BAD_REQUEST,
    "This signature was requested for a different wallet action — try again",
);
const FAILED: E = (StatusCode::INTERNAL_SERVER_ERROR, "Wallet verification failed");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Link,
    Unlink,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Unlink => "unlink",
        }
    }

    fn from_db(value: &str) -> Option<Self> {
        match value {
            "link" => Some(Self::Link),
            "unlink" => Some(Self::Unlink),
            _ => None,
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Link => "Link this wallet to my PrimeLendRow account",
            Self::Unlink => "Remove this wallet from my PrimeLendRow account",
        }
    }
}

/// Everything a wallet signature commits to.
#[derive(Clone, Debug)]
pub struct Context {
    pub action: Action,
    pub address: String,
    pub network: String,
    pub registry: Option<String>,
    /// The member's confirmed public member hash, if any, when the
    /// challenge was issued.
    pub member_hash: Option<Vec<u8>>,
    /// A link's public-listing choice. None leaves the listing as it is.
    pub publish: Option<bool>,
}

impl Context {
    /// The deployment and member state a proof for `action` on `address`
    /// must match right now.
    pub(super) async fn current(
        pool: &PgPool,
        user: Uuid,
        action: Action,
        address: String,
        publish: Option<bool>,
    ) -> Result<Self, sqlx::Error> {
        let registry = identity::registry();
        let member_hash = match &registry {
            Some(registry) => identity::confirmed_member(pool, user, registry).await?,
            None => None,
        };
        Ok(Self {
            action,
            address,
            network: network(),
            registry,
            member_hash,
            publish,
        })
    }

    /// The exact text the wallet signs. The listing line is the disclosure
    /// the member agrees to; see `DISCLOSURE_VERSION`.
    pub(super) fn message(&self, nonce: &str, expires_at: i64) -> String {
        let listing = match self.publish {
            Some(true) => {
                "Public listing: Yes. Anyone can look up this address under my public member hash, with how many paid and unpaid loans it backed and the Stellar transactions that locked, returned or seized its XLM. The public loan records show the same transactions with each loan's amount and payments.\n"
            }
            Some(false) => "Public listing: No. This address stays private.\n",
            None => "",
        };
        let member = self
            .member_hash
            .as_deref()
            .map_or_else(|| "not yet confirmed".to_string(), hex::encode);
        format!(
            "PrimeLendRow wallet verification\n\
             Action: {}\n\
             Wallet: {}\n\
             Network: {}\n\
             Registry: {}\n\
             Member: {member}\n\
             {listing}\
             Nonce: {nonce}\n\
             Expires: {expires_at}\n\
             This request will not move funds or sign any transaction.",
            self.action.describe(),
            self.address,
            self.network,
            self.registry.as_deref().unwrap_or("none"),
        )
    }

    /// The first field in which a signed context differs from the current
    /// one, for the logs.
    fn differs_from(&self, current: &Self) -> Option<&'static str> {
        if self.action != current.action {
            Some("action")
        } else if self.address != current.address {
            Some("address")
        } else if self.network != current.network {
            Some("network")
        } else if self.registry != current.registry {
            Some("registry")
        } else if self.member_hash != current.member_hash {
            Some("member")
        } else {
            None
        }
    }
}

/// The Stellar network this deployment runs on. Unset means Testnet, as
/// everywhere else in the engine.
pub(super) fn network() -> String {
    std::env::var("STELLAR_NETWORK").unwrap_or_else(|_| "testnet".to_string())
}

/// An opaque binding to the caller's session. The cookie value itself is
/// never stored here or shown to the wallet.
pub(super) fn session_binding(headers: &HeaderMap) -> Option<String> {
    let session = extract_session_id(headers)?;
    Some(hex::encode(Sha256::digest(format!(
        "PrimeLendRow/wallet-session/v1/{session}"
    ))))
}

/// Stores a one-time challenge for `context` and returns the message to
/// sign, its nonce and its expiry.
pub(super) async fn issue(
    pool: &PgPool,
    user: Uuid,
    session: &str,
    context: &Context,
    now: i64,
) -> Result<(String, String, i64), sqlx::Error> {
    let nonce = Uuid::new_v4().to_string();
    let expires_at = now + CHALLENGE_TTL_SECS;
    sqlx::query(
        "INSERT INTO public.wallet_challenges
            (nonce, user_id, expires_at, action, address, session_hash, network, registry,
             member_hash, disclosure_version, publish)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(&nonce)
    .bind(user)
    .bind(expires_at)
    .bind(context.action.as_str())
    .bind(&context.address)
    .bind(session)
    .bind(&context.network)
    .bind(&context.registry)
    .bind(&context.member_hash)
    .bind(context.publish.map(|_| DISCLOSURE_VERSION))
    .bind(context.publish)
    .execute(pool)
    .await?;
    Ok((context.message(&nonce, expires_at), nonce, expires_at))
}

/// Stored challenge in RETURNING order: expires_at, action, address,
/// session_hash, network, registry, member_hash, publish.
type Stored = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
    Option<bool>,
);

/// Uses up the one-time challenge `nonce` issued to `user` and checks that
/// `signature` is the SEP-0053 signature, by the key behind `address`, over
/// a challenge for `action` on `address`, issued to this session, for the
/// network, registry and member identity in force now. Returns the signed
/// context, including any listing choice.
///
/// The delete is the check: a concurrent replay loses the race and finds
/// nothing. The challenge is spent even when a later check fails, so a
/// refused proof always needs a fresh challenge.
pub async fn redeem(
    pool: &PgPool,
    headers: &HeaderMap,
    user: Uuid,
    nonce: &str,
    action: Action,
    address: &str,
    signature: &str,
) -> Result<Context, E> {
    redeem_at(
        pool,
        headers,
        user,
        nonce,
        action,
        address,
        signature,
        Utc::now().timestamp(),
    )
    .await
}

/// `redeem` with an explicit clock, so tests can check the exact expiry
/// second. A challenge is valid while `now < expires_at`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn redeem_at(
    pool: &PgPool,
    headers: &HeaderMap,
    user: Uuid,
    nonce: &str,
    action: Action,
    address: &str,
    signature: &str,
    now: i64,
) -> Result<Context, E> {
    let fail = |e: sqlx::Error| {
        tracing::error!("DB wallet challenge redeem: {e}");
        FAILED
    };
    let stored: Option<Stored> = sqlx::query_as(
        "DELETE FROM public.wallet_challenges
          WHERE nonce = $1 AND user_id = $2
          RETURNING expires_at, action, address, session_hash, network, registry,
                    member_hash, publish",
    )
    .bind(nonce)
    .bind(user)
    .fetch_optional(pool)
    .await
    .map_err(fail)?;

    let (expires_at, kind, signed_address, session, network, registry, member_hash, publish) =
        stored.ok_or(EXPIRED)?;
    if expires_at <= now {
        return Err(EXPIRED);
    }
    // A challenge from before migration 059 carries no context.
    let (Some(kind), Some(signed_address), Some(session), Some(network)) =
        (kind, signed_address, session, network)
    else {
        return Err(EXPIRED);
    };
    let signed = Context {
        action: Action::from_db(&kind).ok_or(EXPIRED)?,
        address: signed_address,
        network,
        registry,
        member_hash,
        publish,
    };

    let current = Context::current(pool, user, action, address.to_string(), publish)
        .await
        .map_err(fail)?;
    let field = if session_binding(headers).as_deref() != Some(session.as_str()) {
        Some("session")
    } else {
        signed.differs_from(&current)
    };
    if let Some(field) = field {
        tracing::info!(%user, field, "wallet proof refused: context changed");
        return Err(MISMATCH);
    }

    let key = parse_address(&signed.address).map_err(|m| (StatusCode::UNPROCESSABLE_ENTITY, m))?;
    verify_stellar_signature(&key, &signed.message(nonce, expires_at), signature)
        .map_err(|m| (StatusCode::UNAUTHORIZED, m))?;
    Ok(signed)
}
