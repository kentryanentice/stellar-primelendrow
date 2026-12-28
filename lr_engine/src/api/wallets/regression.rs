//! Runs only under scripts/check_integration.sh, with an isolated PostgreSQL instance.
//! Each check prints one `wallet-check | <Checks.csv id> | ...` row for the evidence log.
//! Every address is derived from a fixed test seed; no real wallet is involved.
use super::{
    challenge, connect, disconnect,
    identity::confirmed_member,
    list,
    obligations::{Refusal, claim, reserve_for_collateral},
    proof::{Action, Context, issue, redeem_at, session_binding},
    public::{self, PublicWallets, lookup},
};
use crate::api::{kyc::regression as kyc, lending, users::shared::E};
use axum::{
    Extension, Json,
    extract::Path,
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

fn code<T>(result: &Result<T, E>) -> u16 {
    match result {
        Ok(_) => 200,
        Err((status, _)) => status.as_u16(),
    }
}

/// A fresh challenge for `request`, signed by the key behind `seed`.
async fn signed(
    pool: &PgPool,
    h: &HeaderMap,
    request: serde_json::Value,
    seed: u8,
) -> Result<(String, String), StatusCode> {
    let input = serde_json::from_value(request).unwrap();
    let Json(c) = challenge(Extension(pool.clone()), h.clone(), Json(input))
        .await
        .map_err(|e| e.0)?;
    Ok((c.nonce, sign(seed, &c.message)))
}

async fn connect_with(
    pool: &PgPool,
    h: &HeaderMap,
    address: &str,
    (nonce, signature): (String, String),
) -> Result<Uuid, StatusCode> {
    let input = serde_json::from_value(json!({
        "nonce": nonce,
        "address": address,
        "signature": signature,
    }))
    .unwrap();
    connect(Extension(pool.clone()), h.clone(), Json(input))
        .await
        .map(|Json(w)| w.id)
        .map_err(|e| e.0)
}

async fn disconnect_with(
    pool: &PgPool,
    h: &HeaderMap,
    wallet: Uuid,
    (nonce, signature): (String, String),
) -> StatusCode {
    let input = serde_json::from_value(json!({
        "wallet_id": wallet,
        "nonce": nonce,
        "signature": signature,
    }))
    .unwrap();
    match disconnect(Extension(pool.clone()), h.clone(), Json(input)).await {
        Ok(_) => StatusCode::OK,
        Err(e) => e.0,
    }
}

/// Settings: a signed link for the key behind `seed`, with a listing choice.
async fn link_as(
    pool: &PgPool,
    h: &HeaderMap,
    seed: u8,
    publish: Option<bool>,
) -> Result<Uuid, StatusCode> {
    let request = json!({ "action": "link", "address": address(seed), "publish": publish });
    let proof = signed(pool, h, request, seed).await?;
    connect_with(pool, h, &address(seed), proof).await
}

async fn link(pool: &PgPool, h: &HeaderMap, seed: u8) -> Result<Uuid, StatusCode> {
    link_as(pool, h, seed, None).await
}

/// Settings: a signed removal of `wallet`, by the key behind `seed`.
async fn unlink(pool: &PgPool, h: &HeaderMap, wallet: Uuid, seed: u8) -> StatusCode {
    match signed(pool, h, json!({ "action": "unlink", "wallet_id": wallet }), seed).await {
        Ok(proof) => disconnect_with(pool, h, wallet, proof).await,
        Err(code) => code,
    }
}

async fn status_of(pool: &PgPool, wallet: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM wallets WHERE id=$1")
        .bind(wallet)
        .fetch_one(pool)
        .await
        .unwrap()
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

/// The addresses the public lookup lists for `hash`.
async fn published(pool: &PgPool, hash: &[u8], registry: &str) -> Result<Vec<String>, sqlx::Error> {
    let wallets = public::published(pool, hash, registry).await?;
    Ok(wallets.into_iter().map(|w| w.address).collect())
}

/// A public choice signed under an earlier listing wording.
async fn publish(pool: &PgPool, user: Uuid, address: &str, version: i16) {
    sqlx::query(
        "UPDATE wallets SET public_since=$3, disclosure_version=$4 WHERE user_id=$1 AND address=$2",
    )
    .bind(user)
    .bind(address)
    .bind(Utc::now().timestamp())
    .bind(version)
    .execute(pool)
    .await
    .unwrap();
}

/// Gives a loan from `position` its Stellar transactions: `lock`, then the next
/// number for each vault action. A queued action gets one too, so a test can
/// tell that the lookup goes by what is confirmed. `lock` also orders the loans.
async fn on_stellar(pool: &PgPool, loan: Uuid, lock: i32) {
    for sql in [
        "UPDATE loans SET created_at=$2::int WHERE id=$1",
        "UPDATE xlm_collateral SET lock_tx_hash=lpad(to_hex($2::int),64,'0') WHERE loan_id=$1",
        "UPDATE collateral_actions a SET tx_hash=lpad(to_hex($2::int+n.i),64,'0')
           FROM (SELECT b.id, row_number() OVER (ORDER BY b.id)::int AS i FROM collateral_actions b
                   JOIN xlm_collateral c ON c.id=b.collateral_id WHERE c.loan_id=$1) n
          WHERE a.id=n.id",
    ] {
        sqlx::query(sql).bind(loan).bind(lock).execute(pool).await.unwrap();
    }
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

/// A loan backed by XLM locked from `address`, in the case's loan and vault
/// states, saved with the borrower's identity hash as `apply` does.
async fn position(pool: &PgPool, borrower: Uuid, address: &str, case: &Case) -> Uuid {
    let rules: i64 = sqlx::query_scalar("SELECT id FROM policy_versions WHERE active")
        .fetch_one(pool)
        .await
        .unwrap();
    let loan: Uuid = sqlx::query_scalar(
        "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,
            status,principal_outstanding,member_hash)
         VALUES($1,'xlm_collateral',60000,200,3,$2,$3,$4,$5) RETURNING id",
    )
    .bind(borrower)
    .bind(rules)
    .bind(case.loan)
    .bind(case.outstanding)
    .bind(confirmed_member(pool, borrower, &kyc::test_registry()).await.unwrap())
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
    let request = || json!({ "action": "link", "address": address(151) });
    let expiry = async |nonce: &str| -> i64 {
        sqlx::query_scalar("SELECT expires_at FROM wallet_challenges WHERE nonce=$1")
            .bind(nonce)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let redeem = async |nonce: &str, signature: &str, now: i64| {
        redeem_at(&pool, &h, user, nonce, Action::Link, &address(151), signature, now).await
    };
    let (nonce, signature) = signed(&pool, &h, request(), 151).await.unwrap();
    let expires = expiry(&nonce).await;
    let at_expiry = redeem(&nonce, &signature, expires).await;
    let (nonce, signature) = signed(&pool, &h, request(), 151).await.unwrap();
    let expires = expiry(&nonce).await;
    let earlier = redeem(&nonce, &signature, expires - 1).await;
    let replay = redeem(&nonce, &signature, expires - 1).await;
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
    assert_eq!(unlink(&pool, &h, b, 152).await, StatusCode::OK);
    let twice = unlink(&pool, &h, b, 152).await;
    let back = link(&pool, &h, 152).await.unwrap();
    let trail = audits(&pool, b).await;
    let a = wallet_id(&pool, user, 150).await;
    let a_status = status_of(&pool, a).await;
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

    // W5-03: A stays private (an older link with no choice), B opts in
    // through a signed listing choice, C was added public and then unlinked,
    // and another member's pending reservation carries a choice. Enrollment
    // proofs carry no listing choice, so that one is written directly to
    // check the view still waits for confirmation.
    assert_eq!(link_as(&pool, &h, 161, Some(true)).await, Ok(b));
    let c = link_as(&pool, &h, 162, Some(true)).await.unwrap();
    assert_eq!(unlink(&pool, &h, c, 162).await, StatusCode::OK);
    let c_cleared: bool = sqlx::query_scalar("SELECT public_since IS NULL FROM wallets WHERE id=$1")
        .bind(c)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (p, ph) = kyc::account(&pool).await;
    let p_attempt = kyc::attempt(&pool, p, &ph).await;
    let p_proof = kyc::verified(&pool, p_attempt, "wallet-doc-163", "wallet-person-163", 163).await;
    assert_eq!(kyc::finish(&pool, &ph, &p_proof).await, StatusCode::ACCEPTED);
    publish(&pool, p, &address(163), 1).await;
    let p_hash = member_hash(&pool, p).await;

    let shown = published(&pool, &hash, &registry).await.unwrap();
    let pending = published(&pool, &p_hash, &registry).await.unwrap();
    let unknown = published(&pool, &[7u8; 32], &registry).await.unwrap();
    let elsewhere = format!("{}", stellar_strkey::Contract([24; 32]));
    let other_registry = published(&pool, &hash, &elsewhere).await.unwrap();
    let answer = async |hash: &[u8], registry: &str| {
        let found = lookup(&pool, hash, Some(registry.to_string()), Utc::now().timestamp()).await;
        serde_json::to_value(found.unwrap()).unwrap()
    };
    let body = answer(&hash, &registry).await;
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
    // The hash, the registry contract, its confirmation of the member, and the
    // listed address with its loans, and nothing else.
    let (verified_at, expires_at): (i64, i64) =
        sqlx::query_as("SELECT verified_at,expires_at FROM credit_identities WHERE user_id=$1")
            .bind(m)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        body,
        json!({
            "member_hash": hex::encode(&hash),
            "registry": registry,
            "verification": {
                "status": "verified",
                "expires_at": expires_at,
                "renewals": 0,
                "history": [{
                    "revision": 1,
                    "verified_at": verified_at,
                    "expires_at": expires_at,
                    "tx_hash": format!("{:064x}", 9410),
                }],
            },
            "addresses": [address(161)],
            "wallets": [{ "address": address(161), "loans": { "unpaid": 0, "paid": 0, "xlm": [] } }],
        })
    );
    // A pending member, an unknown one and another registry all say nothing.
    for (hash, registry) in [(&p_hash[..], &registry), (&[7; 32], &registry), (&hash, &elsewhere)] {
        assert_eq!(
            answer(hash, registry).await,
            json!({
                "member_hash": hex::encode(hash),
                "registry": registry,
                "verification": null,
                "addresses": [],
                "wallets": [],
            })
        );
    }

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
async fn the_public_lookup_counts_each_wallets_own_loans_and_lists_every_renewal() {
    let pool = pool().await;
    let registry = kyc::test_registry();
    let (user, h, _) = kyc::enroll(&pool, "wallet-doc-110", "wallet-person-110", 110, 480).await;
    let hash = member_hash(&pool, user).await;
    let look = async |at: i64| lookup(&pool, &hash, Some(registry.clone()), at).await.unwrap();
    let now = Utc::now().timestamp();
    // (unpaid, paid) for a listed address; Some(None) is an address alone.
    let loans = |shown: &PublicWallets, seed: u8| {
        let listed = shown.wallets.iter().find(|w| w.address == address(seed));
        listed.map(|w| w.loans.as_ref().map(|l| (l.unpaid, l.paid)))
    };
    let case = |name: &str| CASES.iter().find(|c| c.name == name).unwrap();

    // Each wallet shows the loans backed from it, and only those.
    for seed in [111, 112, 113] {
        link_as(&pool, &h, seed, Some(true)).await.unwrap();
    }
    let open = position(&pool, user, &address(111), case("partially repaid")).await;
    on_stellar(&pool, open, 0x11_0000).await;
    let mut ids = vec![open];
    for (seed, name, lock) in [
        (111, "settled, release queued", 0x11_0010),
        (111, "reconciled, seizure queued", 0x11_0020),
        (111, "cancelled, late lock not yet returned", 0x11_0030),
        (111, "settled and released", 0x11_0040),
        (112, "defaulted after seizure", 0x11_0050),
        (112, "reconciling", 0x11_0060),
    ] {
        let loan = position(&pool, user, &address(seed), case(name)).await;
        // The vault can also record an outcome, which moves no XLM.
        if name == "settled and released" {
            sqlx::query(
                "INSERT INTO collateral_actions(collateral_id,action,status)
                 SELECT id,'mark_repaid','done' FROM xlm_collateral WHERE loan_id=$1",
            )
            .bind(loan)
            .execute(&pool)
            .await
            .unwrap();
        }
        on_stellar(&pool, loan, lock).await;
        ids.push(loan);
    }
    // A loan with no XLM behind it belongs to no wallet.
    sqlx::query(
        "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,
            status,principal_outstanding)
         SELECT $1,'deposit_backed',60000,200,3,id,'closed',0 FROM policy_versions WHERE active",
    )
    .bind(user)
    .execute(&pool)
    .await
    .unwrap();
    let shown = look(now).await;
    let counts = [111, 112, 113].map(|seed| loans(&shown, seed));
    assert_eq!(counts, [Some(Some((1, 3))), Some(Some((2, 0))), Some(Some((0, 0)))]);
    // Each loan, oldest first, with its ID, its lock, and its return or seizure
    // once that is confirmed. The cancelled application was never a loan.
    let moved = |seed: u8| {
        let listed = shown.wallets.iter().find(|w| w.address == address(seed)).unwrap();
        serde_json::to_value(&listed.loans.as_ref().unwrap().xlm).unwrap()
    };
    let tx = |n: i32| format!("{n:064x}");
    let step = |id: Uuid, status: &str, lock: i32, returned: Option<i32>, seized: Option<i32>| {
        json!({
            "loan_id": id,
            "status": status,
            "lock_tx_hash": tx(lock),
            "return_tx_hash": returned.map(tx),
            "seizure_tx_hash": seized.map(tx),
        })
    };
    println!("wallet-check | W5-03 | public XLM transactions | {} | {}", moved(111), moved(112));
    assert_eq!(
        moved(111),
        json!([
            step(open, "unpaid", 0x11_0000, None, None),
            step(ids[1], "paid", 0x11_0010, None, None),
            step(ids[2], "paid", 0x11_0020, None, None),
            step(ids[4], "paid", 0x11_0040, Some(0x11_0041), None),
        ])
    );
    assert_eq!(
        moved(112),
        json!([
            step(ids[5], "unpaid", 0x11_0050, None, Some(0x11_0051)),
            step(ids[6], "unpaid", 0x11_0060, None, Some(0x11_0061)),
        ])
    );
    assert_eq!(moved(113), json!([]));
    // The ID opens the loan's public record, which shows the same lock and still
    // doesn't say whose loan it is.
    let record = lending::public_loan(Extension(pool.clone()), Path(ids[4])).await.unwrap().0;
    let record = serde_json::to_value(record).unwrap();
    assert_eq!(record["loan"]["id"], json!(ids[4]));
    let record = record.to_string();
    assert!(record.contains(&tx(0x11_0040)) && !record.contains(&hex::encode(&hash)));
    // A copy of that loan, saved without the hash as an older engine does, isn't
    // listed until 062 fills it in.
    let unnamed: Uuid = sqlx::query_scalar(
        "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,
            status,principal_outstanding)
         SELECT borrower_id,product,principal,rate_bps,term_months,policy_version,status,
                principal_outstanding FROM loans WHERE id=$1 RETURNING id",
    )
    .bind(ids[4])
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO xlm_collateral(loan_id,user_id,wallet_address,required_stroops,locked_stroops,
            status,principal_centavos)
         SELECT $1,user_id,$2,required_stroops,locked_stroops,status,principal_centavos
           FROM xlm_collateral WHERE loan_id=$3",
    )
    .bind(unnamed)
    .bind(address(113))
    .bind(ids[4])
    .execute(&pool)
    .await
    .unwrap();
    let before = loans(&look(now).await, 113);
    sqlx::query("UPDATE loans SET member_hash=$2 WHERE id=$1")
        .bind(unnamed)
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
    let after = loans(&look(now).await, 113);
    println!("wallet-check | W5-03 | loan without the identity hash {before:?} | once filled in {after:?}");
    assert_eq!((before, after), (Some(Some((0, 0))), Some(Some((0, 1)))));
    // An application isn't a loan yet.
    sqlx::query("UPDATE loans SET status='pending' WHERE id=$1")
        .bind(open)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(loans(&look(now).await, 111), Some(Some((0, 3))));

    // An address that passed to this member keeps the earlier one's loans out.
    let (owner, oh, _) =
        kyc::enroll(&pool, "wallet-doc-114", "wallet-person-114", 114, 482).await;
    let theirs = position(&pool, owner, &address(114), case("settled and released")).await;
    on_stellar(&pool, theirs, 0x11_0070).await;
    link(&pool, &oh, 115).await.unwrap();
    let old = wallet_id(&pool, owner, 114).await;
    assert_eq!(unlink(&pool, &oh, old, 114).await, StatusCode::OK);
    link_as(&pool, &h, 114, Some(true)).await.unwrap();
    let inherited = loans(&look(now).await, 114);
    assert_eq!(inherited, Some(Some((0, 0))));

    // A listing signed before the transactions were part of it shows the address
    // alone, until the member makes that wallet private and public again.
    let mut earlier = Vec::new();
    for version in [1, 2] {
        publish(&pool, user, &address(112), version).await;
        earlier.push(loans(&look(now).await, 112));
    }
    link_as(&pool, &h, 112, Some(false)).await.unwrap();
    let hidden = loans(&look(now).await, 112);
    link_as(&pool, &h, 112, Some(true)).await.unwrap();
    let signed_again = loans(&look(now).await, 112);
    println!(
        "wallet-check | W5-03 | public loan counts (unpaid, paid) | {counts:?} | earlier member's address {inherited:?} | earlier wording {earlier:?}, private {hidden:?}, signed again {signed_again:?}"
    );
    assert_eq!(earlier, [Some(None), Some(None)]);
    assert_eq!((hidden, signed_again), (None, Some(Some((2, 0)))));

    // A renewal joins the history once it is confirmed, never before.
    let first = look(now).await.verification.unwrap();
    let (attempt, proof) =
        kyc::renewal(&pool, user, &h, "wallet-doc-110", "wallet-person-110", 110).await;
    assert_eq!(kyc::finish(&pool, &h, &proof).await, StatusCode::ACCEPTED);
    let waiting = look(now).await.verification.unwrap();
    kyc::confirmed(&pool, attempt, 481).await;
    let renewed = look(now).await.verification.unwrap();
    // It expires on the second, as in the contract.
    let last_second = look(renewed.expires_at - 1).await.verification.unwrap().status;
    let expired = look(renewed.expires_at).await.verification.unwrap().status;
    let steps: Vec<(i64, &str)> =
        renewed.history.iter().map(|c| (c.revision, c.tx_hash.as_str())).collect();
    println!(
        "wallet-check | public verification | renewals {} -> {} while waiting -> {} confirmed | a second before expiry {last_second} | at expiry {expired}",
        first.renewals, waiting.renewals, renewed.renewals
    );
    assert_eq!((first.renewals, waiting.renewals, renewed.renewals), (0, 0, 1));
    assert_eq!((first.expires_at, waiting.history.len()), (waiting.expires_at, 1));
    assert_eq!(
        steps,
        [(1, format!("{:064x}", 9480).as_str()), (2, format!("{:064x}", 9481).as_str())]
    );
    assert!(renewed.expires_at > first.expires_at);
    assert_eq!((renewed.status, last_second, expired), ("verified", "verified", "expired"));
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
        assert_eq!(unlink(&pool, &oh, a, seed).await, StatusCode::OK);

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
            assert_eq!(unlink(&pool, &ch, id, seed).await, StatusCode::OK);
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
            let replacement = link(&pool, &ch, seed).await;
            println!(
                "wallet-check | W10-01 | other entry points | enrollment {} (attempt still {state}, totals unchanged {}) | replacement {} | position unchanged {}",
                enrollment.as_u16(),
                after == before,
                replacement.map_or_else(|c| c.as_u16(), |_| 200),
                snapshot(&pool, loan).await == original
            );
            assert_eq!(enrollment, StatusCode::CONFLICT);
            assert_eq!(after, before);
            assert_eq!(state, "verified");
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
            assert_eq!(unlink(&pool, &ch, cleared.unwrap(), seed).await, StatusCode::OK);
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
        assert_eq!(unlink(&pool, h, winner, seed).await, StatusCode::OK);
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
    let unlinked = unlink(&pool, &h1, w, 230).await;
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

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn every_change_needs_a_fresh_proof_for_exactly_that_change() {
    let pool = pool().await;
    let registry = kyc::test_registry();
    let (user, h, _) = kyc::enroll(&pool, "wallet-doc-240", "wallet-person-240", 240, 460).await;
    let a = wallet_id(&pool, user, 240).await;
    let hash = confirmed_member(&pool, user, &registry).await.unwrap().unwrap();

    // W6-01: a signed add of B, then a separate signed removal of B.
    let start = totals(&pool).await;
    let b = link(&pool, &h, 241).await.unwrap();
    let added = totals(&pool).await;
    let removed = unlink(&pool, &h, b, 241).await;
    let end = totals(&pool).await;
    let trail = audits(&pool, b).await;
    let a_status = status_of(&pool, a).await;
    println!(
        "wallet-check | W6-01 | signed add then signed removal of B | add: live {:+}, audit {:+} | removal {}: live {:+}, audit {:+} | trail {trail:?} | A {a_status}",
        added.3 - start.3,
        added.4 - start.4,
        removed.as_u16(),
        end.3 - added.3,
        end.4 - added.4
    );
    assert_eq!((added.3 - start.3, added.4 - start.4), (1, 1));
    assert_eq!(removed, StatusCode::OK);
    assert_eq!((end.3 - added.3, end.4 - added.4), (-1, 1));
    assert_eq!(trail, ["connected", "disconnected"]);
    assert_eq!(a_status, "active");

    // W6-02: a proof made for anything else is refused and changes nothing.
    // D (244) is the address being added; A and C are active links.
    let c = link(&pool, &h, 242).await.unwrap();
    let second_session = kyc::session(&pool, user).await;
    let (_, stranger, _) =
        kyc::enroll(&pool, "wallet-doc-243", "wallet-person-243", 243, 461).await;
    let link_d = || json!({ "action": "link", "address": address(244) });
    let unlink_a = || json!({ "action": "unlink", "wallet_id": a });
    let planted = async |change: fn(&mut Context)| {
        let mut context = Context::current(&pool, user, Action::Link, address(244), None)
            .await
            .unwrap();
        change(&mut context);
        let session = session_binding(&h).unwrap();
        let (message, nonce, _) = issue(&pool, user, &session, &context, Utc::now().timestamp())
            .await
            .unwrap();
        (nonce, sign(244, &message))
    };
    let added = |r: Result<Uuid, StatusCode>| r.map_or_else(|c| c.as_u16(), |_| 200);
    let before = (totals(&pool).await, audits(&pool, a).await, audits(&pool, c).await);

    let mut refusals: Vec<(&str, u16)> = Vec::new();
    let (nonce, _) = signed(&pool, &h, link_d(), 244).await.unwrap();
    let r = connect_with(&pool, &h, &address(244), (nonce, String::new())).await;
    refusals.push(("missing signature", added(r)));
    let proof = signed(&pool, &h, link_d(), 99).await.unwrap();
    refusals.push(("signed by another key", added(connect_with(&pool, &h, &address(244), proof).await)));
    let proof = signed(&pool, &h, link_d(), 245).await.unwrap();
    refusals.push(("proof for D used to add E", added(connect_with(&pool, &h, &address(245), proof).await)));
    let proof = signed(&pool, &h, link_d(), 244).await.unwrap();
    let r = connect_with(&pool, &second_session, &address(244), proof).await;
    refusals.push(("other session", added(r)));
    let proof = signed(&pool, &h, link_d(), 244).await.unwrap();
    refusals.push(("other member", added(connect_with(&pool, &stranger, &address(244), proof).await)));
    let proof = planted(|c| c.network = "public".into()).await;
    refusals.push(("other network", added(connect_with(&pool, &h, &address(244), proof).await)));
    let proof =
        planted(|c| c.registry = Some(format!("{}", stellar_strkey::Contract([25; 32])))).await;
    refusals.push(("other registry", added(connect_with(&pool, &h, &address(244), proof).await)));
    let proof = planted(|c| c.member_hash = Some(vec![7; 32])).await;
    refusals.push(("other member hash", added(connect_with(&pool, &h, &address(244), proof).await)));
    let request = json!({ "action": "link", "address": address(240) });
    let proof = signed(&pool, &h, request, 240).await.unwrap();
    refusals.push(("link proof used to remove A", disconnect_with(&pool, &h, a, proof).await.as_u16()));
    let proof = signed(&pool, &h, unlink_a(), 240).await.unwrap();
    refusals.push(("removal proof used to add A", added(connect_with(&pool, &h, &address(240), proof).await)));
    let proof = signed(&pool, &h, unlink_a(), 240).await.unwrap();
    refusals.push(("removal proof for A used on C", disconnect_with(&pool, &h, c, proof).await.as_u16()));
    let proof = signed(&pool, &h, unlink_a(), 240).await.unwrap();
    let r = disconnect_with(&pool, &second_session, a, proof).await;
    refusals.push(("removal from other session", r.as_u16()));
    let proof = signed(&pool, &h, unlink_a(), 99).await.unwrap();
    refusals.push(("removal signed by another key", disconnect_with(&pool, &h, a, proof).await.as_u16()));
    let r = disconnect_with(&pool, &h, a, (Uuid::new_v4().to_string(), String::new())).await;
    refusals.push(("removal with no proof", r.as_u16()));

    let after = (totals(&pool).await, audits(&pool, a).await, audits(&pool, c).await);
    let d_rows = holds(&pool, user, 244).await;
    let still = (status_of(&pool, a).await, status_of(&pool, c).await);
    println!(
        "wallet-check | W6-02 | wrong signing context | {} | live wallets {:+} | audit rows {:+} | D rows {d_rows} | A {} C {}",
        refusals
            .iter()
            .map(|(name, code)| format!("{name} {code}"))
            .collect::<Vec<_>>()
            .join(", "),
        after.0.3 - before.0.3,
        after.0.4 - before.0.4,
        still.0,
        still.1
    );
    for (name, code) in &refusals {
        assert!((400..500).contains(code), "{name} returned {code}");
    }
    assert_eq!(before, after);
    assert_eq!(d_rows, 0);
    assert_eq!(still, ("active".to_string(), "active".to_string()));

    // Task 5 consent through the app: a signed choice on an existing link
    // changes only its listing. An identical retry is a no-op.
    let row = async |id: Uuid| -> (String, i64, bool) {
        sqlx::query_as(
            "SELECT source, connected_at, public_since IS NOT NULL FROM wallets WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let original = row(a).await;
    let live = totals(&pool).await.3;
    let publish = link_as(&pool, &h, 240, Some(true)).await;
    let listed = published(&pool, &hash, &registry).await.unwrap();
    let retry = link_as(&pool, &h, 240, Some(true)).await;
    let withdraw = link_as(&pool, &h, 240, Some(false)).await;
    let unlisted = published(&pool, &hash, &registry).await.unwrap();
    let changed = row(a).await;
    let trail = audits(&pool, a).await;
    let rows = totals(&pool).await.3 - live;
    println!(
        "wallet-check | W5-03 | signed listing choice on the enrollment wallet | publish {} listed {} | identical retry {} | withdraw {} listed {} | source and activation unchanged {} | live rows {rows:+} | trail {trail:?}",
        added(publish),
        listed.len(),
        added(retry),
        added(withdraw),
        unlisted.len(),
        (&changed.0, changed.1) == (&original.0, original.1)
    );
    assert_eq!((publish, retry, withdraw), (Ok(a), Ok(a), Ok(a)));
    assert_eq!(listed, [address(240)]);
    assert!(unlisted.is_empty());
    assert_eq!((changed.0, changed.1, changed.2), (original.0, original.1, false));
    assert_eq!(rows, 0);
    assert_eq!(trail, ["connected", "published", "unpublished"]);

    // A new address added with the choice is listed at once, as one event.
    let e = link_as(&pool, &h, 246, Some(true)).await.unwrap();
    let shown = published(&pool, &hash, &registry).await.unwrap();
    let e_trail = audits(&pool, e).await;
    println!(
        "wallet-check | W5-03 | new link with the choice | listed {} | trail {e_trail:?}",
        shown.len()
    );
    assert_eq!(shown, [address(246)]);
    assert_eq!(e_trail, ["connected"]);
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn no_count_limits_the_wallets_of_one_member() {
    let pool = pool().await;
    let (user, h, _) = kyc::enroll(&pool, "wallet-doc-120", "wallet-person-120", 120, 470).await;
    let before = totals(&pool).await;

    // W8-01: A from enrollment, then B to F. A later sign-in lists all six,
    // and they belong to one member.
    for seed in 121..126 {
        link(&pool, &h, seed).await.unwrap();
    }
    let later = kyc::session(&pool, user).await;
    let Json(seen) = list(Extension(pool.clone()), later).await.unwrap();
    let active: Vec<&str> = seen
        .wallets
        .iter()
        .filter(|w| w.status == "active")
        .map(|w| w.address.as_str())
        .collect();
    let (distinct, members): (i64, i64) = sqlx::query_as(
        "SELECT count(DISTINCT address), count(DISTINCT member_hash) FROM wallet_identity_links
          WHERE user_id=$1 AND status='active' AND contract_id=$2",
    )
    .bind(user)
    .bind(kyc::test_registry())
    .fetch_one(&pool)
    .await
    .unwrap();
    println!(
        "wallet-check | W8-01 | six wallets (engine part) | active after signing in again {} | distinct addresses {distinct} | member hashes {members}",
        active.len()
    );
    assert!((120..126).all(|seed| active.contains(&address(seed).as_str())));
    assert_eq!((active.len(), distinct, members), (6, 6, 1));

    // W8-02: a seventh is accepted. Adding it again changes nothing.
    let seventh = link(&pool, &h, 126).await;
    let added = totals(&pool).await;
    let again = link(&pool, &h, 126).await;
    let after = totals(&pool).await;
    println!(
        "wallet-check | W8-02 | seventh address {} | repeated add {}, same row {}, totals unchanged {} | live wallets {:+} | audit rows {:+} | identities {:+} | confirmed {:+} | jobs {:+}",
        seventh.map_or_else(|c| c.as_u16(), |_| 200),
        again.map_or_else(|c| c.as_u16(), |_| 200),
        again == seventh,
        after == added,
        after.3 - before.3,
        after.4 - before.4,
        after.0 - before.0,
        after.1 - before.1,
        after.2 - before.2
    );
    assert!(seventh.is_ok());
    assert_eq!(again, seventh);
    assert_eq!(after, added);
    assert_eq!((after.3 - before.3, after.4 - before.4), (6, 6));
    assert_eq!((after.0, after.1, after.2), (before.0, before.1, before.2));
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn the_last_wallet_stays_until_its_replacement_is_linked() {
    let pool = pool().await;
    let (user, h, _) = kyc::enroll(&pool, "wallet-doc-130", "wallet-person-130", 130, 471).await;
    let a = wallet_id(&pool, user, 130).await;
    let hash = member_hash(&pool, user).await;
    let removal = |wallet: Uuid| json!({ "action": "unlink", "wallet_id": wallet });

    // An open loan backed by A, with payments and a score.
    let (_, loan) = kyc::seed_history(&pool, user).await;
    sqlx::query(
        "INSERT INTO xlm_collateral(loan_id,user_id,wallet_address,required_stroops,locked_stroops,
            status,principal_centavos)
         VALUES($1,$2,$3,1000000000,1000000000,'locked',60000)",
    )
    .bind(loan)
    .bind(user)
    .bind(address(130))
    .execute(&pool)
    .await
    .unwrap();
    let finances = async || (kyc::history(&pool, user).await, snapshot(&pool, loan).await);
    let original = finances().await;

    // W9-02: A is the only wallet, so its removal is refused before anything
    // is signed. A proof made while B was linked doesn't get around that.
    let asked = signed(&pool, &h, removal(a), 130).await.unwrap_err();
    let b = link(&pool, &h, 131).await.unwrap();
    let earlier = signed(&pool, &h, removal(a), 130).await.unwrap();
    assert_eq!(unlink(&pool, &h, b, 131).await, StatusCode::OK);
    let before = (totals(&pool).await, audits(&pool, a).await);
    let signed_earlier = disconnect_with(&pool, &h, a, earlier).await;
    let after = (totals(&pool).await, audits(&pool, a).await);
    println!(
        "wallet-check | W9-02 | removal of the only wallet | request {} | with an earlier proof {} | nothing changed {}",
        asked.as_u16(),
        signed_earlier.as_u16(),
        after == before
    );
    assert_eq!((asked, signed_earlier), (StatusCode::CONFLICT, StatusCode::CONFLICT));
    assert_eq!(after, before);

    // Two valid removals sent together leave one wallet, five times.
    let mut outcomes = Vec::new();
    for _ in 0..5 {
        for seed in [130, 131] {
            link(&pool, &h, seed).await.unwrap();
        }
        let proof_a = signed(&pool, &h, removal(a), 130).await.unwrap();
        let proof_b = signed(&pool, &h, removal(b), 131).await.unwrap();
        let (one, two) = tokio::join!(
            disconnect_with(&pool, &h, a, proof_a),
            disconnect_with(&pool, &h, b, proof_b)
        );
        let left = wallets_of(&pool, user).await.iter().filter(|w| w.1 == "active").count();
        outcomes.push(format!("{}/{} leaves {left}", one.as_u16(), two.as_u16()));
        let mut codes = [one, two];
        codes.sort();
        assert_eq!(codes, [StatusCode::OK, StatusCode::CONFLICT]);
        assert_eq!(left, 1);
    }
    println!(
        "wallet-check | W9-02 | both remaining wallets removed at once x5 | {}",
        outcomes.join(", ")
    );

    // W9-01 and W9-02: with B linked, A signs its own removal and stays in
    // history. A can no longer renew the identity and B can, under the same
    // hash. The loan A backs, its payments and the score stay as they were.
    for seed in [130, 131] {
        link(&pool, &h, seed).await.unwrap();
    }
    let removed = unlink(&pool, &h, a, 130).await;
    let links = wallets_of(&pool, user).await;
    let renew = async |seed: u8| {
        let (attempt, proof) =
            kyc::renewal(&pool, user, &h, "wallet-doc-130", "wallet-person-130", seed).await;
        (attempt, kyc::finish(&pool, &h, &proof).await)
    };
    let (_, through_a) = renew(130).await;
    let (attempt, through_b) = renew(131).await;
    assert_eq!(through_b, StatusCode::ACCEPTED);
    kyc::confirmed(&pool, attempt, 472).await;
    let (renewed, revision): (Vec<u8>, i64) =
        sqlx::query_as("SELECT member_hash,revision FROM credit_identities WHERE user_id=$1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
    let unchanged = finances().await == original;
    println!(
        "wallet-check | W9-01, W9-02 | A replaced by B | removal {} | A {} B {} | renewal through A {}, through B {} | same member hash {} | revision {revision} | loan, collateral, payments and score unchanged {unchanged}",
        removed.as_u16(),
        status_of(&pool, a).await,
        status_of(&pool, b).await,
        through_a.as_u16(),
        through_b.as_u16(),
        renewed == hash
    );
    assert_eq!(removed, StatusCode::OK);
    assert_eq!(links.len(), 2);
    assert!(links.contains(&(address(130), "disconnected".to_string())));
    assert!(links.contains(&(address(131), "active".to_string())));
    assert_eq!(through_a, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!((renewed, revision), (hash, 2));
    assert!(unchanged);
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn an_open_loan_refuses_a_second_one_through_any_wallet() {
    let pool = pool().await;
    let (user, _, h) = lending::regression::member(&pool, "User").await;
    let a = link(&pool, &h, 140).await.unwrap();
    link(&pool, &h, 141).await.unwrap();
    // An XLM application needs live prices before it gets to this rule, so
    // this one is backed by a deposit. The rule doesn't look at the product.
    let apply = async || {
        let input = json!({ "product": "deposit_backed", "amount": 60000, "term_months": 3 });
        let input = Json(serde_json::from_value(input).unwrap());
        let applied = lending::apply(Extension(pool.clone()), h.clone(), input).await;
        applied.err().map(|(status, reason)| (status.as_u16(), reason))
    };
    // With no loan yet, only the unconfirmed terms stop it.
    let first = apply().await;

    // W11-02: the loan A backs is partly repaid. Removing A changes nothing.
    let loan = position(&pool, user, &address(140), &CASES[1]).await;
    let original = snapshot(&pool, loan).await;
    let through_both = apply().await;
    assert_eq!(unlink(&pool, &h, a, 140).await, StatusCode::OK);
    let through_b = apply().await;
    let unchanged = snapshot(&pool, loan).await == original;
    let loans: i64 = sqlx::query_scalar("SELECT count(*) FROM loans WHERE borrower_id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap();
    println!(
        "wallet-check | W11-02 | second loan (engine part) | no loan yet {first:?} | A and B linked {through_both:?} | A removed {through_b:?} | loans {loans} | first loan unchanged {unchanged}"
    );
    let refused = Some((409, "You have an outstanding loan — settle it before borrowing again"));
    assert_ne!(first, refused);
    assert_eq!((through_both, through_b), (refused, refused));
    assert_eq!(loans, 1);
    assert!(unchanged);
}
