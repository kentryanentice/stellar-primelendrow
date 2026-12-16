//! Runs only under scripts/check_integration.sh, with an isolated PostgreSQL instance.
use super::{
    evidence::{Mode, Outcome},
    scan::{
        begin,
        capture::{claim, publish},
        issue_wallet_challenge,
    },
    shared::binding,
    submit::{complete, wallet_message},
};
use crate::api::users::shared::{require_verified_user, session_cookie_name};
use axum::http::{HeaderMap, StatusCode};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

async fn account(pool: &PgPool) -> (Uuid, HeaderMap) {
    let user = Uuid::new_v4();
    let name = format!("test{}", user.simple());
    sqlx::query(
        "INSERT INTO users(id,username,email,role,password_hash) VALUES($1,$2,$3,'Pending','fake')",
    )
    .bind(user)
    .bind(&name)
    .bind(format!("{name}@example.invalid"))
    .execute(pool)
    .await
    .unwrap();
    (user, session(pool, user).await)
}

async fn session(pool: &PgPool, user: Uuid) -> HeaderMap {
    let sid = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sessions(id,user_id,created_at,expires_at) VALUES($1,$2,0,2100000000)",
    )
    .bind(sid)
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        "cookie",
        format!("{}={sid}", session_cookie_name()).parse().unwrap(),
    );
    headers
}

async fn attempt(pool: &PgPool, user: Uuid, h: &HeaderMap) -> Uuid {
    begin(
        pool,
        user,
        &binding(h).unwrap(),
        true,
        Utc::now().timestamp(),
    )
    .await
    .unwrap()
}

// Simulate the output of the evidence checks strictly inside this test DB.
async fn verified(pool: &PgPool, id: Uuid, doc: &str, person: &str, seed: u8) -> serde_json::Value {
    let nonce = Uuid::new_v4();
    let expires = Utc::now().timestamp() + 300;
    sqlx::query(
        "UPDATE kyc_attempts SET state='verified',doc_type='passport',doc_hash=$2,subject_hash=$3,
        wallet_nonce=$4,expires_at=$5 WHERE id=$1",
    )
    .bind(id)
    .bind(doc)
    .bind(person)
    .bind(nonce)
    .bind(expires)
    .execute(pool)
    .await
    .unwrap();
    let key = SigningKey::from_bytes(&[seed; 32]);
    let address = stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string();
    let msg = wallet_message(id, nonce, expires);
    let bytes = Sha256::digest(format!("Stellar Signed Message:\n{msg}"));
    let signature = STANDARD.encode(key.sign(&bytes).to_bytes());
    serde_json::json!({"attempt":id,"wallet_address":address.as_str(),"wallet_signature":signature})
}

