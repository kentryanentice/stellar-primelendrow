pub mod api;
pub mod infra;
mod routes;

use std::{env, time::Duration};

use axum::http::HeaderValue;
use axum::{
    extract::Extension,
    http::Method,
    middleware::{self},
};
use dotenvy::dotenv;
use infra::csrf::enforce_csrf;
use infra::db::init_db_pool;
use infra::limiter::{ConcurrencyLimiter, enforce_concurrency};
use infra::payload::{PayloadCipher, enforce_payload, enforce_tunnel};
use infra::rate::{RateLimiter, enforce_rate_limit};
use routes::api_routes;
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    set_header::SetResponseHeaderLayer,
    trace::TraceLayer,
};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    dotenv().ok();

    let identity_worker = env::args().nth(1).as_deref() == Some("identity-worker");
    for secret in ["CREDIT_IDENTITY_SIGNER_SECRET", "LOAN_REGISTRY_SIGNER_SECRET"] {
        if !identity_worker && env::var_os(secret).is_some() {
            eprintln!("Supply {secret} only to identity-worker.");
            std::process::exit(1);
        }
    }

    let db_pool = init_db_pool().await;
    if let Err(reason) = api::kyc::testnet::check_database(&db_pool).await {
        eprintln!("Cannot start engine. {reason}");
        std::process::exit(1);
    }

    // Keep the Testnet signing credential out of the web deployment.
    if identity_worker {
        if let Err(reason) = api::kyc::registry::run(db_pool).await {
            eprintln!("Identity worker unavailable. {reason}");
            std::process::exit(1);
        }
        return;
    }

    // Run the same read-only startup checks without starting the HTTP
    // listener, payment workers, database sweeps or sending any evidence.
    if env::args().nth(1).as_deref() == Some("kyc-check") {
        match api::kyc::initialize(&db_pool).await {
            Ok(status) => println!("{status}"),
            Err(reason) => {
                eprintln!("KYC unavailable. {reason}");
                std::process::exit(1);
            }
        }
        return;
    }

    // `lr_engine reconcile` prints the collateral reconciliation report and
    // exits. Read-only, and nothing below starts — no server, no sweeps.
    if env::args().nth(1).as_deref() == Some("reconcile") {
        std::process::exit(api::lending::drift_report(&db_pool).await);
    }

    // `lr_engine loan-import` shows which loans would be copied into the loan
    // registry, and `loan-import compare` how the copies turned out. Both only
    // read. `loan-import queue <number>` is the one that queues them. Nothing
    // below starts.
    if env::args().nth(1).as_deref() == Some("loan-import") {
        let args: Vec<String> = env::args().skip(2).collect();
        std::process::exit(api::lending::registry::import(&db_pool, &args).await);
    }

    // Off unless its contract ID is set. Set wrongly, or before migration 063,
    // it would fail each loan later instead of this start.
    if let Err(reason) = api::lending::registry::ready(&db_pool).await {
        eprintln!("Cannot start engine. {reason}");
        std::process::exit(1);
    }

    let limiter = ConcurrencyLimiter::new(20);

    let device_secret = env::var("DEVICE_SECRET").unwrap_or_default();
    if device_secret.is_empty() {
        tracing::warn!(
            "DEVICE_SECRET is not set; device-id rate-limit signatures cannot be trusted"
        );
    }
    // Global capacity must dwarf the per-IP capacity: with the two equal, one
    // IP could drain the global bucket and 429 every other client.
    let rate_limiter = RateLimiter::new(10_000, 1000, Duration::from_secs(60), device_secret.clone());

    // Second, much tighter limiter for the two endpoints that trigger emails
    // (/auth/register, /auth/password-reset/request). The 60s per-address
    // cooldown caps sends per *victim*; this caps how many *distinct* victim
    // addresses one IP can target — under the general 1000/min limit a single
    // IP could burn mail quota on ~1000 strangers a minute. Same invariant as
    // above: global (300) dwarfs per-IP (5).
    let mail_rate_limiter = RateLimiter::new(300, 5, Duration::from_secs(60), device_secret.clone());
    let kyc_rate_limiter = RateLimiter::new(240, 15, Duration::from_secs(60), device_secret);

    if env::var("OTP_HASH_SECRET").map(|v| v.is_empty()).unwrap_or(true) {
        tracing::warn!(
            "OTP_HASH_SECRET is not set; verification codes are hashed with an empty key"
        );
    }

    if env::var("WORKER_SECRET").map(|v| v.is_empty()).unwrap_or(true) {
        tracing::warn!("WORKER_SECRET is not set; the mailer worker will reject all email sends");
    }

    // New scans require encryption and independent verification. No document
    // image is stored: automated enrollment keeps only keyed digests.
    if !infra::crypto::is_configured() {
        tracing::warn!(
            "KYC_ENC_KEY is not set or invalid (expects 64 hex chars); KYC submissions will be refused"
        );
    }

    // Lending rails fail closed: unconfigured means refused, not degraded —
    // these warnings are the operator's heads-up.
    if !infra::paypal::is_configured() && !infra::stripe::is_configured() {
        tracing::warn!(
            "No payment rail configured (PAYPAL_CLIENT_ID / PAYPAL_SECRET, or STRIPE_SECRET_KEY); pool deposits, loan repayments and payouts will all be refused"
        );
    }
    if infra::stripe::is_configured() {
        // Worth one line at boot: Stripe's test and live keys hit the same
        // host, so nothing else in the logs distinguishes a sandbox
        // deployment from a real one.
        tracing::info!(
            "Stripe rail configured ({})",
            if infra::stripe::is_live() { "LIVE" } else { "test" }
        );
        if infra::stripe::webhook_secret().is_none() {
            tracing::warn!(
                "STRIPE_WEBHOOK_SECRET not set; /stripe/webhook refuses every event, so Connect onboarding completing later won't be noticed until the member reloads Settings"
            );
        }
    }
    if infra::stellar::contract_id().is_none() {
        tracing::warn!(
            "COLLATERAL_CONTRACT_ID not set; XLM-collateral loans will be refused"
        );
    }
    // Printed because the vault has to be told the same key: a mismatch shows up
    // only when a borrower's claim fails.
    match infra::stellar::note::public_key() {
        Some(public_key) => tracing::info!(
            "Borrowers can sign for their own XLM return; the vault's set_repayment_key must be {public_key}"
        ),
        None => tracing::warn!(
            "COLLATERAL_REPAYMENT_KEY is not set or invalid (expects 64 hex chars); an administrator has to sign every XLM return"
        ),
    }

    // Payload encryption refuses to start half-configured: a key that can't be
    // parsed would have the frontend sealing every request to nothing.
    let payload_cipher = PayloadCipher::from_env().unwrap_or_else(|e| panic!("{e}"));
    match payload_cipher.public_key() {
        Some(public_key) => tracing::info!(
            "Payload encryption enabled ({}); the frontend's VITE_PAYLOAD_PUBLIC_KEY must be {public_key}",
            if payload_cipher.is_required() { "required" } else { "optional — plaintext still accepted" }
        ),
        None => tracing::warn!(
            "PAYLOAD_PRIVATE_KEY not set; request and response bodies are not payload-encrypted"
        ),
    }

    // Cloud Run always sets K_SERVICE, and there the TCP peer is the platform
    // front end — without the proxy-hop config every per-IP protection keys on
    // that one shared address (rate limits collapse, and the per-(IP, email)
    // login guard turns back into an account-lockout DoS). Refuse to start
    // rather than run looking protected while not being so.
    if env::var("K_SERVICE").is_ok() && env::var("TRUST_PROXY_HOPS").is_err() {
        panic!(
            "Running on Cloud Run without TRUST_PROXY_HOPS — per-IP rate limits and the login guard would key on the load balancer's address. Set TRUST_PROXY_HOPS=1."
        );
    }

    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());

    let client_url_raw =
        env::var("CLIENT_URL").unwrap_or_else(|_| "http://localhost:5173".to_string());

    let origins: Vec<HeaderValue> = client_url_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            HeaderValue::from_str(s).unwrap_or_else(|_| panic!("Invalid CLIENT_URL entry: {s}"))
        })
        .collect();

    if origins.is_empty() {
        panic!("CLIENT_URL must contain at least one origin");
    }

    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::ACCEPT,
            axum::http::header::HeaderName::from_static("x-csrf-token"),
            axum::http::header::HeaderName::from_static("x-client-name"),
            axum::http::header::HeaderName::from_static("x-client-version"),
            axum::http::header::HeaderName::from_static(infra::payload::KEY_HEADER),
            axum::http::header::HeaderName::from_static(infra::payload::ENCRYPTED_HEADER),
            axum::http::header::HeaderName::from_static(infra::payload::TYPE_HEADER),
        ])
        .expose_headers([
            axum::http::header::HeaderName::from_static("x-csrf-token"),
            axum::http::header::HeaderName::from_static(infra::payload::ENCRYPTED_HEADER),
            axum::http::header::HeaderName::from_static(infra::payload::TYPE_HEADER),
        ])
        .allow_credentials(true)
        // Every call now carries `x-payload-key`, so even GETs are preflighted;
        // caching the preflight keeps that to one OPTIONS per endpoint per 10min.
        .max_age(Duration::from_secs(600));

    match api::kyc::initialize(&db_pool).await {
        Ok(status) => tracing::info!("{status}"),
        Err(reason) => tracing::warn!("KYC unavailable. {reason}"),
    }

    infra::gc::spawn(db_pool.clone());
    // Retries payouts PayPal never received and reconciles the ones it did —
    // the only place a payout moves the books (028).
    infra::payouts::spawn(db_pool.clone());
    // Settles payments the engine was interrupted in the middle of capturing —
    // a restart mid-payment, or the database going away between the provider's
    // "yes" and the ledger write. First pass runs now, on the way up.
    api::lending::spawn_capture_recovery(db_pool.clone());
    // Pays the credit-score rise on loans whose term has now elapsed (047).
    // Repaying early closes the loan at once but does not bring the rise
    // forward, so the award has to come from a clock rather than from a
    // request.
    api::lending::spawn_term_end_scores(db_pool.clone());
    // Credits proceeds that loans disbursed before 050 never paid out to the
    // borrowers' pool balances. First pass now; hourly after as a backstop.
    api::lending::spawn_legacy_proceeds(db_pool.clone());
    // Starts the signer again for registrations it left behind, and closes the
    // ones it never signed, so no member waits for the next submission.
    api::kyc::registry::spawn_recovery(db_pool.clone());
    // The same for loan updates. Does nothing while the loan registry is off.
    api::lending::registry::spawn_recovery(db_pool.clone());

    let tunnel_cipher = payload_cipher.clone();
    let api = api_routes::routes(mail_rate_limiter, kyc_rate_limiter)
        // Innermost of the global layers: bodies are opened right before the
        // handlers and sealed right after, so CSRF, rate limits and CORS keep
        // working on headers exactly as before.
        .layer(middleware::from_fn(move |req, next| {
            enforce_payload(payload_cipher.clone(), req, next)
        }))
        .layer(Extension(db_pool))
        // CSRF sits inside the tunnel: it decides on the real method and path
        // ("GET is safe", the signed auth endpoints), which only exist once a
        // `POST /x` has been unwrapped.
        .layer(middleware::from_fn(enforce_csrf));

    // Two routers, because axum runs `Router::layer` middleware *after*
    // routing: a path rewritten inside the API router's own layers would
    // already have been routed as `/x`. This outer router matches nothing, so
    // every request reaches its fallback — the API router — and the layers
    // below run first, the tunnel included; the API router then routes the
    // real path the tunnel put back.
    let app = axum::Router::new()
        .fallback_service(api)
        // Unwraps `POST /x` into the call it carries. Inside the rate and
        // concurrency limits — neither reads the path — so a tunnelled body is
        // only buffered for a client those limits have already let through.
        .layer(middleware::from_fn(move |req, next| {
            enforce_tunnel(tunnel_cipher.clone(), req, next)
        }))
        .layer(middleware::from_fn(move |req, next| {
            enforce_rate_limit(rate_limiter.clone(), req, next)
        }))
        .layer(middleware::from_fn(move |req, next| {
            enforce_concurrency(limiter.clone(), req, next)
        }))
        .layer(cors)
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static("default-src 'none'"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
        ))
        .layer(TraceLayer::new_for_http());

    let addr = format!("0.0.0.0:{port}");
    println!("Server running on http://{addr}");

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .unwrap();
}
