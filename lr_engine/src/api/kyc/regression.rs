//! Runs only under scripts/check_integration.sh, with an isolated PostgreSQL instance.
use super::{
    evidence::{Mode, Outcome},
    registry::{self, Policy},
    scan::{
        begin,
        capture::{claim, publish},
        issue_wallet_challenge,
    },
    shared::binding,
    submit::{complete, complete_with, wallet_message},
};
use crate::api::users::shared::{require_verified_user, session_cookie_name};
use axum::http::{HeaderMap, StatusCode};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[test]
fn browser_cannot_supply_decisions_at_any_step() {
    use super::scan::{Scan, Verify, capture::Capture};
    use serde_json::json;
    for field in [
        "identity",
        "id_number",
        "score",
        "liveness_passed",
        "face_match_score",
        "approved",
        "member_hash",
        "verification_mode",
        "activation_eligible",
        "registry_pending",
        "tx_hash",
    ] {
        let mut scan = json!({"id_image":"test"});
        let mut capture =
            json!({"attempt":Uuid::new_v4(),"receipt":"opaque","frames":["1","2","3","4","5"]});
        let mut verify = json!({"attempt":Uuid::new_v4(),"receipt":"opaque","id_image":"test","captures":["a","b","c"]});
        for body in [&mut scan, &mut capture, &mut verify] {
            body[field] = json!(true);
        }
        assert!(serde_json::from_value::<Scan>(scan).is_err());
        assert!(serde_json::from_value::<Capture>(capture).is_err());
        assert!(serde_json::from_value::<Verify>(verify).is_err());
    }
    assert!(super::shared::decode_image("").is_err());
    assert!(super::shared::decode_image("data:image/jpeg;base64,").is_err());
}

