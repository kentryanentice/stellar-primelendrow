//! In-process HTTP requests, after transport decryption. No listening port,
//! real ID, camera, external verifier, signing service or Stellar transaction.
use super::*;
use crate::{
    api::{
        kyc::regression::{account, session},
        users::shared::csrf_cookie_name,
    },
    infra::csrf::enforce_csrf,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::Request,
    middleware,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use std::net::SocketAddr;
use tower::ServiceExt;

async fn request(
    app: &Router,
    h: &HeaderMap,
    path: &str,
    body: Option<Value>,
    expected: u16,
) -> Value {
    let (status, bytes) = send(app, h, path, body).await;
    assert_eq!(status, expected, "{path}");
    if expected >= 400 {
        return Value::String(String::from_utf8(bytes).unwrap());
    }
    serde_json::from_slice(&bytes).unwrap()
}

async fn send(app: &Router, h: &HeaderMap, path: &str, body: Option<Value>) -> (u16, Vec<u8>) {
    let cookie = format!(
        "{}; {}=test-csrf; role=User",
        h["cookie"].to_str().unwrap(),
        csrf_cookie_name()
    );
    let req = Request::builder()
        .uri(path)
        .method(if body.is_some() { "POST" } else { "GET" })
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 8000))))
        .header("cookie", cookie)
        .header("x-csrf-token", "test-csrf")
        .header("x-user-role", "User")
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
    (status, bytes.to_vec())
}

fn blank_jpeg(shade: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    let photo = image::RgbImage::from_pixel(640, 480, image::Rgb([shade; 3]));
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&photo)
        .unwrap();
    bytes
}

// Start downstream cases at the same boundary as a successful scan, without
// a real identity. Only the test backend can seal and publish this receipt.
async fn scanned(pool: &PgPool, user: Uuid, h: &HeaderMap, doc: &[u8]) -> (Uuid, String) {
    let session = binding(h).unwrap();
    let now = Utc::now();
    let id = begin(pool, user, &session, true, now.timestamp())
        .await
        .unwrap();
    let token = Receipt {
        mode: mode().unwrap(),
        attempt: id,
        image_hash: Sha256::digest(doc).into(),
        progress: capture::Progress::start(mode().unwrap(), now.timestamp_millis() - 1000),
        turns: 0,
        identity: Identity {
            first_name: "TEST".into(),
            last_name: "EXAMPLE".into(),
            middle_name: String::new(),
            id_type: "philsys".into(),
            id_number: "0000000000000000".into(),
            dob: "1999-01-01".into(),
            expiry: None,
        },
    }
    .seal()
    .unwrap();
    capture::publish_scan(pool, id, &session, &token, "philsys")
        .await
        .unwrap();
    (id, token)
}

fn wallet(id: Uuid, message: &str) -> Value {
    let key = SigningKey::from_bytes(&[117; 32]);
    let address = stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes());
    let digest = Sha256::digest(format!("Stellar Signed Message:\n{message}"));
    json!({"attempt":id, "wallet_address":format!("{address}"),
           "wallet_signature":STANDARD.encode(key.sign(&digest).to_bytes())})
}

async fn unchanged(app: &Router, pool: &PgPool, user: Uuid, h: &HeaderMap) {
    let clean: bool = sqlx::query_scalar(
        "SELECT role='Pending'
            AND NOT EXISTS(SELECT 1 FROM kyc_submissions WHERE user_id=$1)
            AND NOT EXISTS(SELECT 1 FROM wallets WHERE user_id=$1)
            AND NOT EXISTS(SELECT 1 FROM kyc_audit_log WHERE user_id=$1)
            AND NOT EXISTS(SELECT 1 FROM identity_registry_jobs j
                JOIN kyc_attempts a ON a.id=j.attempt_id WHERE a.user_id=$1)
          FROM users WHERE id=$1",
    )
    .bind(user)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(clean);
    let status = request(app, h, "/kyc/status", None, 200).await;
    assert_eq!(status["status"], "none");
    assert_eq!(status["enrollment_available"], true);
    assert_eq!(status["registry"], Value::Null);
    assert_eq!(
        request(app, h, "/auth/session", None, 200).await["role"],
        "Pending"
    );
    request(app, h, "/credit/score", None, 403).await;
}

