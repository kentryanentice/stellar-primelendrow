use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use sqlx::PgExecutor;
use uuid::Uuid;

pub const MAX_LABEL_LEN: usize = 50;
/// Long enough to connect a wallet extension and approve the signature
/// prompt, short enough that a stale challenge is worthless if it leaks.
pub const CHALLENGE_TTL_SECS: i64 = 5 * 60;

/// Decodes and validates a Stellar `G...` address — base32, version byte,
/// and CRC16-XMODEM checksum, via the SDF-maintained `stellar-strkey` crate,
/// so a mistyped address is refused rather than merely looking right.
/// Returns the raw 32-byte ed25519 public key.
pub fn parse_address(address: &str) -> Result<[u8; 32], &'static str> {
    address
        .parse::<stellar_strkey::ed25519::PublicKey>()
        .map(|pk| pk.0)
        .map_err(|_| "Invalid wallet address")
}

/// Verifies a SEP-0053 message signature: the signer must hold the private
/// key behind `pubkey_bytes` to have produced `signature_b64` over `message`.
///
/// SEP-0053: signature = Ed25519_Sign(privkey, SHA256("Stellar Signed Message:\n" + message)).
pub fn verify_stellar_signature(
    pubkey_bytes: &[u8; 32],
    message: &str,
    signature_b64: &str,
) -> Result<(), &'static str> {
    let key = VerifyingKey::from_bytes(pubkey_bytes).map_err(|_| "Invalid wallet address")?;

    let sig_bytes = STANDARD
        .decode(signature_b64)
        .map_err(|_| "Invalid signature encoding")?;
    let sig_arr: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "Invalid signature length")?;
    let sig = Signature::from_bytes(&sig_arr);

    let mut payload = Vec::with_capacity(25 + message.len());
    payload.extend_from_slice(b"Stellar Signed Message:\n");
    payload.extend_from_slice(message.as_bytes());
    let hash = Sha256::digest(&payload);

    key.verify_strict(hash.as_slice(), &sig)
        .map_err(|_| "Wallet verification failed")
}

/// Append a row to the audit trail. Run it in the same transaction as the
/// link change it describes and propagate the error: a failed insert aborts
/// the transaction, and PostgreSQL then turns COMMIT into a silent rollback,
/// so swallowing the error here would report a change that never happened.
pub async fn audit<'e, X: PgExecutor<'e>>(
    executor: X,
    wallet_id: Uuid,
    user_id: Uuid,
    address: &str,
    action: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO public.wallet_audit_log (wallet_id, user_id, address, action)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(wallet_id)
    .bind(user_id)
    .bind(address)
    .bind(action)
    .execute(executor)
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_that_only_looks_right_is_refused() {
        let good = String::from(stellar_strkey::ed25519::PublicKey([7; 32]).to_string().as_str());
        assert_eq!(parse_address(&good), Ok([7; 32]));

        // Same shape — 56 characters, a leading G, all base32 — with one
        // character changed, which only the checksum can catch.
        let mut bad = good.into_bytes();
        bad[20] = if bad[20] == b'A' { b'B' } else { b'A' };
        let bad = String::from_utf8(bad).unwrap();
        assert!(parse_address(&bad).is_err());
    }
}
