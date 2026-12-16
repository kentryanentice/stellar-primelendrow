use argon2::{
    Algorithm, Argon2, Params, PasswordHasher, PasswordVerifier, Version,
    password_hash::{PasswordHash, SaltString, rand_core::OsRng},
};
use axum::{
    Extension, Json,
    extract::ConnectInfo,
    http::{HeaderMap, HeaderValue, StatusCode, header::SET_COOKIE},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use serde::Deserialize;
use sqlx::PgPool;
use std::net::SocketAddr;
use uuid::Uuid;

use super::login_code;
use super::shared::{
    E, MAX_PASSWORD_LEN, SESSION_MAX_AGE, UserResponse, browser_is_trusted,
    clear_legacy_domain_csrf_cookie, csrf_cookie, hash_permit, is_valid_email, new_csrf_token,
    normalize_mail_theme, session_cookie,
};
use crate::api::verified::Verified;
use crate::infra::{login_guard, rate};

// Account-wide lockout is only a backstop against *distributed* brute force
// (many IPs, one account) — the primary defense is the per-(IP, email) guard
// in `infra::login_guard`, which an attacker can't use to lock out the real
// account owner. Keeping this threshold low would reintroduce exactly that
// lockout-DoS: 5 remote failures used to freeze the account for everyone.
const MAX_FAILED_ATTEMPTS: i32 = 30;
const LOCKOUT_SECONDS: i64 = 15 * 60;

#[derive(Deserialize)]
struct LoginInput {
    email: String,
    password: String,
    /// The frontend's accent, for the sign-in code email; see
    /// `normalize_mail_theme`.
    #[serde(default)]
    theme: Option<String>,
}

/// POST /auth/login
///
/// A correct password signs the member in only on a browser that has proved
/// the account's inbox in the last 7 days. Anywhere else it answers 202 with
/// a challenge and emails a sign-in code, and `login_code::verify` finishes
/// the sign-in. A wrong password answers exactly as before, so the code step
/// says nothing about which emails have accounts.
pub async fn login(
    Extension(pool): Extension<PgPool>,
    connect_info: ConnectInfo<SocketAddr>,
    request_headers: HeaderMap,
    Verified(msg, _): Verified,
) -> Result<Response, E> {
    let mut p: LoginInput =
        serde_json::from_slice(&msg).map_err(|_| (StatusCode::BAD_REQUEST, "Invalid payload"))?;
    p.email = p.email.trim().to_ascii_lowercase();

    if !is_valid_email(&p.email) || p.email.len() > 255 || p.password.len() > MAX_PASSWORD_LEN {
        return Err((StatusCode::UNAUTHORIZED, "Invalid email or password"));
    }

    let now = Utc::now().timestamp();

    // Checked before touching the DB, and for unknown emails too — a probing
    // client sees the same 429 whether or not the account exists.
    let client_ip = rate::extract_ip(&request_headers, Some(&connect_info))
        .ok_or((StatusCode::FORBIDDEN, "Unable to determine client"))?;
    if login_guard::is_locked(client_ip, &p.email, now) {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed attempts. Please try again later.",
        ));
    }

    let row = match sqlx::query!(
        "SELECT id, username, email, password_hash, role, failed_login_attempts, lockout_until
         FROM public.users WHERE email = $1",
        p.email
    )
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        tracing::error!("DB: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, "Login failed")
    })? {
        Some(row) => row,
        None => {
            // Burn a comparable amount of time hashing so a missing account
            // can't be distinguished from a wrong password by response latency.
            let argon2 = Argon2::new(
                Algorithm::Argon2id,
                Version::V0x13,
                Params::new(65536, 3, 4, None).expect("valid Argon2 params"),
            );
            let permit = hash_permit().await;
            let _ = argon2.hash_password(p.password.as_bytes(), &SaltString::generate(&mut OsRng));
            drop(permit);
            login_guard::record_failure(client_ip, &p.email, now);
            return Err((StatusCode::UNAUTHORIZED, "Invalid email or password"));
        }
    };

    if row.lockout_until > now {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed attempts. Please try again later.",
        ));
    }

    let parsed = PasswordHash::new(&row.password_hash)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Login failed"))?;

    let permit = hash_permit().await;
    let password_ok = Argon2::default()
        .verify_password(p.password.as_bytes(), &parsed)
        .is_ok();
    drop(permit);

    if !password_ok {
        login_guard::record_failure(client_ip, &p.email, now);
        // Counted by the database, in one statement. Reading the count above
        // and writing it back from here let attempts that arrived together all
        // write the same number, so a burst of guesses counted as one and the
        // lock came far later than MAX_FAILED_ATTEMPTS says. Both CASEs read
        // the row as it was before this statement.
        let locked: Result<Option<bool>, sqlx::Error> = sqlx::query_scalar(
            "UPDATE public.users
                SET lockout_until = CASE WHEN failed_login_attempts + 1 >= $2
                                         THEN $3 ELSE lockout_until END,
                    failed_login_attempts = CASE WHEN failed_login_attempts + 1 >= $2
                                                 THEN 0 ELSE failed_login_attempts + 1 END
              WHERE id = $1
          RETURNING lockout_until = $3",
        )
        .bind(row.id)
        .bind(MAX_FAILED_ATTEMPTS)
        .bind(now + LOCKOUT_SECONDS)
        .fetch_optional(&pool)
        .await;
        match locked {
            Ok(Some(true)) => {
                tracing::warn!(email = %p.email, "account locked after repeated failed logins");
            }
            Ok(_) => {}
            Err(e) => tracing::error!("DB failed login count: {e}"),
        }
        return Err((StatusCode::UNAUTHORIZED, "Invalid email or password"));
    }

    login_guard::clear(client_ip, &p.email);

    if row.failed_login_attempts != 0 || row.lockout_until != 0 {
        let _ = sqlx::query!(
            "UPDATE public.users SET failed_login_attempts = 0, lockout_until = 0 WHERE id = $1",
            row.id
        )
        .execute(&pool)
        .await;
    }

    // The password is right. A browser that hasn't proved this account's
    // inbox in the last 7 days gets a code first — the same rule for every
    // role, Admin included.
    let trusted = browser_is_trusted(&pool, &request_headers, row.id, now)
        .await
        .map_err(|e| {
            tracing::error!("DB trusted browser: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Login failed")
        })?;
    if !trusted {
        let theme = normalize_mail_theme(p.theme.as_deref());
        return login_code::start(&pool, row.id, &row.email, theme, now).await;
    }

    open_session(&pool, row.id, now, HeaderMap::new()).await
}