// Nothing the browser sent may persist. Scan every text, JSON and binary column
// for the synthetic identity in scanned(), the trusted subject and JPEG data.
async fn retention(pool: &PgPool, demo: bool) {
    const MARKERS: &str = r"EXAMPLE|1999-01-01|synthetic-owner-117|(^|[^0-9A-Za-z])0{16}([^0-9A-Za-z]|$)|/9j/|data:image";
    let columns: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT c.table_name::text, c.column_name::text, c.data_type::text
           FROM information_schema.columns c
           JOIN information_schema.tables t USING (table_schema, table_name)
          WHERE c.table_schema='public' AND t.table_type='BASE TABLE'
            AND c.data_type IN ('text','character varying','character','json','jsonb','bytea')
          ORDER BY 1, 2",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let mut hits = Vec::new();
    for (table, column, kind) in &columns {
        let field = quote(column);
        let test = if kind == "bytea" {
            format!("encode({field},'escape') ~ $1 OR encode({field},'hex') LIKE 'ffd8ff%'")
        } else {
            format!("{field}::text ~ $1")
        };
        let sql = format!("SELECT count(*) FROM public.{} WHERE {test}", quote(table));
        let found: i64 = sqlx::query_scalar(&sql)
            .bind(MARKERS)
            .fetch_one(pool)
            .await
            .unwrap();
        if found > 0 {
            hits.push(format!("{table}.{column}: {found}"));
        }
    }
    let (personal, envelopes): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM kyc_submissions WHERE member_reference IS NOT NULL
                   AND (first_name_enc IS NOT NULL OR middle_name_enc IS NOT NULL
                        OR last_name_enc IS NOT NULL OR dob_enc IS NOT NULL OR id_number_enc IS NOT NULL
                        OR face_match_score IS NOT NULL OR id_image_path IS NOT NULL
                        OR selfie_image_path IS NOT NULL)),
                (SELECT count(*) FROM identity_registry_jobs WHERE state='confirmed' AND envelope IS NOT NULL)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let attempts: Vec<(String, i64)> =
        sqlx::query_as("SELECT state, count(*) FROM kyc_attempts GROUP BY state ORDER BY state")
            .fetch_all(pool)
            .await
            .unwrap();
    println!(
        "retention | {} database | {} columns scanned | marker hits {} | automated submissions with personal fields {personal} | confirmed jobs keeping a signed envelope {envelopes} | attempts by state {attempts:?}",
        if demo { "Testnet" } else { "service" },
        columns.len(),
        hits.len()
    );
    assert!(hits.is_empty(), "{hits:?}");
    assert_eq!((personal, envelopes), (0, 0));
}

