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

pub(super) async fn account(pool: &PgPool) -> (Uuid, HeaderMap) {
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

pub(super) async fn session(pool: &PgPool, user: Uuid) -> HeaderMap {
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
async fn verified(pool: &PgPool, id: Uuid, doc: &str, person: &str, seed: u8) -> serde_json::Value {
    let nonce = Uuid::new_v4();
    let expires = Utc::now().timestamp() + 300;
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