pub(crate) async fn account(pool: &PgPool) -> (Uuid, HeaderMap) {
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

pub(crate) async fn session(pool: &PgPool, user: Uuid) -> HeaderMap {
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

pub(crate) async fn attempt(pool: &PgPool, user: Uuid, h: &HeaderMap) -> Uuid {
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

/// The registry the simulated confirmations in this suite are pinned to.
pub(crate) fn test_registry() -> String {
    policy().contract
}

fn policy() -> Policy {
    Policy {
        contract: format!("{}", stellar_strkey::Contract([23; 32])),
        verifier: "signed",
        threshold: 0.5,
        ttl: 86400,
    }
}

async fn prepared(pool: &PgPool, id: Uuid, hash: &str) -> registry::Job {
    sqlx::query_as(
        "UPDATE identity_registry_jobs SET state='prepared',tx_hash=$2,envelope='simulation'
        WHERE attempt_id=$1 AND state='queued' RETURNING *",
    )
    .bind(id)
    .bind(hash)
    .fetch_one(pool)
    .await
    .unwrap()
}

// Simulate the output of the evidence checks strictly inside this test DB.
pub(crate) async fn verified(pool: &PgPool, id: Uuid, doc: &str, person: &str, seed: u8) -> serde_json::Value {
    verified_with(pool, id, doc, person, seed, 300).await
}

// The same, with this many seconds left to sign the wallet challenge.
async fn verified_with(
    pool: &PgPool,
    id: Uuid,
    doc: &str,
    person: &str,
    seed: u8,
    left: i64,
) -> serde_json::Value {
    let nonce = Uuid::new_v4();
    let expires = Utc::now().timestamp() + left;
    sqlx::query(
        "UPDATE kyc_attempts SET state='verified',doc_type='passport',doc_hash=$2,subject_hash=$3,
        wallet_nonce=$4,expires_at=$5,registry_contract=$6,document_index=$7,verifier='signed',face_threshold=0.5,policy_until=$5+86400 WHERE id=$1",
    )
    .bind(id)
    .bind(doc)
    .bind(person)
    .bind(nonce)
    .bind(expires)
    .bind(policy().contract)
    .bind(registry::document_index("passport",doc).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let key = SigningKey::from_bytes(&[seed; 32]);
    let address = stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string();
    let msg = wallet_message(id, nonce, expires, &policy().contract);
    let bytes = Sha256::digest(format!("Stellar Signed Message:\n{msg}"));
    let signature = STANDARD.encode(key.sign(&bytes).to_bytes());
    serde_json::json!({"attempt":id,"wallet_address":address.as_str(),"wallet_signature":signature})
}

pub(crate) async fn finish(pool: &PgPool, h: &HeaderMap, v: &serde_json::Value) -> StatusCode {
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
    let challenge =
        issue_wallet_challenge(&pool, id, "fake-doc", "passport", Outcome::Checked, None)
            .await
            .unwrap();
    let result = serde_json::to_value(&challenge.0).unwrap();
    assert_eq!(result["activation_eligible"], false);
    assert!(
        issue_wallet_challenge(&pool, id, "fake-doc", "passport", Outcome::Checked, None)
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
    // No cloud execution was accepted. Roll back the proof, wallet and
    // outbox together so that the original signature is still usable.
    let failure = complete_with(
        &pool,
        &h,
        serde_json::from_value(proof.clone()).unwrap(),
        Mode::Signed,
        async { Err(super::shared::UNAVAILABLE) },
    )
    .await;
    assert!(matches!(failure, Err((StatusCode::SERVICE_UNAVAILABLE, _))));
    let clean: bool = sqlx::query_scalar(
        "SELECT state='verified'
        AND NOT EXISTS(SELECT FROM identity_registry_jobs WHERE attempt_id=$1)
        AND NOT EXISTS(SELECT FROM kyc_submissions WHERE user_id=$2)
        AND NOT EXISTS(SELECT FROM wallets WHERE user_id=$2)
        FROM kyc_attempts WHERE id=$1",
    )
    .bind(id)
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(clean);
    let (one, two) = tokio::join!(finish(&pool, &h, &proof), finish(&pool, &h, &proof));
    assert!(matches!(
        (one, two),
        (StatusCode::ACCEPTED, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::ACCEPTED)
    ));
    assert!(require_verified_user(&pool, &h).await.is_err());
    assert!(
        begin(
            &pool,
            user,
            &binding(&h).unwrap(),
            true,
            Utc::now().timestamp()
        )
        .await
        .is_err()
    );
    let hash = "a".repeat(64);
    let job = prepared(&pool, id, &hash).await;
    assert!(
        registry::confirm(&pool, &job, "wrong registry", &hash, 99)
            .await
            .is_err()
    );
    assert!(
        registry::confirm(&pool, &job, &policy().contract, "wrong hash", 99)
            .await
            .is_err()
    );
    assert!(require_verified_user(&pool, &h).await.is_err());
    registry::confirm(&pool, &job, &policy().contract, &hash, 99)
        .await
        .unwrap();
    assert!(
        registry::confirm(&pool, &job, &policy().contract, &hash, 99)
            .await
            .is_err()
    );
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
    assert_eq!(finish(&pool, &headers, &v).await, StatusCode::ACCEPTED);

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
        let response = issue_wallet_challenge(
            &pool,
            id,
            number,
            "passport",
            decision,
            Some((&policy(), i64::MAX)),
        )
        .await;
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

#[tokio::test]
#[ignore = "requires a disposable database and isolated KYC keys"]
async fn registration_and_renewal_use_one_reference_and_no_browser_decision() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (user, h) = account(&pool).await;
    let contract = policy().contract;
    let mut member = Vec::new();
    let mut original_expiry = 0;
    for (i, seed) in [76, 76, 76, 76].into_iter().enumerate() {
        let id = attempt(&pool, user, &h).await;
        let data = verified(
            &pool,
            id,
            "renew-doc",
            if i == 1 {
                "another-subject"
            } else {
                "renew-subject"
            },
            seed,
        )
        .await;
        // A different trusted person cannot replace the member behind this login.
        if i == 1 {
            assert_eq!(finish(&pool, &h, &data).await, StatusCode::CONFLICT);
            continue;
        }
        let end = Utc::now().timestamp() + 86400 + (i as i64) * 60;
        sqlx::query("UPDATE kyc_attempts SET policy_until=$2 WHERE id=$1")
            .bind(id)
            .bind(end)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(finish(&pool, &h, &data).await, StatusCode::ACCEPTED);
        let (digest,revision,expires,pending):(Vec<u8>,i64,Option<i64>,bool)=sqlx::query_as(
            "SELECT member_hash,revision,expires_at,pending FROM credit_identities WHERE user_id=$1")
            .bind(user).fetch_one(&pool).await.unwrap();
        assert!(pending);
        if i == 0 {
            assert_eq!(revision, 0);
            assert_eq!(expires, None);
            member = digest.clone();
            original_expiry = end;
        } else {
            assert_eq!(revision, 1);
            assert_eq!(expires, Some(original_expiry));
            assert_eq!(digest, member);
        }
        let hash = format!("{:064x}", 500 + i);
        let job = prepared(&pool, id, &hash).await;
        if i == 2 {
            sqlx::query(
                "UPDATE identity_registry_jobs SET receipt=receipt||' ' WHERE attempt_id=$1",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
            let altered =
                sqlx::query_as("SELECT * FROM identity_registry_jobs WHERE attempt_id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert!(
                registry::confirm(&pool, &altered, &contract, &hash, 20)
                    .await
                    .is_err()
            );
            sqlx::query("UPDATE identity_registry_jobs SET state='failed',envelope=NULL WHERE attempt_id=$1").bind(id).execute(&pool).await.unwrap();
            continue;
        }
        registry::confirm(&pool, &job, &contract, &hash, 40 + i as u32)
            .await
            .unwrap();
    }
    let (rev,links):(i64,i64)=sqlx::query_as("SELECT revision,(SELECT count(*) FROM wallets WHERE user_id=$1 AND status='active') FROM credit_identities WHERE user_id=$1")
       .bind(user).fetch_one(&pool).await.unwrap();
    assert_eq!((rev, links), (2, 1));
    let visible = super::status::status(axum::Extension(pool.clone()), h)
        .await
        .unwrap();
    let json = serde_json::to_value(visible.0).unwrap();
    assert_eq!(json["registry"]["member_hash"], hex::encode(member));
    assert_eq!(json["registry"]["current"], true);
    assert!(!json.to_string().contains("renew-"));
    assert!(!json.to_string().contains("receipt"));
}

#[test]
#[ignore = "requires the disposable KYC hashing key"]
fn document_transition_hash_is_domain_separated() {
    use crate::infra::crypto;
    let expected = crypto::kyc_index(b"PrimeLendRow/document/v1\0PHL-DFA\0PASSPORT\0ABC123");
    assert!(expected.is_some());
    assert_eq!(registry::document_index("passport", "abc- 123"), expected);
    assert_ne!(registry::document_index("philsys", "ABC123"), expected);
    assert_ne!(
        registry::document_index("drivers-license", "ABC123"),
        expected
    );
    assert_ne!(crypto::blind_index("ABC123"), expected);
    assert!(registry::document_index("unknown", "ABC123").is_none());
    assert!(registry::document_index("passport", "---").is_none());
}

#[tokio::test]
#[ignore = "needs isolated PostgreSQL, Node and the locked Stellar SDK"]
async fn registry_worker_uses_authenticated_job_and_real_testnet_xdr() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (user, h) = account(&pool).await;
    let policy = Policy {
        contract: format!("{}", stellar_strkey::Contract([24; 32])),
        ..policy()
    };
    let id = attempt(&pool, user, &h).await;
    let session = binding(&h).unwrap();
    publish(&pool, id, &session, "final", true).await.unwrap();
    claim(&pool, id, user, &session, "final").await.unwrap();
    let evidence = Outcome::Authenticated {
        subject: "simulation-4efc7059".to_owned(),
    };
    let body = issue_wallet_challenge(
        &pool,
        id,
        "SIMULATED0001",
        "passport",
        evidence,
        Some((&policy, i64::MAX)),
    )
    .await
    .unwrap();
    let msg = serde_json::to_value(&body.0).unwrap()["message"]
        .as_str()
        .unwrap()
        .to_owned();
    let key = SigningKey::from_bytes(&[82; 32]);
    let digest = Sha256::digest(format!("Stellar Signed Message:\n{msg}"));
    let address = stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes());
    let data = serde_json::json!({"attempt":id,"wallet_address":format!("{address}"),
        "wallet_signature":STANDARD.encode(key.sign(&digest).to_bytes())});
    let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
        .await
        .unwrap();
    listener.listen("plr_identity_ready").await.unwrap();
    let mut worker = std::pin::pin!(registry::simulated_step(&pool, &policy.contract));
    let result = complete_with(
        &pool,
        &h,
        serde_json::from_value(data.clone()).unwrap(),
        Mode::Signed,
        async {
            // Even a job that starts before the commit must see the new row.
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), &mut worker)
                    .await
                    .is_err()
            );
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(result.0, StatusCode::ACCEPTED);
    let notification = tokio::time::timeout(std::time::Duration::from_secs(2), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(notification.payload().is_empty());
    worker.await.unwrap();
    let (state,raw,redacted):(String,bool,bool)=sqlx::query_as(
        "SELECT state,envelope IS NOT NULL,receipt NOT LIKE '%SIMULATED0001%' AND receipt NOT LIKE '%simulation-4efc7059%' AND receipt NOT LIKE '%score%' FROM identity_registry_jobs WHERE attempt_id=$1")
        .bind(id).fetch_one(&pool).await.unwrap();
    assert_eq!(state, "prepared");
    assert!(raw && redacted);
    assert!(require_verified_user(&pool, &h).await.is_err());
    registry::simulated_step(&pool, &policy.contract)
        .await
        .unwrap();
    let (expires, ledger, revision, hash): (i64, i64, i64, String) = sqlx::query_as(
        "SELECT expires_at,ledger,revision,tx_hash FROM credit_identities WHERE user_id=$1",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((ledger, revision, hash.len()), (96, 1, 64));
    let private: bool = sqlx::query_scalar(
        "SELECT k.member_hash=sha256('PrimeLendRow/member/v1'::bytea || k.member_reference)
        AND k.id_number_enc IS NULL AND k.first_name_enc IS NULL AND k.last_name_enc IS NULL
        AND k.middle_name_enc IS NULL AND k.dob_enc IS NULL AND k.id_image_path IS NULL
        AND k.selfie_image_path IS NULL AND k.face_match_score IS NULL AND j.envelope IS NULL
        FROM kyc_submissions k JOIN identity_registry_jobs j USING(member_hash) WHERE k.user_id=$1",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(private);
    let mut tx = pool.begin().await.unwrap();
    assert!(
        registry::current_at(&mut tx, user, &policy.contract, expires - 1)
            .await
            .unwrap()
    );
    assert!(
        !registry::current_at(&mut tx, user, &policy.contract, expires)
            .await
            .unwrap()
    );
    assert!(
        !registry::current_at(&mut tx, user, "other registry", expires - 1)
            .await
            .unwrap()
    );
    assert_eq!(require_verified_user(&pool, &h).await.unwrap(), user);
}

// A new member's registration as /submit stores it, decided at `at`. Each test
// uses its own registry, so other tests' jobs stay out of its queue.
async fn queued(pool: &PgPool, registry: &str, name: &str, at: i64) -> (Uuid, HeaderMap, Uuid) {
    let (user, h) = account(pool).await;
    let id = Uuid::new_v4();
    let key = SigningKey::from_bytes(&rand::random());
    let wallet = stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes());
    let proof = registry::Proof {
        doc_type: "passport".into(),
        doc_hash: name.into(),
        document_index: registry::document_index("passport", name).unwrap(),
        subject_hash: name.into(),
        wallet_nonce: Uuid::new_v4(),
        expires_at: at + 300,
        policy_until: at + 86400,
        registry_contract: registry.into(),
        verifier: "signed".into(),
        face_threshold: 0.5,
    };
    let mut tx = pool.begin().await.unwrap();
    registry::enqueue(&mut tx, user, id, &format!("{wallet}"), proof, at)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (user, h, id)
}

async fn job_state(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM identity_registry_jobs WHERE attempt_id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn a_late_signature_still_gives_the_signer_its_full_time() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    // The end of the verification still limits it.
    for (seed, name, valid_for, window) in [(61, "late-a", 86400, 300), (62, "late-b", 120, 120)] {
        let (user, h) = account(&pool).await;
        let id = attempt(&pool, user, &h).await;
        let proof = verified_with(&pool, id, name, name, seed, 10).await;
        let end = Utc::now().timestamp() + valid_for;
        sqlx::query("UPDATE kyc_attempts SET policy_until=$2 WHERE id=$1")
            .bind(id)
            .bind(end)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(finish(&pool, &h, &proof).await, StatusCode::ACCEPTED);
        let (from, until, expires): (i64, i64, i64) = sqlx::query_as(
            "SELECT verified_at,valid_until,expires_at FROM identity_registry_jobs WHERE attempt_id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(expires, end);
        assert_eq!(until, (from + 300).min(end));
        // Submitting took a moment, so allow for it.
        assert!((window - 5..=window).contains(&(until - from)), "{until} {from}");
    }
}

#[tokio::test]
#[ignore = "needs isolated PostgreSQL, Node and the locked Stellar SDK"]
async fn an_unresolved_registration_does_not_hold_up_other_members() {
    use registry::{Work, simulated_step, unresolved_step};
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let pinned = format!("{}", stellar_strkey::Contract([26; 32]));
    let now = Utc::now().timestamp();
    // Signed 20 minutes ago, and no node can tell what became of it.
    let (stuck, _, old) = queued(&pool, &pinned, "queue-old", now - 1200).await;
    prepared(&pool, old, &"e1".repeat(32)).await;
    let register = async |name: &str| {
        let (user, _, id) = queued(&pool, &pinned, name, Utc::now().timestamp()).await;
        for state in ["prepared", "confirmed"] {
            simulated_step(&pool, &pinned).await.unwrap();
            assert_eq!(job_state(&pool, id).await, state);
        }
        assert_eq!(identity(&pool, user).await.1, 1);
    };
    register("queue-next").await;

    // It is looked up once, after the others. Then the run ends.
    assert_eq!(unresolved_step(&pool, &pinned).await.unwrap(), Work::Advanced);
    assert_eq!(unresolved_step(&pool, &pinned).await.unwrap(), Work::Idle);
    register("queue-later").await;

    // It is never cleared, and the member can't register twice.
    let kept: bool = sqlx::query_scalar(
        "SELECT state='prepared' AND envelope='simulation' FROM identity_registry_jobs WHERE attempt_id=$1",
    )
    .bind(old)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(kept);
    assert!(identity(&pool, stuck).await.3);

    // A transaction that can still land keeps the queue to itself. All of them
    // share one signing account, so the next one must wait for the outcome.
    let now = Utc::now().timestamp();
    let (_, _, live) = queued(&pool, &pinned, "queue-live", now).await;
    prepared(&pool, live, &"e2".repeat(32)).await;
    let (_, _, waiting) = queued(&pool, &pinned, "queue-waiting", now).await;
    assert_eq!(unresolved_step(&pool, &pinned).await.unwrap(), Work::Advanced);
    assert_eq!(unresolved_step(&pool, &pinned).await.unwrap(), Work::Leased);
    assert_eq!(job_state(&pool, live).await, "prepared");
    assert_eq!(job_state(&pool, waiting).await, "queued");
}

#[tokio::test]
#[ignore = "needs isolated PostgreSQL, Node and the locked Stellar SDK"]
async fn registrations_left_behind_are_restarted_or_closed() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let pinned = format!("{}", stellar_strkey::Contract([27; 32]));
    let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
        .await
        .unwrap();
    listener.listen("plr_identity_ready").await.unwrap();
    let launches = std::cell::Cell::new(0);
    let check = async || {
        registry::resume(&pool, &pinned, async {
            launches.set(launches.get() + 1);
            Ok(())
        })
        .await
        .unwrap();
        launches.get()
    };
    let idle_since = async |id: Uuid, at: i64| {
        sqlx::query("UPDATE identity_registry_jobs SET retry_at=$2 WHERE attempt_id=$1")
            .bind(id)
            .bind(at)
            .execute(&pool)
            .await
            .unwrap();
    };
    let now = Utc::now().timestamp();

    // The signer /submit just started, or one still at work, is left alone.
    let (_, _, fresh) = queued(&pool, &pinned, "left-fresh", now).await;
    let (_, _, leased) = queued(&pool, &pinned, "left-leased", now - 100).await;
    idle_since(leased, now + 30).await;
    assert_eq!(check().await, 0);

    // Its launch never arrived. Start the signer once, while it can still sign.
    let (_, _, missed) = queued(&pool, &pinned, "left-missed", now - 60).await;
    assert_eq!(check().await, 1);
    tokio::time::timeout(std::time::Duration::from_secs(2), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(check().await, 1);
    idle_since(leased, 0).await;
    sqlx::query("UPDATE identity_registry_jobs SET state='failed' WHERE attempt_id=$1")
        .bind(leased)
        .execute(&pool)
        .await
        .unwrap();
    registry::simulated_step(&pool, &pinned).await.unwrap();
    assert_eq!(job_state(&pool, missed).await, "prepared");
    registry::simulated_step(&pool, &pinned).await.unwrap();
    assert_eq!(job_state(&pool, missed).await, "confirmed");

    // Nobody signed this one in time. The member can verify again right away.
    let (user, h, unsigned) = queued(&pool, &pinned, "left-unsigned", now - 301).await;
    let scan = async || {
        let left = true;
        begin(&pool, user, &binding(&h).unwrap(), left, Utc::now().timestamp()).await
    };
    let shown = async || {
        let status = super::status::status(axum::Extension(pool.clone()), h.clone()).await;
        let json = serde_json::to_value(status.unwrap().0).unwrap();
        (json["registry"]["pending"] == true, json["registry"]["last_failed"] == true)
    };
    assert_eq!(shown().await, (true, false));
    assert_eq!(scan().await.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(check().await, 1);
    assert_eq!(job_state(&pool, unsigned).await, "failed");
    assert_eq!(shown().await, (false, true));
    assert!(scan().await.is_ok());

    // A signed one is never closed here. It is looked up again, less often the
    // older it gets: two hours after its window, once an hour.
    let (_, _, signed) = queued(&pool, &pinned, "left-signed", now - 7500).await;
    prepared(&pool, signed, &"e3".repeat(32)).await;
    idle_since(signed, now - 1800).await;
    assert_eq!(check().await, 1);
    idle_since(signed, now - 3700).await;
    let refused = registry::resume(&pool, &pinned, async { Err(super::shared::UNAVAILABLE) });
    assert!(refused.await.is_err());
    idle_since(signed, now - 3700).await;
    assert_eq!(check().await, 2);
    assert_eq!(job_state(&pool, signed).await, "prepared");
    assert_eq!(job_state(&pool, fresh).await, "queued");
}

// Totals across every account, so a refusal that wrote anything anywhere shows
// up: identities, confirmed identities, registry jobs, submissions, wallets.
type Counts = (i64, i64, i64, i64, i64);
type Identity = (Vec<u8>, i64, Option<i64>, bool);

async fn counts(pool: &PgPool) -> Counts {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM credit_identities),
                (SELECT count(*) FROM credit_identities WHERE revision>0),
                (SELECT count(*) FROM identity_registry_jobs),
                (SELECT count(*) FROM kyc_submissions),
                (SELECT count(*) FROM wallets WHERE status IN ('registering','active'))",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn identity(pool: &PgPool, user: Uuid) -> Identity {
    sqlx::query_as(
        "SELECT member_hash,revision,expires_at,pending FROM credit_identities WHERE user_id=$1",
    )
    .bind(user)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn delta(before: Counts, after: Counts) -> String {
    format!(
        "identities {:+} | confirmed {:+} | jobs {:+} | submissions {:+} | wallets {:+}",
        after.0 - before.0,
        after.1 - before.1,
        after.2 - before.2,
        after.3 - before.3,
        after.4 - before.4
    )
}

// A refusal changes no total and leaves the first member exactly as it was.
async fn refused(
    pool: &PgPool,
    first: (Uuid, &Identity),
    case: &str,
    code: StatusCode,
    before: Counts,
) {
    let after = counts(pool).await;
    let unchanged = identity(pool, first.0).await == *first.1;
    println!(
        "refusal | {case} | {} | {} | first member unchanged {unchanged}",
        code.as_u16(),
        delta(before, after)
    );
    assert_eq!(after, before, "{case}");
    assert!(unchanged, "{case}");
}

pub(crate) async fn confirmed(pool: &PgPool, id: Uuid, ledger: u32) {
    let hash = format!("{:064x}", 9000 + ledger);
    let job = prepared(pool, id, &hash).await;
    registry::confirm(pool, &job, &policy().contract, &hash, ledger)
        .await
        .unwrap();
}

pub(crate) async fn enroll(
    pool: &PgPool,
    doc: &str,
    person: &str,
    seed: u8,
    ledger: u32,
) -> (Uuid, HeaderMap, serde_json::Value) {
    let (user, h) = account(pool).await;
    let id = attempt(pool, user, &h).await;
    let proof = verified(pool, id, doc, person, seed).await;
    assert_eq!(finish(pool, &h, &proof).await, StatusCode::ACCEPTED);
    confirmed(pool, id, ledger).await;
    (user, h, proof)
}

// A fresh check by the same member, with a policy ending after the first one.
pub(crate) async fn renewal(
    pool: &PgPool,
    user: Uuid,
    h: &HeaderMap,
    doc: &str,
    person: &str,
    seed: u8,
) -> (Uuid, serde_json::Value) {
    let id = attempt(pool, user, h).await;
    let proof = verified(pool, id, doc, person, seed).await;
    sqlx::query("UPDATE kyc_attempts SET policy_until=$2 WHERE id=$1")
        .bind(id)
        .bind(Utc::now().timestamp() + 90000)
        .execute(pool)
        .await
        .unwrap();
    (id, proof)
}

// Fictional history: a closed and an active loan, three schedule rows, two
// payments, a score and two score changes. Returns the closed and active loans.
pub(crate) async fn seed_history(pool: &PgPool, user: Uuid) -> (Uuid, Uuid) {
    let now = Utc::now().timestamp();
    let day = 86400;
    let rules: i64 = sqlx::query_scalar("SELECT id FROM policy_versions WHERE active")
        .fetch_one(pool)
        .await
        .unwrap();
    let loan = async |principal: i64, status: &str, outstanding: i64, from: i64, to: Option<i64>| {
        sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,
                status,principal_outstanding,disbursed_at,closed_at)
             VALUES($1,'deposit_backed',$2,200,3,$3,$4,$5,$6,$7) RETURNING id",
        )
        .bind(user)
        .bind(principal)
        .bind(rules)
        .bind(status)
        .bind(outstanding)
        .bind(from)
        .bind(to)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    let closed = loan(60000, "closed", 0, now - 200 * day, Some(now - 100 * day)).await;
    let active = loan(90000, "active", 60000, now - 40 * day, None).await;
    sqlx::query(
        "INSERT INTO loan_schedule(loan_id,installment,due_at,principal_due,interest_due,
            principal_paid,interest_paid,status)
         VALUES($1,1,$2,30000,1800,30000,1800,'paid'),($1,2,$3,30000,1200,0,0,'scheduled'),
               ($1,3,$4,30000,600,0,0,'scheduled')",
    )
    .bind(active)
    .bind(now - 10 * day)
    .bind(now + 20 * day)
    .bind(now + 50 * day)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO loan_payments(loan_id,user_id,amount_received,interest_paid,principal_paid,rail_ref,paid_at)
         VALUES($1,$3,61200,1200,60000,$4,$5),($2,$3,31800,1800,30000,$6,$7)",
    )
    .bind(closed)
    .bind(active)
    .bind(user)
    .bind(format!("sim:{closed}"))
    .bind(now - 100 * day)
    .bind(format!("sim:{active}"))
    .bind(now - 10 * day)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO credit_scores(user_id,score) VALUES($1,60)
         ON CONFLICT(user_id) DO UPDATE SET score=60",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO credit_score_log(user_id,old_score,new_score,reason,loan_id,created_at)
         VALUES($1,50,55,'Synthetic closed loan',$2,$3),($1,55,60,'Synthetic on-time payment',$4,$5)",
    )
    .bind(user)
    .bind(closed)
    .bind(now - 100 * day)
    .bind(active)
    .bind(now - 10 * day)
    .execute(pool)
    .await
    .unwrap();
    (closed, active)
}

// Exact copy of every loan, schedule, payment and score row for this member.
pub(crate) async fn history(pool: &PgPool, user: Uuid) -> serde_json::Value {
    let text: String = sqlx::query_scalar(
        "SELECT json_build_object(
            'loans',(SELECT coalesce(json_agg(l ORDER BY l.created_at,l.id),'[]') FROM loans l
                     WHERE l.borrower_id=$1),
            'schedule',(SELECT coalesce(json_agg(s ORDER BY s.loan_id,s.installment),'[]')
                        FROM loan_schedule s JOIN loans l ON l.id=s.loan_id WHERE l.borrower_id=$1),
            'payments',(SELECT coalesce(json_agg(p ORDER BY p.id),'[]') FROM loan_payments p
                        WHERE p.user_id=$1),
            'score',(SELECT row_to_json(c) FROM credit_scores c WHERE c.user_id=$1),
            'score_log',(SELECT coalesce(json_agg(g ORDER BY g.id),'[]') FROM credit_score_log g
                         WHERE g.user_id=$1))::text",
    )
    .bind(user)
    .fetch_one(pool)
    .await
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn refusals_leave_identity_and_job_counts_unchanged() {
    use crate::infra::crypto;
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let doc = crypto::blind_index("DUP-0001").unwrap();
    let person = crypto::kyc_index(b"PrimeLendRow/person/v1\0dup-member-a").unwrap();
    let (a, ah, submitted) = enroll(&pool, &doc, &person, 31, 70).await;
    let original = identity(&pool, a).await;
    assert_eq!(original.1, 1);
    let first = (a, &original);

    // A second account presents the registered document or person at submission.
    let (b, bh) = account(&pool).await;
    for (case, document, subject) in [
        ("registered document, second account", doc.as_str(), "other-person-b"),
        ("registered person, different document", "other-document-b", person.as_str()),
    ] {
        let id = attempt(&pool, b, &bh).await;
        let proof = verified(&pool, id, document, subject, 32).await;
        let before = counts(&pool).await;
        let code = finish(&pool, &bh, &proof).await;
        assert_eq!(code, StatusCode::CONFLICT);
        refused(&pool, first, case, code, before).await;
    }

    // The same duplicates at the trusted decision: no signature is requested.
    for (case, number, subject) in [
        ("registered document, before signing", "DUP 0001", "dup-member-b"),
        ("registered person, before signing", "OTHER-0002", "dup-member-a"),
    ] {
        let id = attempt(&pool, b, &bh).await;
        let session = binding(&bh).unwrap();
        publish(&pool, id, &session, "final", true).await.unwrap();
        claim(&pool, id, b, &session, "final").await.unwrap();
        let before = counts(&pool).await;
        let decision = Outcome::Authenticated {
            subject: subject.into(),
        };
        let response = issue_wallet_challenge(
            &pool,
            id,
            number,
            "passport",
            decision,
            Some((&policy(), i64::MAX)),
        )
        .await;
        let Err((code, _)) = response else {
            panic!("{case}: a wallet signature was requested");
        };
        let unsigned: bool =
            sqlx::query_scalar("SELECT wallet_nonce IS NULL FROM kyc_attempts WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(unsigned, "{case}");
        refused(&pool, first, case, code, before).await;
    }

    // Failed checks and closed sessions, from a third account.
    let (c, ch) = account(&pool).await;
    let alternate = session(&pool, c).await;
    for (case, change) in [
        // The engine refused the evidence, so the attempt never became 'verified'.
        ("verification did not pass", "UPDATE kyc_attempts SET state='checking' WHERE id=$1"),
        ("expired attempt", "UPDATE kyc_attempts SET expires_at=0 WHERE id=$1"),
    ] {
        let id = attempt(&pool, c, &ch).await;
        let proof = verified(&pool, id, "document-c", "person-c", 33).await;
        sqlx::query(change).bind(id).execute(&pool).await.unwrap();
        let before = counts(&pool).await;
        let code = finish(&pool, &ch, &proof).await;
        assert_eq!(code, StatusCode::CONFLICT);
        refused(&pool, first, case, code, before).await;
    }
    let id = attempt(&pool, c, &ch).await;
    let live = verified(&pool, id, "document-c", "person-c", 33).await;
    for (case, headers) in [
        ("another session of the same account", &alternate),
        ("another account", &bh),
    ] {
        let before = counts(&pool).await;
        let code = finish(&pool, headers, &live).await;
        assert_eq!(code, StatusCode::CONFLICT);
        refused(&pool, first, case, code, before).await;
    }

    let before = counts(&pool).await;
    let code = finish(&pool, &ah, &submitted).await;
    assert_eq!(code, StatusCode::CONFLICT);
    refused(&pool, first, "repeat of a successful submission", code, before).await;

    // Control: the original member renews with the same document and wallet.
    let (id, proof) = renewal(&pool, a, &ah, &doc, &person, 31).await;
    let before = counts(&pool).await;
    assert_eq!(finish(&pool, &ah, &proof).await, StatusCode::ACCEPTED);
    assert_eq!(
        counts(&pool).await,
        (before.0, before.1, before.2 + 1, before.3, before.4)
    );
    assert_eq!(
        identity(&pool, a).await,
        (original.0.clone(), 1, original.2, true)
    );
    confirmed(&pool, id, 71).await;
    let renewed = identity(&pool, a).await;
    assert_eq!((&renewed.0, renewed.1, renewed.3), (&original.0, 2, false));
    assert!(renewed.2 > original.2);
    println!(
        "renewal | same member, document and wallet | 202 | {} | revision 1 -> 2, same member hash, later expiry",
        delta(before, counts(&pool).await)
    );
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn expiry_and_failed_renewal_keep_credit_history() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (a, ah, _) = enroll(&pool, "history-doc", "history-person", 34, 80).await;
    let first = identity(&pool, a).await;
    let (closed_loan, active_loan) = seed_history(&pool, a).await;
    let before = history(&pool, a).await;
    let contract = policy().contract;
    let eligible = async |at: i64| {
        let mut tx = pool.begin().await.unwrap();
        registry::current_at(&mut tx, a, &contract, at)
            .await
            .unwrap()
    };
    let expiry = first.2.unwrap();
    assert!(eligible(expiry - 1).await);
    assert!(!eligible(expiry).await);
    println!("expiry | controlled clock | one second before: eligible | exact second: not eligible");

    // Two failed renewals while the verification is still valid.
    let id = attempt(&pool, a, &ah).await;
    let proof = verified(&pool, id, "history-doc", "history-person", 34).await;
    sqlx::query("UPDATE kyc_attempts SET state='checking' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(finish(&pool, &ah, &proof).await, StatusCode::CONFLICT);
    assert_eq!(identity(&pool, a).await, first);
    let (id, proof) = renewal(&pool, a, &ah, "history-doc", "history-person", 34).await;
    assert_eq!(finish(&pool, &ah, &proof).await, StatusCode::ACCEPTED);
    prepared(&pool, id, &format!("{:064x}", 9081)).await;
    sqlx::query("UPDATE identity_registry_jobs SET state='failed',envelope=NULL WHERE attempt_id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(identity(&pool, a).await, first);
    assert!(eligible(Utc::now().timestamp()).await);
    println!(
        "failed renewal while valid | refused check, then failed registry job | revision 1 kept | expiry kept | still eligible"
    );

    // Move the confirmed dates into the past. The verification is now expired.
    let now = Utc::now().timestamp();
    sqlx::query(
        "UPDATE identity_registry_jobs SET verified_at=$2-1000,valid_until=$2-900,expires_at=$2-10
         WHERE member_hash=$1 AND state='confirmed'",
    )
    .bind(&first.0)
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();
    assert!(!eligible(now).await);
    assert_eq!(require_verified_user(&pool, &ah).await.unwrap(), a);
    let ext = axum::Extension(pool.clone());
    let empty = serde_json::json!({});
    let loans = crate::api::lending::loans_list(
        ext.clone(),
        ah.clone(),
        axum::extract::Query(serde_json::from_value(serde_json::json!({"recent":false})).unwrap()),
    )
    .await
    .unwrap();
    assert!(serde_json::to_string(&loans.0).unwrap().contains(&active_loan.to_string()));
    let input = || serde_json::from_value(empty.clone()).unwrap();
    let past = crate::api::lending::loans_history(ext.clone(), ah.clone(), axum::Json(input()))
        .await
        .unwrap();
    assert!(serde_json::to_string(&past.0).unwrap().contains(&closed_loan.to_string()));
    let input = || serde_json::from_value(empty.clone()).unwrap();
    let paid = crate::api::lending::payments_list(ext.clone(), ah.clone(), axum::Json(input()))
        .await
        .unwrap();
    assert_eq!(paid.0.items.len(), 2);
    let credit = crate::api::lending::credit_history(ext.clone(), ah.clone())
        .await
        .unwrap();
    assert!(serde_json::to_string(&credit.0).unwrap().contains(&active_loan.to_string()));
    let repayment =
        crate::api::lending::intents::reserve_repay(&pool, a, "stripe", active_loan).await;
    assert!(repayment.is_ok(), "{:?}", repayment.err());
    println!(
        "after expiry | not eligible for new loans | loans, loan history, payments, credit history: available | repayment checkout reserved"
    );

    // Renewal after expiry: fresh check, same member hash, one revision more.
    let (id, proof) = renewal(&pool, a, &ah, "history-doc", "history-person", 34).await;
    assert_eq!(finish(&pool, &ah, &proof).await, StatusCode::ACCEPTED);
    confirmed(&pool, id, 82).await;
    let renewed = identity(&pool, a).await;
    assert_eq!((&renewed.0, renewed.1, renewed.3), (&first.0, 2, false));
    assert!(renewed.2 > first.2);
    assert!(eligible(Utc::now().timestamp()).await);
    let after = history(&pool, a).await;
    assert_eq!(after, before);
    let rows = |key: &str| after[key].as_array().map_or(0, Vec::len);
    println!(
        "history | {}",
        serde_json::json!({
            "result": "PASS",
            "revision_before": first.1,
            "revision_after": renewed.1,
            "same_member_hash": true,
            "later_expiry": true,
            "loan_rows_preserved": rows("loans"),
            "schedule_rows_preserved": rows("schedule"),
            "payments_preserved": rows("payments"),
            "score_history_rows_preserved": rows("score_log"),
            "same_loan_and_credit_snapshot": true,
        })
    );
}