async fn finish(pool: &PgPool, h: &HeaderMap, v: &serde_json::Value) -> StatusCode {
    match complete(
        pool,
        h,
        serde_json::from_value(v.clone()).unwrap(),
        Mode::Signed,
    )
    .await
    {
        Ok((code, _)) | Err((code, _)) => code,
    }
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn local_checks_never_activate_even_with_a_valid_wallet_signature() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (user, h) = account(&pool).await;
    let id = attempt(&pool, user, &h).await;
    sqlx::query("UPDATE kyc_attempts SET state='checking' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let challenge = issue_wallet_challenge(&pool, id, "fake-doc", "passport", Outcome::Checked)
        .await
        .unwrap();
    let result = serde_json::to_value(&challenge.0).unwrap();
    assert_eq!(result["activation_eligible"], false);
    assert!(
        issue_wallet_challenge(&pool, id, "fake-doc", "passport", Outcome::Checked)
            .await
            .is_err()
    );
    let msg = result["message"].as_str().unwrap();
    let key = SigningKey::from_bytes(&[12; 32]);
    let address = stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string();
    let bytes = Sha256::digest(format!("Stellar Signed Message:\n{msg}"));
    let signature = STANDARD.encode(key.sign(&bytes).to_bytes());
    let request = || {
        serde_json::from_value(serde_json::json!({"attempt":id,"wallet_address":address.as_str(),"wallet_signature":signature})).unwrap()
    };
    assert!(complete(&pool, &h, request(), Mode::Signed).await.is_err());
    let other = session(&pool, user).await;
    assert!(
        complete(&pool, &other, request(), Mode::Local)
            .await
            .is_err()
    );
    let (status, out) = complete(&pool, &h, request(), Mode::Local).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::to_value(&out.0).unwrap()["activated"], false);
    assert!(complete(&pool, &h, request(), Mode::Local).await.is_err());
    let clean:bool=sqlx::query_scalar("SELECT role='Pending' AND NOT EXISTS(SELECT 1 FROM kyc_submissions WHERE user_id=$1)
        AND NOT EXISTS(SELECT 1 FROM wallets WHERE user_id=$1)
        AND NOT EXISTS(SELECT 1 FROM kyc_audit_log WHERE user_id=$1)
        AND EXISTS(SELECT 1 FROM kyc_attempts WHERE user_id=$1 AND state='spent' AND doc_hash IS NULL AND subject_hash IS NULL)
        FROM users WHERE id=$1")
        .bind(user).fetch_one(&pool).await.unwrap();
    assert!(clean);
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn enrollment_regression() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (user, h) = account(&pool).await;
    let (other, oh) = account(&pool).await;
    let alternate = session(&pool, user).await;
    let expired = attempt(&pool, user, &h).await;
    let proof = verified(&pool, expired, "d", "p", 1).await;
    sqlx::query("UPDATE kyc_attempts SET expires_at=0 WHERE id=$1")
        .bind(expired)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(finish(&pool, &h, &proof).await, StatusCode::CONFLICT);
    let failed = attempt(&pool, user, &h).await;
    let good = verified(&pool, failed, "d", "p", 1).await;
    let mut bad = good.clone();
    bad["wallet_signature"] = "bad".into();
    assert_eq!(
        finish(&pool, &h, &bad).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(finish(&pool, &h, &good).await, StatusCode::CONFLICT);
    assert!(require_verified_user(&pool, &h).await.is_err());

    let id = attempt(&pool, user, &h).await;
    let mut incomplete = good.clone();
    incomplete["attempt"] = id.to_string().into();
    assert_eq!(finish(&pool, &h, &incomplete).await, StatusCode::CONFLICT);
    let proof = verified(&pool, id, "d", "p", 1).await;
    assert_eq!(
        finish(&pool, &alternate, &proof).await,
        StatusCode::CONFLICT
    );
    assert_eq!(finish(&pool, &oh, &proof).await, StatusCode::CONFLICT);
    let (one, two) = tokio::join!(finish(&pool, &h, &proof), finish(&pool, &h, &proof));
    assert!(matches!(
        (one, two),
        (StatusCode::CREATED, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::CREATED)
    ));
    assert_eq!(require_verified_user(&pool, &h).await.unwrap(), user);
    let stored:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM kyc_submissions k JOIN wallets w ON k.user_id=w.user_id
        JOIN kyc_audit_log a ON k.id=a.submission_id WHERE k.user_id=$1 AND k.status='approved'
        AND w.address=k.wallet_address AND w.status='active' AND k.id_number_enc IS NULL AND k.id_image_path IS NULL
        AND octet_length(k.member_reference)=32 AND a.action='automated_approval')")
        .bind(user).fetch_one(&pool).await.unwrap();
    assert!(stored);

    // An invite-only legacy account must have no member privileges.
    sqlx::query("UPDATE users SET role='User' WHERE id=$1")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    assert!(require_verified_user(&pool, &oh).await.is_err());
    sqlx::query("UPDATE users SET role='Pending' WHERE id=$1")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    for (doc, person, seed) in [("d", "p2", 2), ("d2", "p", 2), ("d2", "p2", 1)] {
        let id = attempt(&pool, other, &oh).await;
        let proof = verified(&pool, id, doc, person, seed).await;
        assert_eq!(finish(&pool, &oh, &proof).await, StatusCode::CONFLICT);
        let clean: bool = sqlx::query_scalar(
            "SELECT role='Pending' AND NOT EXISTS(SELECT 1 FROM kyc_submissions WHERE user_id=$1)
            AND NOT EXISTS(SELECT 1 FROM wallets WHERE user_id=$1) FROM users WHERE id=$1",
        )
        .bind(other)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(clean);
    }
    for _ in 0..2 {
        attempt(&pool, other, &oh).await;
    }
    assert_eq!(
        begin(
            &pool,
            other,
            &binding(&oh).unwrap(),
            false,
            Utc::now().timestamp()
        )
        .await
        .unwrap_err()
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn capture_receipts_rotate_once_and_only_under_the_original_session() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (user, h) = account(&pool).await;
    let (other, _) = account(&pool).await;
    let session_hash = binding(&h).unwrap();
    let alternate = binding(&session(&pool, user).await).unwrap();
    let id = attempt(&pool, user, &h).await;
    let take = |token| claim(&pool, id, user, &session_hash, token);
    assert!(take("first").await.is_err());
    publish(&pool, id, &session_hash, "first", true)
        .await
        .unwrap();
    assert!(take("wrong").await.is_err());
    assert!(
        claim(&pool, id, other, &session_hash, "first")
            .await
            .is_err()
    );
    assert!(claim(&pool, id, user, &alternate, "first").await.is_err());

    let (one, two) = tokio::join!(take("first"), take("first"));
    assert!(matches!(
        (one, two),
        (Ok(true), Err(_)) | (Err(_), Ok(true))
    ));
    publish(&pool, id, &session_hash, "second", false)
        .await
        .unwrap();
    assert!(take("first").await.is_err());
    assert!(take("second").await.is_ok());
    assert!(take("second").await.is_err());

    // A concurrent rescan wins over a late inference result.
    let new = attempt(&pool, user, &h).await;
    assert!(
        publish(&pool, id, &session_hash, "third", false)
            .await
            .is_err()
    );
    publish(&pool, new, &session_hash, "new", true)
        .await
        .unwrap();
    sqlx::query("UPDATE kyc_attempts SET expires_at=0 WHERE id=$1")
        .bind(new)
        .execute(&pool)
        .await
        .unwrap();
    assert!(claim(&pool, new, user, &session_hash, "new").await.is_err());
}

#[tokio::test]
#[ignore = "requires an isolated integration database and test-only KYC keys"]
async fn trusted_duplicates_stop_before_a_wallet_signature_is_requested() {
    use crate::infra::crypto;
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (owner, headers) = account(&pool).await;
    let doc = crypto::blind_index("abc-123").unwrap();
    let person = crypto::kyc_index(b"PrimeLendRow/person/v1\0test-member-one").unwrap();
    let id = attempt(&pool, owner, &headers).await;
    let v = verified(&pool, id, &doc, &person, 45).await;
    assert_eq!(finish(&pool, &headers, &v).await, StatusCode::CREATED);

    let (user, h) = account(&pool).await;
    for (number, subject, allowed) in [
        ("ABC 123", "test-member-two", false),
        ("different", "test-member-one", false),
        ("different", "test-member-two", true),
    ] {
        let id = attempt(&pool, user, &h).await;
        let session = binding(&h).unwrap();
        publish(&pool, id, &session, "final", true).await.unwrap();
        claim(&pool, id, user, &session, "final").await.unwrap();
        let decision = Outcome::Authenticated {
            subject: subject.into(),
        };
        let response = issue_wallet_challenge(&pool, id, number, "passport", decision).await;
        assert_eq!(response.is_ok(), allowed);
        let has_nonce: bool =
            sqlx::query_scalar("SELECT wallet_nonce IS NOT NULL FROM kyc_attempts WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(has_nonce, allowed);
    }
}
