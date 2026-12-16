//! The sign-in code: what a browser enters when it signs in to an account it
//! hasn't proved the inbox of in the last 7 days.
//!
//!   POST /auth/login          password right, browser not trusted -> `start`
//!   POST /auth/login/verify   challenge + code -> signed in, browser trusted
//!   POST /auth/login/resend   challenge -> a fresh code to the same inbox
//!
//! The challenge is a random token handed only to the browser that just gave
//! the right password, so a code is no use to anyone who doesn't have both.
//! It is stored as a SHA-256, holds one code (as an HMAC, like every emailed
//! code), and dies after ten minutes or five wrong tries. Codes count against
//! the same per-email budget as sign-up and reset codes, under "login".
//!
//! Google sign-in doesn't come through here: Google has already checked the
//! person, and a redirect flow has no screen to ask for a code on.

use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode, header::SET_COOKIE},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::login::open_session;
use super::shared::{
    E, MessageResponse, count_code_request, hash_code, is_code, new_code, new_token,
    normalize_mail_theme, token_hash, trust_browser, verify_code,
};
use crate::api::mailer;
use crate::api::verified::Verified;

/// How long a code can be entered after it was sent, matching the email.
const CODE_TTL_SECS: i64 = 600;
/// Wrong tries before the challenge is dropped and the member logs in again.
const MAX_CODE_ATTEMPTS: i32 = 5;
/// The least time between two codes for one challenge.
const RESEND_WAIT_SECS: i64 = 60;

const EXPIRED: E = (StatusCode::UNPROCESSABLE_ENTITY, "This sign-in has expired. Log in again.");

fn db_error(e: sqlx::Error) -> E {
    tracing::error!("DB sign-in code: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR, "Sign-in failed")
}

/// A challenge token has the shape `new_token` gives it, or it isn't one.
fn is_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

fn send(email: &str, code: String, theme: &'static str) {
    // Off-task, like every other code: the mailer's round trip stays out of
    // the response.
    let email = email.to_string();
    tokio::spawn(async move {
        if let Err(e) = mailer::send_code(&email, &code, theme, "login").await {
            tracing::error!("mailer: {e}");
        }
    });
}

#[derive(Serialize)]
struct CodeNeeded {
    /// Always "email_code": tells the screen what to ask for next.
    step: &'static str,
    /// Sent back with the code. Only its hash is kept.
    challenge: String,
}

/// Called by `login` once the password is right and the browser isn't
/// trusted: opens a challenge, emails its code, answers 202.
pub(super) async fn start(
    pool: &PgPool,
    user_id: Uuid,
    email: &str,
    theme: &'static str,
    now: i64,
) -> Result<Response, E> {
    count_code_request(pool, email, "login", now).await?;

    let challenge = new_token();
    let code = new_code();
    let mut tx = pool.begin().await.map_err(db_error)?;
    // One code in play per account: a newer login replaces an older one, so
    // logins started side by side can't add up to more guesses.
    sqlx::query("DELETE FROM public.login_challenges WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    sqlx::query(
        "INSERT INTO public.login_challenges (token_hash, user_id, code, created_at, expires_at)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(token_hash(&challenge))
    .bind(user_id)
    .bind(hash_code(&code))
    .bind(now)
    .bind(now + CODE_TTL_SECS)
    .execute(&mut *tx)
    .await
    .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;

    send(email, code, theme);
    tracing::info!(%user_id, "sign-in code sent for an untrusted browser");
    Ok((StatusCode::ACCEPTED, Json(CodeNeeded { step: "email_code", challenge })).into_response())
}

#[derive(Deserialize)]
struct VerifyInput {
    challenge: String,
    code: String,
}

/// POST /auth/login/verify — the code from the email. Right: the browser is
/// trusted for 7 days and the member is signed in, exactly as the password
/// step signs in a trusted browser.
pub async fn verify(
    Extension(pool): Extension<PgPool>,
    request_headers: HeaderMap,
    Verified(msg, _): Verified,
) -> Result<Response, E> {
    let p: VerifyInput =
        serde_json::from_slice(&msg).map_err(|_| (StatusCode::BAD_REQUEST, "Invalid payload"))?;
    if !is_code(&p.code) {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "Invalid code format"));
    }
    if !is_token(&p.challenge) {
        return Err(EXPIRED);
    }

    let now = Utc::now().timestamp();
    let key = token_hash(&p.challenge);
    let mut tx = pool.begin().await.map_err(db_error)?;

    let row: Option<(Uuid, String, i32, i64)> = sqlx::query_as(
        "SELECT user_id, code, failed_attempts, expires_at
           FROM public.login_challenges WHERE token_hash = $1 FOR UPDATE",
    )
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?;
    let (user_id, code_hash, failed_attempts, expires_at) = row.ok_or(EXPIRED)?;

    let drop_challenge = "DELETE FROM public.login_challenges WHERE token_hash = $1";
    if expires_at <= now || failed_attempts >= MAX_CODE_ATTEMPTS {
        sqlx::query(drop_challenge).bind(&key).execute(&mut *tx).await.map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        return Err(if expires_at <= now {
            EXPIRED
        } else {
            (StatusCode::TOO_MANY_REQUESTS, "Too many incorrect codes. Log in again to get a new one.")
        });
    }

    if !verify_code(&p.code, &code_hash) {
        sqlx::query("UPDATE public.login_challenges SET failed_attempts = failed_attempts + 1 WHERE token_hash = $1")
            .bind(&key)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "Incorrect code"));
    }

    // Used once: the challenge goes as the browser becomes trusted.
    sqlx::query(drop_challenge).bind(&key).execute(&mut *tx).await.map_err(db_error)?;
    let browser = trust_browser(&mut tx, &request_headers, user_id, now)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;

    let mut headers = HeaderMap::new();
    headers.append(SET_COOKIE, browser);
    open_session(&pool, user_id, now, headers).await
}

