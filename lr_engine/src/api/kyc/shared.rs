use axum::http::{HeaderMap, StatusCode};
use sha2::{Digest, Sha256};
use sqlx::PgExecutor;
use uuid::Uuid;

use crate::api::users::shared::{E, extract_session_id};
use crate::infra::storage::decode_b64;

pub const UNAVAILABLE: E = (
    StatusCode::SERVICE_UNAVAILABLE,
    "Identity verification is temporarily unavailable",
);
pub const INVALID: E = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "Verification failed. Please scan your ID again.",
);
pub const EXPIRED: E = (
    StatusCode::CONFLICT,
    "Verification expired or already used. Please scan your ID again.",
);
pub const BUSY: E = (
    StatusCode::TOO_MANY_REQUESTS,
    "Verification is busy. Please try again shortly.",
);

pub fn binding(headers: &HeaderMap) -> Result<Vec<u8>, E> {
    let id = extract_session_id(headers).ok_or(EXPIRED)?;
    Ok(Sha256::digest(id.as_bytes()).to_vec())
}
pub fn db(error: sqlx::Error) -> E {
    if error
        .as_database_error()
        .is_some_and(|e| e.is_unique_violation())
    {
        return (
            StatusCode::CONFLICT,
            "This identity or wallet cannot be linked",
        );
    }
    // Database errors can include the values that failed a constraint.
    tracing::error!(code=?error.as_database_error().and_then(|e|e.code()),"KYC database operation failed");
    UNAVAILABLE
}

/// 8MB decoded per image — generous for a phone photo, small enough that two
/// of them stay under the route body limit.
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

pub const MAX_REASON_LEN: usize = 500;

/// Decode a client-supplied image (raw base64 or full `data:` URL) and sniff
/// its real type from magic bytes — the client-declared MIME type is never
/// trusted. Returns (bytes, extension, content type).
pub fn decode_image(input: &str) -> Result<(Vec<u8>, &'static str, &'static str), &'static str> {
    let b64 = input
        .rsplit_once("base64,")
        .map(|(_, rest)| rest)
        .unwrap_or(input);
    let bytes = decode_b64(b64.trim()).map_err(|_| "Invalid image encoding")?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("Image too large (max 8MB)");
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Ok((bytes, "jpg", "image/jpeg"))
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Ok((bytes, "png", "image/png"))
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Ok((bytes, "webp", "image/webp"))
    } else {
        Err("Unsupported image format — use JPEG, PNG, or WebP")
    }
}

/// Append a row to the audit trail. Failures are logged, never propagated —
/// an audit hiccup must not roll back or mask the action it describes (the
/// action itself already happened or is inside its own transaction).
pub async fn audit<'e, E: PgExecutor<'e>>(
    executor: E,
    submission_id: Uuid,
    user_id: Uuid,
    actor_id: Option<Uuid>,
    action: &str,
    detail: Option<&str>,
) {
    if let Err(e) = sqlx::query(
        "INSERT INTO public.kyc_audit_log (submission_id, user_id, actor_id, action, detail)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(submission_id)
    .bind(user_id)
    .bind(actor_id)
    .bind(action)
    .bind(detail)
    .execute(executor)
    .await
    {
        tracing::error!(%submission_id, action, "kyc audit insert failed: {e}");
    }
}