pub(crate) async fn check_browser_inputs(api: Router) {
    // Put the engine's own log lines in the run output for the log scan.
    let _ = tracing_subscriber::fmt::try_init();
    let demo = testnet::enabled().unwrap();
    if !demo {
        assert_eq!(
            std::env::var("KYC_VERIFIER_URL").as_deref(),
            Ok("https://verifier.invalid")
        );
    }
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    testnet::check_database(&pool).await.unwrap();
    if demo {
        assert!(testnet::check_binding(&pool, None).await.is_err());
        assert!(
            testnet::check_binding(&pool, Some("different registry"))
                .await
                .is_err()
        );
    } else {
        assert!(
            testnet::check_binding(&pool, Some(&registry::contract().unwrap()))
                .await
                .is_err()
        );
    }
    initialize(&pool).await.unwrap();
    assert_eq!(
        mode(),
        Some(if demo { Mode::Testnet } else { Mode::Service })
    );
    let app = api
        .layer(Extension(pool.clone()))
        .layer(middleware::from_fn(enforce_csrf));
    let doc = blank_jpeg(255);
    let image = STANDARD.encode(&doc);
    let frame = STANDARD.encode(blank_jpeg(120));
    let frames = vec![&frame; 5];
    let captures = vec![&frame; 3];

    let (scanner, sh) = account(&pool).await;
    let status = request(&app, &sh, "/kyc/status", None, 200).await;
    assert_eq!(
        status["verification_mode"],
        if demo { "testnet" } else { "service" }
    );
    let direct = wallet(Uuid::new_v4(), "no scan");
    let mut fabricated = direct.clone();
    fabricated["id_image"] = json!("");
    fabricated["selfie_image"] = json!("");
    fabricated["face_match_score"] = json!(99);
    fabricated["liveness_passed"] = json!(true);
    request(&app, &sh, "/kyc/submit", Some(fabricated), 422).await;
    request(&app, &sh, "/kyc/submit", Some(direct), 409).await;
    println!("no scan: empty ID and selfie with fabricated scores -> 422, wallet only -> 409");
    for (case, body, code) in [
        ("missing ID", json!({}), 422),
        (
            "client policy",
            json!({"id_image":image,"verification_mode":"testnet"}),
            422,
        ),
        (
            "client identity",
            json!({"id_image":image, "identity":{"first_name":"TEST"}}),
            422,
        ),
        ("empty ID", json!({"id_image":""}), 422),
        (
            "empty data URL",
            json!({"id_image":"data:image/jpeg;base64,"}),
            422,
        ),
        (
            "text as JPEG",
            json!({"id_image":STANDARD.encode(b"not a photo")}),
            422,
        ),
        (
            "truncated JPEG",
            json!({"id_image":STANDARD.encode([255,216,255])}),
            422,
        ),
        ("blank full-size JPEG", json!({"id_image":image}), 422),
        ("sixth scan", json!({"id_image":image}), 429),
    ] {
        request(&app, &sh, "/kyc/scan", Some(body), code).await;
        println!("scan: {case} -> {code}");
    }
    unchanged(&app, &pool, scanner, &sh).await;

    let (user, h) = account(&pool).await;
    let other = session(&pool, user).await;
    let (id, token) = scanned(&pool, user, &h, &doc).await;
    let mut changed = hex::decode(&token).unwrap();
    changed[10] ^= 1;
    let capture = json!({"attempt":id,"receipt":token,"frames":frames});
    request(&app, &other, "/kyc/capture", Some(capture.clone()), 409).await;
    for (case, field, value, code) in [
        ("invented liveness", "liveness_passed", json!(true), 422),
        ("invented pose", "pose", json!("front"), 422),
        ("missing frames", "frames", json!([]), 422),
        (
            "edited receipt",
            "receipt",
            json!(hex::encode(changed)),
            409,
        ),
    ] {
        let mut body = capture.clone();
        body[field] = value;
        request(&app, &h, "/kyc/capture", Some(body), code).await;
        println!("capture: {case} -> {code}");
    }
    let rejected = request(&app, &h, "/kyc/capture", Some(capture.clone()), 422).await;
    assert_eq!(rejected, failure(Error::Face).1);
    request(&app, &h, "/kyc/capture", Some(capture), 409).await;
    println!("capture: blank 640x480 frames -> 422 (face detection), replay -> 409");
    request(
        &app,
        &h,
        "/kyc/submit",
        Some(wallet(id, "skip verification")),
        409,
    )
    .await;

    for (case, document, photos) in [
        ("empty ID", "", json!(captures)),
        ("empty faces", image.as_str(), json!(["", "", ""])),
        ("different ID", frame.as_str(), json!(captures)),
        ("skipped liveness", image.as_str(), json!(captures)),
    ] {
        let (id, receipt) = scanned(&pool, user, &h, &doc).await;
        let body = json!({"attempt":id,"receipt":receipt,"id_image":document,"captures":photos});
        for (key, value) in [
            ("face_match_score", json!(0.999)),
            ("approved", json!(true)),
        ] {
            let mut altered = body.clone();
            altered[key] = value;
            request(&app, &h, "/kyc/verify", Some(altered), 422).await;
        }
        request(&app, &h, "/kyc/verify", Some(body), 422).await;
        request(&app, &h, "/kyc/submit", Some(wallet(id, "unverified")), 409).await;
        println!("verify: {case} -> 422, submit -> 409");
    }
    let issued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kyc_attempts WHERE user_id IN ($1,$2)
         AND (state='verified' OR wallet_nonce IS NOT NULL OR subject_hash IS NOT NULL)",
    )
    .bind(scanner)
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(issued, 0);
    unchanged(&app, &pool, user, &h).await;
    println!("invalid evidence: no wallet challenge, submission, wallet, job or verified access");

    // Control: insert a synthetic trusted decision on the server, then send a real
    // wallet signature through the same route. Only the original body may queue.
    let (owner, oh) = account(&pool).await;
    let challenge = async || {
        let (id, receipt) = scanned(&pool, owner, &oh, &doc).await;
        capture::claim(&pool, id, owner, &binding(&oh).unwrap(), &receipt)
            .await
            .unwrap();
        let trusted = if demo {
            Outcome::Testnet
        } else {
            Outcome::Authenticated {
                subject: "synthetic-owner-117".into(),
            }
        };
        let policy = RUNTIME.get().unwrap().policy.as_ref().unwrap();
        let challenge = issue_wallet_challenge(
            &pool,
            id,
            "0000000000000000",
            "philsys",
            trusted,
            Some((policy, i64::MAX)),
        )
        .await
        .unwrap();
        (id, wallet(id, &challenge.message))
    };
    let (spent, original) = challenge().await;
    request(
        &app,
        &oh,
        "/kyc/submit",
        Some(wallet(spent, "wrong message")),
        422,
    )
    .await;
    request(&app, &oh, "/kyc/submit", Some(original), 409).await;
    unchanged(&app, &pool, owner, &oh).await;
    println!("wrong wallet signature -> 422, reuse of spent challenge -> 409");
    let (id, valid) = challenge().await;
    for (field, value) in [
        ("id_image", json!("")),
        ("captures", json!([])),
        ("face_match_score", json!(100)),
        ("liveness_passed", json!(true)),
        ("approved", json!(true)),
        ("role", json!("User")),
        ("member_hash", json!("f".repeat(64))),
        ("tx_hash", json!("e".repeat(64))),
        ("activated", json!(true)),
        ("registry_pending", json!(false)),
        ("job", json!("untrusted")),
        ("renew", json!(true)),
        ("expected_revision", json!(99)),
        ("wallet_proven", json!(true)),
    ] {
        let mut altered = valid.clone();
        altered[field] = value;
        request(&app, &oh, "/kyc/submit", Some(altered), 422).await;
        println!("submit: added {field} -> 422");
    }
    request(&app, &h, "/kyc/submit", Some(valid.clone()), 409).await;
    // No manual approval route exists to approve oneself through.
    request(
        &app,
        &oh,
        "/kyc/admin/review",
        Some(json!({"submission_id":id,"decision":"approve"})),
        404,
    )
    .await;
    unchanged(&app, &pool, owner, &oh).await;
    let result = request(&app, &oh, "/kyc/submit", Some(valid.clone()), 202).await;
    assert_eq!(result["registry_pending"], true);
    assert_eq!(result["activated"], false);
    request(&app, &oh, "/kyc/submit", Some(valid), 409).await;
    request(&app, &oh, "/credit/score", None, 403).await;
    let state: (String, String, String, String) = sqlx::query_as(
        "SELECT u.role, k.status, w.status, j.state FROM users u JOIN kyc_submissions k ON k.user_id=u.id
        JOIN wallets w ON w.user_id=u.id JOIN identity_registry_jobs j USING(member_hash) WHERE u.id=$1"
    ).bind(owner).fetch_one(&pool).await.unwrap();
    assert_eq!(
        state,
        (
            "Pending".into(),
            "registering".into(),
            "registering".into(),
            "queued".into()
        )
    );
    println!(
        "control: simulated trusted evidence + genuine test wallet signature -> 202 pending, replay -> 409, credit -> 403"
    );

    if demo {
        testnet_controls(&app, &pool, owner, &oh, &doc).await;
    }
    retention(&pool, demo).await;
}

