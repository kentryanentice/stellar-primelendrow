//! Runs only under scripts/check_integration.sh, with an isolated PostgreSQL instance.
//! Each check prints one `wallet-check | <Checks.csv id> | ...` row for the evidence log.
//! Every address is derived from a fixed test seed; no real wallet is involved.
use super::{
    challenge, connect, disconnect,
    identity::confirmed_member,
    obligations::{Refusal, claim, link_reviewed_wallet, reserve_for_collateral},
    public::{PublicWallets, published},
    shared::{challenge_message, redeem_challenge_at},
};
use crate::api::{kyc::regression as kyc, users::shared::E};
use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

async fn pool() -> PgPool {
    PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn address(seed: u8) -> String {
    format!("{}", stellar_strkey::ed25519::PublicKey(key(seed).verifying_key().to_bytes()))
}

fn sign(seed: u8, message: &str) -> String {
    let digest = Sha256::digest(format!("Stellar Signed Message:\n{message}"));
    STANDARD.encode(key(seed).sign(&digest).to_bytes())
}

fn code(result: &Result<(), E>) -> u16 {
    match result {
        Ok(()) => 200,
        Err((status, _)) => status.as_u16(),
    }
}

/// Settings: a fresh challenge signed by the key behind `seed`, then connect.
async fn link(pool: &PgPool, h: &HeaderMap, seed: u8) -> Result<Uuid, StatusCode> {
    let Json(c) = challenge(Extension(pool.clone()), h.clone())
        .await
        .map_err(|e| e.0)?;
    let input = serde_json::from_value(json!({
        "nonce": c.nonce,
        "address": address(seed),
        "signature": sign(seed, &c.message),
    }))
    .unwrap();
    connect(Extension(pool.clone()), h.clone(), Json(input))
        .await
        .map(|Json(w)| w.id)
        .map_err(|e| e.0)
}

async fn unlink(pool: &PgPool, h: &HeaderMap, wallet: Uuid) -> StatusCode {
    let input = serde_json::from_value(json!({ "wallet_id": wallet })).unwrap();
    match disconnect(Extension(pool.clone()), h.clone(), Json(input)).await {
        Ok(_) => StatusCode::OK,
        Err(e) => e.0,
    }
}

/// Identities, confirmed identities, registry jobs, live wallet rows, wallet audit rows.
type Totals = (i64, i64, i64, i64, i64);

async fn totals(pool: &PgPool) -> Totals {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM credit_identities),
                (SELECT count(*) FROM credit_identities WHERE revision>0),
                (SELECT count(*) FROM identity_registry_jobs),
                (SELECT count(*) FROM wallets WHERE status IN ('registering','active')),
                (SELECT count(*) FROM wallet_audit_log)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn wallets_of(pool: &PgPool, user: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("SELECT address,status FROM wallets WHERE user_id=$1 ORDER BY created_at,address")
        .bind(user)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn wallet_id(pool: &PgPool, user: Uuid, seed: u8) -> Uuid {
    sqlx::query_scalar("SELECT id FROM wallets WHERE user_id=$1 AND address=$2")
        .bind(user)
        .bind(address(seed))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn holds(pool: &PgPool, user: Uuid, seed: u8) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM wallets WHERE user_id=$1 AND address=$2")
        .bind(user)
        .bind(address(seed))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn audits(pool: &PgPool, wallet: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM wallet_audit_log WHERE wallet_id=$1 ORDER BY id")
        .bind(wallet)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn member_hash(pool: &PgPool, user: Uuid) -> Vec<u8> {
    sqlx::query_scalar("SELECT member_hash FROM credit_identities WHERE user_id=$1")
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn publish(pool: &PgPool, user: Uuid, address: &str) {
    sqlx::query(
        "UPDATE wallets SET public_since=$3, disclosure_version=1 WHERE user_id=$1 AND address=$2",
    )
    .bind(user)
    .bind(address)
    .bind(Utc::now().timestamp())
    .execute(pool)
    .await
    .unwrap();
}

struct Case {
    check: &'static str,
    name: &'static str,
    loan: &'static str,
    xlm: &'static str,
    outstanding: i64,
    action: Option<(&'static str, &'static str)>,
    blocked: bool,
}

/// One row per line of the reassignment table in Interfaces.md §4.
const CASES: [Case; 10] = [
    Case { check: "W10-01", name: "active debt", loan: "active", xlm: "locked", outstanding: 60000, action: None, blocked: true },
    Case { check: "W10-02", name: "partially repaid", loan: "active", xlm: "locked", outstanding: 30000, action: None, blocked: true },
    Case { check: "W10-02", name: "defaulted after seizure", loan: "defaulted", xlm: "seized", outstanding: 30000, action: Some(("seize", "done")), blocked: true },
    Case { check: "W10-02", name: "reconciling", loan: "reconciling", xlm: "seized", outstanding: 30000, action: Some(("seize", "done")), blocked: true },
    Case { check: "W10-03", name: "settled, release queued", loan: "closed", xlm: "locked", outstanding: 0, action: Some(("release", "queued")), blocked: true },
    Case { check: "W10-03", name: "reconciled, seizure queued", loan: "reconciled", xlm: "locked", outstanding: 0, action: Some(("seize", "queued")), blocked: true },
    Case { check: "W10-03", name: "pending application", loan: "pending", xlm: "pending", outstanding: 60000, action: None, blocked: true },
    Case { check: "W10-04", name: "cancelled without a lock", loan: "cancelled", xlm: "cancelled", outstanding: 60000, action: None, blocked: false },
    Case { check: "W10-04", name: "cancelled, late lock not yet returned", loan: "cancelled", xlm: "locked", outstanding: 60000, action: Some(("release", "queued")), blocked: true },
    Case { check: "W10-05", name: "settled and released", loan: "closed", xlm: "released", outstanding: 0, action: Some(("release", "done")), blocked: false },
];

/// A loan backed by XLM locked from `address`, in the case's loan and vault states.
async fn position(pool: &PgPool, borrower: Uuid, address: &str, case: &Case) -> Uuid {
    let rules: i64 = sqlx::query_scalar("SELECT id FROM policy_versions WHERE active")
        .fetch_one(pool)
        .await
        .unwrap();
    let loan: Uuid = sqlx::query_scalar(
        "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,
            status,principal_outstanding)
         VALUES($1,'xlm_collateral',60000,200,3,$2,$3,$4) RETURNING id",
    )
    .bind(borrower)
    .bind(rules)
    .bind(case.loan)
    .bind(case.outstanding)
    .fetch_one(pool)
    .await
    .unwrap();
    let locked = if case.xlm == "pending" || case.xlm == "cancelled" { 0 } else { 1_000_000_000i64 };
    let collateral: Uuid = sqlx::query_scalar(
        "INSERT INTO xlm_collateral(loan_id,user_id,wallet_address,required_stroops,locked_stroops,
            status,principal_centavos)
         VALUES($1,$2,$3,1000000000,$4,$5,60000) RETURNING id",
    )
    .bind(loan)
    .bind(borrower)
    .bind(address)
    .bind(locked)
    .bind(case.xlm)
    .fetch_one(pool)
    .await
    .unwrap();
    if let Some((kind, state)) = case.action {
        sqlx::query("INSERT INTO collateral_actions(collateral_id,action,status) VALUES($1,$2,$3)")
            .bind(collateral)
            .bind(kind)
            .bind(state)
            .execute(pool)
            .await
            .unwrap();
    }
    loan
}

/// The loan, its XLM position and every vault action, exactly as stored.
async fn snapshot(pool: &PgPool, loan: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT json_build_object(
            'loan',(SELECT row_to_json(l) FROM loans l WHERE l.id=$1),
            'collateral',(SELECT row_to_json(c) FROM xlm_collateral c WHERE c.loan_id=$1),
            'actions',(SELECT coalesce(json_agg(a ORDER BY a.id),'[]') FROM collateral_actions a
                        JOIN xlm_collateral c ON c.id=a.collateral_id WHERE c.loan_id=$1))::text",
    )
    .bind(loan)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The shared rule's decision, read in a transaction that is rolled back.
async fn decision(pool: &PgPool, claimer: Uuid, seed: u8) -> Option<Refusal> {
    let mut tx = pool.begin().await.unwrap();
    let refusal = claim(&mut tx, claimer, &address(seed)).await.unwrap();
    tx.rollback().await.unwrap();
    refusal
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn proofs_expire_on_the_second_and_repeats_are_not_transitions() {
    let pool = pool().await;
    let (user, h, _) = kyc::enroll(&pool, "wallet-doc-150", "wallet-person-150", 150, 400).await;

    // A challenge is valid while now < expires_at, and only once.
    let expires = Utc::now().timestamp() + 60;
    let pubkey = key(151).verifying_key().to_bytes();
    let issue = async || {
        let nonce = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO wallet_challenges(nonce,user_id,expires_at) VALUES($1,$2,$3)")
            .bind(&nonce)
            .bind(user)
            .bind(expires)
            .execute(&pool)
            .await
            .unwrap();
        let signature = sign(151, &challenge_message(&nonce, expires));
        (nonce, signature)
    };
    let (nonce, signature) = issue().await;
    let at_expiry = redeem_challenge_at(&pool, user, &nonce, &pubkey, &signature, expires).await;
    let (nonce, signature) = issue().await;
    let earlier = redeem_challenge_at(&pool, user, &nonce, &pubkey, &signature, expires - 1).await;
    let replay = redeem_challenge_at(&pool, user, &nonce, &pubkey, &signature, expires - 1).await;
    println!(
        "wallet-check | W6-03 | proof at expires_at {} | one second earlier {} | replay {}",
        code(&at_expiry),
        code(&earlier),
        code(&replay)
    );
    assert!(at_expiry.is_err());
    assert!(earlier.is_ok());
    assert!(replay.is_err());

    // Repeating an add is not another transition.
    let before = totals(&pool).await;
    let b = link(&pool, &h, 152).await.unwrap();
    let again = link(&pool, &h, 152).await.unwrap();
    let after = totals(&pool).await;
    println!(
        "wallet-check | W7-04 | repeated add | same row {} | live wallets {:+} | audit rows {:+}",
        b == again,
        after.3 - before.3,
        after.4 - before.4
    );
    assert_eq!(b, again);
    assert_eq!((after.3 - before.3, after.4 - before.4), (1, 1));

    // Each change commits with exactly one audit row; removing B leaves A.
    assert_eq!(unlink(&pool, &h, b).await, StatusCode::OK);
    let twice = unlink(&pool, &h, b).await;
    let back = link(&pool, &h, 152).await.unwrap();
    let trail = audits(&pool, b).await;
    let a = wallet_id(&pool, user, 150).await;
    let a_status: String = sqlx::query_scalar("SELECT status FROM wallets WHERE id=$1")
        .bind(a)
        .fetch_one(&pool)
        .await
        .unwrap();
    println!(
        "wallet-check | audit | add, remove, remove again ({}), re-add | trail {trail:?} | original row reused {} | A {a_status}",
        twice.as_u16(),
        back == b
    );
    assert_eq!(twice, StatusCode::NOT_FOUND);
    assert_eq!(trail, ["connected", "disconnected", "connected"]);
    assert_eq!(back, b);
    assert_eq!(a_status, "active");
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn identity_links_resolve_one_member_and_publish_only_consented_addresses() {
    let pool = pool().await;
    let registry = kyc::test_registry();

    // W5-01: reserved while pending, active once after confirmation.
    let (m, h) = kyc::account(&pool).await;
    let attempt = kyc::attempt(&pool, m, &h).await;
    let proof = kyc::verified(&pool, attempt, "wallet-doc-160", "wallet-person-160", 160).await;
    assert_eq!(kyc::finish(&pool, &h, &proof).await, StatusCode::ACCEPTED);
    let reserved = wallets_of(&pool, m).await;
    let pending_hash = member_hash(&pool, m).await;
    let unconfirmed = confirmed_member(&pool, m, &registry).await.unwrap();
    kyc::confirmed(&pool, attempt, 410).await;
    let active = wallets_of(&pool, m).await;
    let hash = confirmed_member(&pool, m, &registry).await.unwrap().unwrap();
    let a = wallet_id(&pool, m, 160).await;
    let trail = audits(&pool, a).await;
    println!(
        "wallet-check | W5-01 | first enrollment | pending {:?} | confirmed {:?} | audit {trail:?} | confirmed member before confirmation {} | hash retained {}",
        reserved.iter().map(|w| &w.1).collect::<Vec<_>>(),
        active.iter().map(|w| &w.1).collect::<Vec<_>>(),
        unconfirmed.is_some(),
        hash == pending_hash
    );
    assert_eq!(reserved, [(address(160), "registering".to_string())]);
    assert!(unconfirmed.is_none());
    assert_eq!(active, [(address(160), "active".to_string())]);
    assert_eq!(trail, ["connected"]);
    assert_eq!(hash, pending_hash);

    // W5-02: B joins the same member; repeating the add changes nothing.
    let revision = async || -> i64 {
        sqlx::query_scalar("SELECT revision FROM credit_identities WHERE user_id=$1")
            .bind(m)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let (before, first_revision) = (totals(&pool).await, revision().await);
    let b = link(&pool, &h, 161).await.unwrap();
    assert_eq!(link(&pool, &h, 161).await.unwrap(), b);
    let (after, last_revision) = (totals(&pool).await, revision().await);
    let (links, distinct): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT member_hash) FROM wallet_identity_links
          WHERE user_id=$1 AND status='active' AND contract_id=$2",
    )
    .bind(m)
    .bind(&registry)
    .fetch_one(&pool)
    .await
    .unwrap();
    let per_member: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT address) FROM wallet_identity_links
          WHERE member_hash=$1 AND status='active' AND contract_id=$2",
    )
    .bind(&hash)
    .bind(&registry)
    .fetch_one(&pool)
    .await
    .unwrap();
    println!(
        "wallet-check | W5-02 | add B and repeat | active links {links} | distinct hashes {distinct} | addresses per member hash {per_member} | identities {:+} | confirmed {:+} | jobs {:+} | revision {first_revision}->{last_revision} | wallet rows {:+}",
        after.0 - before.0,
        after.1 - before.1,
        after.2 - before.2,
        after.3 - before.3
    );
    assert_eq!((links, distinct, per_member), (2, 1, 2));
    assert_eq!((after.0, after.1, after.2), (before.0, before.1, before.2));
    assert_eq!(after.3 - before.3, 1);
    assert_eq!(first_revision, last_revision);

    // W5-03: A stays private (an older link with no choice), B consents,
    // C consented and was then unlinked, and another member's pending
    // reservation carries a choice. The signed opt-in itself arrives in PR2,
    // so the choices are written directly here.
    publish(&pool, m, &address(161)).await;
    let c = link(&pool, &h, 162).await.unwrap();
    publish(&pool, m, &address(162)).await;
    assert_eq!(unlink(&pool, &h, c).await, StatusCode::OK);
    let c_cleared: bool = sqlx::query_scalar("SELECT public_since IS NULL FROM wallets WHERE id=$1")
        .bind(c)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (p, ph) = kyc::account(&pool).await;
    let p_attempt = kyc::attempt(&pool, p, &ph).await;
    let p_proof = kyc::verified(&pool, p_attempt, "wallet-doc-163", "wallet-person-163", 163).await;
    assert_eq!(kyc::finish(&pool, &ph, &p_proof).await, StatusCode::ACCEPTED);
    publish(&pool, p, &address(163)).await;
    let p_hash = member_hash(&pool, p).await;

    let shown = published(&pool, &hash, &registry).await.unwrap();
    let pending = published(&pool, &p_hash, &registry).await.unwrap();
    let unknown = published(&pool, &[7u8; 32], &registry).await.unwrap();
    let elsewhere = format!("{}", stellar_strkey::Contract([24; 32]));
    let other_registry = published(&pool, &hash, &elsewhere).await.unwrap();
    let body = serde_json::to_value(PublicWallets {
        member_hash: hex::encode(&hash),
        addresses: shown.clone(),
    })
    .unwrap();
    println!(
        "wallet-check | W5-03 | public lookup | shown {} of 3 own links | disconnected link cleared {c_cleared} | pending member {} | unknown member {} | other registry {} | response {body}",
        shown.len(),
        pending.len(),
        unknown.len(),
        other_registry.len()
    );
    assert_eq!(shown, [address(161)]);
    assert!(c_cleared);
    assert!(pending.is_empty() && unknown.is_empty() && other_registry.is_empty());
    assert_eq!(body.as_object().unwrap().len(), 2);

    // A choice recorded at reservation shows only once the identity is confirmed.
    kyc::confirmed(&pool, p_attempt, 411).await;
    let confirmed = published(&pool, &p_hash, &registry).await.unwrap();
    println!(
        "wallet-check | W5-03 | choice recorded at reservation | shown after confirmation {}",
        confirmed.len()
    );
    assert_eq!(confirmed, [address(163)]);
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn reassignment_waits_for_every_obligation_on_the_address() {
    let pool = pool().await;
    let (claimant, ch, _) =
        kyc::enroll(&pool, "wallet-doc-171", "wallet-person-171", 171, 420).await;

    for (i, case) in CASES.iter().enumerate() {
        let n = u8::try_from(i).unwrap();
        let seed = 180 + n;
        let (owner, oh, _) = kyc::enroll(
            &pool,
            &format!("wallet-owner-doc-{i}"),
            &format!("wallet-owner-person-{i}"),
            seed,
            430 + u32::from(n),
        )
        .await;
        let a = wallet_id(&pool, owner, seed).await;
        link(&pool, &oh, 200 + n).await.unwrap();
        let loan = position(&pool, owner, &address(seed), case).await;
        let original = snapshot(&pool, loan).await;
        assert_eq!(unlink(&pool, &oh, a).await, StatusCode::OK);

        let reason = decision(&pool, claimant, seed).await;
        let settings = link(&pool, &ch, seed).await;
        let unchanged = snapshot(&pool, loan).await == original;
        println!(
            "wallet-check | {} | {} | loan {}, xlm {}, action {:?} | settings {} | rule {} | position unchanged {unchanged}",
            case.check,
            case.name,
            case.loan,
            case.xlm,
            case.action,
            settings.map_or_else(|c| c.as_u16(), |_| 200),
            reason.map_or("clear", Refusal::as_str)
        );
        assert!(unchanged, "{}", case.name);
        if case.blocked {
            assert_eq!(settings, Err(StatusCode::CONFLICT), "{}", case.name);
            assert_eq!(reason, Some(Refusal::Obligation), "{}", case.name);
            assert_eq!(holds(&pool, claimant, seed).await, 0, "{}", case.name);
        } else {
            let id = settings.unwrap();
            assert_eq!(reason, None, "{}", case.name);
            // The earlier position stays attributed to the original member and address.
            let (by, from): (Uuid, String) =
                sqlx::query_as("SELECT user_id,wallet_address FROM xlm_collateral WHERE loan_id=$1")
                    .bind(loan)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!((by, from), (owner, address(seed)), "{}", case.name);
            assert_eq!(unlink(&pool, &ch, id).await, StatusCode::OK);
        }

        if i == 0 {
            // W10-01 through the other entry points.
            let before = totals(&pool).await;
            let (newcomer, nh) = kyc::account(&pool).await;
            let attempt = kyc::attempt(&pool, newcomer, &nh).await;
            let proof =
                kyc::verified(&pool, attempt, "wallet-entry-doc", "wallet-entry-person", seed).await;
            let enrollment = kyc::finish(&pool, &nh, &proof).await;
            let after = totals(&pool).await;
            let state: String = sqlx::query_scalar("SELECT state FROM kyc_attempts WHERE id=$1")
                .bind(attempt)
                .fetch_one(&pool)
                .await
                .unwrap();
            let legacy = link_reviewed_wallet(&pool, claimant, &address(seed), Utc::now().timestamp())
                .await
                .unwrap();
            let replacement = link(&pool, &ch, seed).await;
            println!(
                "wallet-check | W10-01 | other entry points | enrollment {} (attempt still {state}, totals unchanged {}) | legacy approval {} | replacement {} | position unchanged {}",
                enrollment.as_u16(),
                after == before,
                legacy.map_or("linked", Refusal::as_str),
                replacement.map_or_else(|c| c.as_u16(), |_| 200),
                snapshot(&pool, loan).await == original
            );
            assert_eq!(enrollment, StatusCode::CONFLICT);
            assert_eq!(after, before);
            assert_eq!(state, "verified");
            assert_eq!(legacy, Some(Refusal::Obligation));
            assert_eq!(replacement, Err(StatusCode::CONFLICT));

            // W9-03: the original member re-proves A while the loan is open.
            let again = link(&pool, &oh, seed).await;
            println!(
                "wallet-check | W9-03 | owner reconnects A with the loan open | {} | original row reused {} | position unchanged {}",
                again.map_or_else(|c| c.as_u16(), |_| 200),
                again == Ok(a),
                snapshot(&pool, loan).await == original
            );
            assert_eq!(again, Ok(a));
            assert_eq!(snapshot(&pool, loan).await, original);
        }

        if case.name == "cancelled, late lock not yet returned" {
            // Once the return is confirmed, the address clears.
            sqlx::query(
                "UPDATE collateral_actions SET status='done',done_at=$2 WHERE collateral_id=
                   (SELECT id FROM xlm_collateral WHERE loan_id=$1)",
            )
            .bind(loan)
            .bind(Utc::now().timestamp())
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE xlm_collateral SET status='released' WHERE loan_id=$1")
                .bind(loan)
                .execute(&pool)
                .await
                .unwrap();
            let cleared = link(&pool, &ch, seed).await;
            println!(
                "wallet-check | W10-04 | late lock after the return is confirmed | settings {}",
                cleared.map_or_else(|c| c.as_u16(), |_| 200)
            );
            assert_eq!(unlink(&pool, &ch, cleared.unwrap()).await, StatusCode::OK);
        }
    }
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn concurrent_claims_leave_one_owner_and_keep_reservations_in_place() {
    let pool = pool().await;
    let (m1, h1, _) = kyc::enroll(&pool, "wallet-doc-172", "wallet-person-172", 172, 450).await;
    let (_, h2, _) = kyc::enroll(&pool, "wallet-doc-173", "wallet-person-173", 173, 451).await;

    // Two members race to link the same unused address, five times.
    let mut outcomes = Vec::new();
    for seed in 220..225u8 {
        let (one, two) = tokio::join!(link(&pool, &h1, seed), link(&pool, &h2, seed));
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM wallets WHERE address=$1 AND status IN ('registering','active')",
        )
        .bind(address(seed))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(live, 1);
        let (winner, loser, h) = match (one, two) {
            (Ok(id), Err(code)) => (id, code, &h1),
            (Err(code), Ok(id)) => (id, code, &h2),
            other => panic!("expected one winner, got {other:?}"),
        };
        assert_eq!(loser, StatusCode::CONFLICT);
        outcomes.push(format!("1 live/{}", loser.as_u16()));
        assert_eq!(unlink(&pool, h, winner).await, StatusCode::OK);
    }
    println!(
        "wallet-check | W10-06 | two members race for one address x5 | {}",
        outcomes.join(", ")
    );

    // An unlink racing an XLM reservation waits for it, and the reservation
    // then blocks the other member.
    let w = link(&pool, &h1, 230).await.unwrap();
    let (locked, ready) = tokio::sync::oneshot::channel();
    let reserving = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
                .bind(m1)
                .execute(&mut *tx)
                .await
                .unwrap();
            let from = reserve_for_collateral(&mut tx, m1, w).await.unwrap().unwrap();
            let rules: i64 = sqlx::query_scalar("SELECT id FROM policy_versions WHERE active")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            let loan: Uuid = sqlx::query_scalar(
                "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,
                    status,principal_outstanding)
                 VALUES($1,'xlm_collateral',60000,200,3,$2,'pending',60000) RETURNING id",
            )
            .bind(m1)
            .bind(rules)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO xlm_collateral(loan_id,user_id,wallet_address,required_stroops,status,
                    principal_centavos)
                 VALUES($1,$2,$3,1000000000,'pending',60000)",
            )
            .bind(loan)
            .bind(m1)
            .bind(&from)
            .execute(&mut *tx)
            .await
            .unwrap();
            locked.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            tx.commit().await.unwrap();
            loan
        }
    });
    ready.await.unwrap();
    let started = Instant::now();
    let unlinked = unlink(&pool, &h1, w).await;
    let waited = started.elapsed();
    let claimed = link(&pool, &h2, 230).await;
    let loan = reserving.await.unwrap();
    let (by, from): (Uuid, String) =
        sqlx::query_as("SELECT user_id,wallet_address FROM xlm_collateral WHERE loan_id=$1")
            .bind(loan)
            .fetch_one(&pool)
            .await
            .unwrap();
    println!(
        "wallet-check | W10-06 | unlink raced with an XLM reservation | unlink {} after waiting {} ms | other member {} | position kept member and address {}",
        unlinked.as_u16(),
        waited.as_millis(),
        claimed.map_or_else(|c| c.as_u16(), |_| 200),
        by == m1 && from == address(230)
    );
    assert_eq!(unlinked, StatusCode::OK);
    assert!(waited >= Duration::from_millis(200));
    assert_eq!(claimed, Err(StatusCode::CONFLICT));
    assert_eq!((by, from), (m1, address(230)));
}