/// Signs the member in: ends their other sessions, opens a new one and sets
/// the session and csrf cookies, alongside whatever is already in `headers`
/// (a browser that has just been trusted brings its cookie). Shared by the
/// password step and the code step, so both sign in exactly the same way.
pub(super) async fn open_session(
    pool: &PgPool,
    user_id: Uuid,
    now: i64,
    mut headers: HeaderMap,
) -> Result<Response, E> {
    let failed = |e: sqlx::Error| {
        tracing::error!("DB: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, "Session creation failed")
    };

    let user: Option<(String, String, String, i64)> = sqlx::query_as(
        "SELECT username, email, CASE WHEN role='User' AND NOT EXISTS (
             SELECT 1 FROM public.kyc_submissions WHERE user_id=$1 AND status='approved'
         ) THEN 'Pending' ELSE role END, created_at FROM public.users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(failed)?;
    // Only if the account was deleted between the two steps.
    let (username, email, role, created_at) =
        user.ok_or((StatusCode::UNAUTHORIZED, "Invalid email or password"))?;

    let _ = sqlx::query("DELETE FROM public.sessions WHERE user_id = $1 OR expires_at <= $2")
        .bind(user_id)
        .bind(now)
        .execute(pool)
        .await;

    let session_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.sessions (id, user_id, created_at, expires_at) VALUES ($1, $2, $3, $4)",
    )
    .bind(session_id)
    .bind(user_id)
    .bind(now)
    .bind(now + SESSION_MAX_AGE)
    .execute(pool)
    .await
    .map_err(failed)?;

    tracing::info!(email = %email, %user_id, "user logged in");

    let csrf_token = new_csrf_token();
    headers.append(SET_COOKIE, session_cookie(session_id));
    headers.append(SET_COOKIE, csrf_cookie(&csrf_token));
    if let Some(clear) = clear_legacy_domain_csrf_cookie() {
        headers.append(SET_COOKIE, clear);
    }
    headers.insert(
        axum::http::header::HeaderName::from_static("x-csrf-token"),
        HeaderValue::from_str(&csrf_token).expect("valid csrf token"),
    );
    Ok((
        StatusCode::OK,
        headers,
        Json(UserResponse {
            id: user_id,
            username,
            email,
            role,
            created_at,
            expires_at: now + SESSION_MAX_AGE,
        }),
    )
        .into_response())
}