// Positive decisions and the three specific engine failures below are
// synthetic. Blank frames above actually exercise the face detector.
async fn testnet_controls(app: &Router, pool: &PgPool, owner: Uuid, oh: &HeaderMap, doc: &[u8]) {
    let policy = RUNTIME.get().unwrap().policy.as_ref().unwrap();
    assert_eq!(policy.ttl, 5);
    let confirm = async || {
        for _ in 0..2 {
            registry::simulated_step(pool, &policy.contract)
                .await
                .unwrap();
        }
    };
    let current = async || {
        sqlx::query_as::<_, (Vec<u8>, i64, i64, bool)>(
            "SELECT member_hash,revision,expires_at,pending FROM credit_identities WHERE user_id=$1"
        ).bind(owner).fetch_one(pool).await.unwrap()
    };
    confirm().await;
    let first = current().await;
    assert_eq!(first.1, 1);
    assert!(!first.3);

    // New loans need a current verification. Repayment and history do not.
    use crate::api::kyc::regression::{history, seed_history};
    let (_, active_loan) = seed_history(pool, owner).await;
    let stored = history(pool, owner).await;
    let views = async || {
        json!({
            "loans": request(app, oh, "/loans?recent=false", None, 200).await,
            "history": request(app, oh, "/loans/history", Some(json!({})), 200).await,
            "payments": request(app, oh, "/loans/payments", Some(json!({})), 200).await,
            "credit": request(app, oh, "/credit/history", None, 200).await,
        })
    };
    let records = views().await;
    let network = crate::infra::stellar::stand_in::Network::start(pool).await;
    network.says(&first.0, Some("Verified"));
    let apply = json!({"product":"deposit_backed","amount":60000,"term_months":3});
    let (code, _) = send(app, oh, "/loans/apply", Some(apply.clone())).await;
    assert_eq!((code, network.asked()), (409, 1));
    println!("borrowing while current: /loans/apply -> {code}, past the verification gate (a loan is already open)");

    let mut tx = pool.begin().await.unwrap();
    assert!(
        registry::current_at(&mut tx, owner, &policy.contract, first.2 - 1)
            .await
            .unwrap()
    );
    assert!(
        !registry::current_at(&mut tx, owner, &policy.contract, first.2)
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();

    let (other, h) = account(pool).await;
    let take = async |user, headers: &HeaderMap| {
        let (id, token) = scanned(pool, user, headers, doc).await;
        capture::claim(pool, id, user, &binding(headers).unwrap(), &token)
            .await
            .unwrap();
        id
    };
    let challenge = async |id| {
        issue_wallet_challenge(
            pool,
            id,
            "0000000000000000",
            "philsys",
            Outcome::Testnet,
            Some((policy, i64::MAX)),
        )
        .await
    };
    assert!(challenge(take(other, &h).await).await.is_err());
    let (id, token) = scanned(pool, other, &h, doc).await;
    sqlx::query("UPDATE kyc_attempts SET expires_at=0 WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        capture::claim(pool, id, other, &binding(&h).unwrap(), &token)
            .await
            .is_err()
    );
    for error in [Error::Motion, Error::Presentation] {
        let id = take(other, &h).await;
        let (_, worker) = reserve().unwrap();
        let result = run::<()>(pool, id, "capture", worker, move |_| Err(error.into())).await;
        assert_eq!(result.unwrap_err().0, 422);
        request(app, &h, "/kyc/submit", Some(wallet(id, "unverified")), 409).await;
    }
    unchanged(app, pool, other, &h).await;

    // Let the real short-lived test policy expire before a failed renewal.
    let wait_ms = (first.2 * 1000 - Utc::now().timestamp_millis()).clamp(0, 5000);
    tokio::time::sleep(std::time::Duration::from_millis(wait_ms as u64 + 20)).await;
    assert!(Utc::now().timestamp() >= first.2);
    let (code, body) = send(app, oh, "/loans/apply", Some(apply)).await;
    let body = String::from_utf8(body).unwrap();
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("Your verification has expired. Renew it before borrowing."), "{body}");
    assert_eq!(views().await, records);
    let repayment = crate::api::lending::intents::reserve_repay(pool, owner, "stripe", active_loan).await;
    assert!(repayment.is_ok(), "{:?}", repayment.err());
    println!(
        "after expiry: /loans/apply -> 403 verification expired | /loans, /loans/history, /loans/payments, /credit/history -> 200, unchanged | repayment checkout reserved"
    );
    // The reservation may show on the loan views. Compare from here on.
    let records = views().await;
    let id = take(owner, oh).await;
    let (_, worker) = reserve().unwrap();
    let rejected = run::<()>(pool, id, "verify", worker, |_| {
        Err(Error::FaceMismatch.into())
    })
    .await;
    assert_eq!(rejected, Err(failure(Error::Face)));
    request(app, oh, "/kyc/submit", Some(wallet(id, "unverified")), 409).await;
    assert_eq!(current().await, first);
    assert_eq!(views().await, records);

    let id = take(owner, oh).await;
    let proof = challenge(id).await.unwrap();
    request(
        app,
        oh,
        "/kyc/submit",
        Some(wallet(id, &proof.message)),
        202,
    )
    .await;
    confirm().await;
    let renewed = current().await;
    assert_eq!(renewed.0, first.0);
    assert_eq!(renewed.1, 2);
    assert!(renewed.2 > first.2 && !renewed.3);
    assert_eq!(views().await, records);
    assert_eq!(history(pool, owner).await, stored);
    println!(
        "history | Testnet run | same loans, schedule, payments and score through expiry, a failed renewal and renewal to revision 2"
    );
    println!(
        "Testnet simulation passed issuance, expired renewal, duplicate, rejected renewal and replay controls"
    );
}