#[derive(Deserialize)]
struct ResendInput {
    challenge: String,
    #[serde(default)]
    theme: Option<String>,
}

/// POST /auth/login/resend — a new code for a challenge that is still open.
/// The old code stops working, the five tries start again, and the request
/// counts against the per-email budget like any other code.
pub async fn resend(
    Extension(pool): Extension<PgPool>,
    Verified(msg, _): Verified,
) -> Result<Json<MessageResponse>, E> {
    let p: ResendInput =
        serde_json::from_slice(&msg).map_err(|_| (StatusCode::BAD_REQUEST, "Invalid payload"))?;
    if !is_token(&p.challenge) {
        return Err(EXPIRED);
    }

    let now = Utc::now().timestamp();
    let key = token_hash(&p.challenge);
    let row: Option<(String, i64, i64)> = sqlx::query_as(
        "SELECT u.email, c.created_at, c.expires_at
           FROM public.login_challenges c JOIN public.users u ON u.id = c.user_id
          WHERE c.token_hash = $1",
    )
    .bind(&key)
    .fetch_optional(&pool)
    .await
    .map_err(db_error)?;
    let (email, sent_at, expires_at) = row.ok_or(EXPIRED)?;
    if expires_at <= now {
        return Err(EXPIRED);
    }
    if now - sent_at < RESEND_WAIT_SECS {
        return Err((StatusCode::TOO_MANY_REQUESTS, "Please wait a minute before asking for another code."));
    }

    count_code_request(&pool, &email, "login", now).await?;

    let code = new_code();
    let replaced = sqlx::query(
        "UPDATE public.login_challenges
            SET code = $2, failed_attempts = 0, created_at = $3, expires_at = $4
          WHERE token_hash = $1 AND expires_at > $3",
    )
    .bind(&key)
    .bind(hash_code(&code))
    .bind(now)
    .bind(now + CODE_TTL_SECS)
    .execute(&pool)
    .await
    .map_err(db_error)?;
    // Replaced by a newer login, or expired, in the meantime.
    if replaced.rows_affected() == 0 {
        return Err(EXPIRED);
    }

    send(&email, code, normalize_mail_theme(p.theme.as_deref()));
    Ok(Json(MessageResponse { message: "Code sent" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_token_shaped_challenge_is_looked_up() {
        assert!(is_token(&new_token()));
        assert!(!is_token(""));
        assert!(!is_token(&"a".repeat(63)));
        assert!(!is_token(&"g".repeat(64)));
    }
}
