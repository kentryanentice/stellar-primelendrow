//! Week 3, 1.2: a loan is taken, and paid out, only while the credit identity
//! contract says its borrower is verified. Everything else about a loan goes on
//! without it.
//!
//! Has its own run in scripts/check_integration.sh, with the test registry, a
//! test vault and a stand-in for Stellar on this machine.
use super::*;
use crate::{
    api::{kyc::regression as kyc, wallets::identity},
    infra::stellar::{self, proof::Position, stand_in::Network},
};
use axum::{
    Extension, Json,
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, from_value, json};
use sqlx::PgPool;
use uuid::Uuid;

const RATE: i64 = 2282;
const YES: Option<&str> = Some("Verified");

struct Member {
    id: Uuid,
    h: HeaderMap,
    /// Seeds their made-up document, person and wallet.
    seed: u8,
    hash: Vec<u8>,
}

struct World {
    pool: PgPool,
    rules: policy::Policy,
    network: Network,
}

/// Everything a refusal must leave alone, and a payout may do only once.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Books {
    status: String,
    /// `loan_disbursed` events, proceeds credited and schedule rows.
    payouts: i64,
    proceeds: i64,
    schedule: i64,
    /// `collateral_locked` events.
    locks: i64,
}

impl Books {
    fn new(status: &str, paid: bool, locks: i64) -> Self {
        let paid = i64::from(paid);
        Self { status: status.into(), payouts: paid, proceeds: paid * 60000, schedule: paid * 3, locks }
    }
}

impl World {
    fn ext(&self) -> Extension<PgPool> {
        Extension(self.pool.clone())
    }

    async fn fund(&self, id: Uuid) {
        let (claim, payment) = regression::payment(&self.pool, id, None).await;
        let captured = rails::Captured { payment, rail: "stripe" };
        deposit::credit(&self.pool, id, &claim, captured).await.unwrap();
    }

    /// A member with a confirmed identity the contract vouches for, and ₱2,000.
    async fn borrower(&self, seed: u8) -> Member {
        let (doc, person) = (format!("check-doc-{seed}"), format!("check-person-{seed}"));
        let (id, h, _) = kyc::enroll(&self.pool, &doc, &person, seed, 600 + u32::from(seed)).await;
        self.fund(id).await;
        let registry = identity::registry().unwrap();
        let hash = identity::confirmed_member(&self.pool, id, &registry).await.unwrap().unwrap();
        self.network.says(&hash, YES);
        Member { id, h, seed, hash }
    }

    /// Someone who can vouch: their username and session.
    async fn guarantor(&self) -> (Uuid, String, HeaderMap) {
        let member = regression::member(&self.pool, "User").await;
        self.fund(member.0).await;
        member
    }

    /// The verification runs out, in the database and on the contract.
    async fn expire(&self, m: &Member) {
        sqlx::query(
            "UPDATE identity_registry_jobs SET verified_at=1,valid_until=2,expires_at=3
              WHERE member_hash=$1 AND state='confirmed'",
        )
        .bind(&m.hash)
        .execute(&self.pool)
        .await
        .unwrap();
        self.network.says(&m.hash, Some("Expired"));
    }

    async fn renew(&self, m: &Member) {
        let (doc, person) = (format!("check-doc-{}", m.seed), format!("check-person-{}", m.seed));
        let (attempt, proof) = kyc::renewal(&self.pool, m.id, &m.h, &doc, &person, m.seed).await;
        assert_eq!(kyc::finish(&self.pool, &m.h, &proof).await, StatusCode::ACCEPTED);
        kyc::confirmed(&self.pool, attempt, 900 + u32::from(m.seed)).await;
        self.network.says(&m.hash, YES);
    }

    /// ₱600 over three months. `xlm` centavos of it rest on the borrower's
    /// coins, and `vouching` guarantors carry half of it between them.
    async fn apply(
        &self,
        m: &Member,
        product: &str,
        xlm: i64,
        vouching: &[&str],
    ) -> Result<apply::ApplyResponse, (StatusCode, &'static str)> {
        pricing::agree(RATE).await;
        let params = &self.rules.params;
        let wallet: Uuid =
            sqlx::query_scalar("SELECT id FROM wallets WHERE user_id=$1 AND status='active'")
                .bind(m.id)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        let guaranteed = product == "guarantor";
        let deposit = match product {
            "deposit_backed" => domain::required_deposit_collateral(60000, params.deposit_ltv_pct),
            "guarantor" => 30000 - xlm,
            _ => 0,
        };
        let input = json!({
            "product": product, "amount": 60000, "term_months": 3, "wallet_id": wallet,
            "deposit_cover": if guaranteed { deposit } else { 0 },
            "xlm_cover": if guaranteed { xlm } else { 0 },
            "guarantors": vouching.iter()
                .map(|name| json!({"username": name, "pledge_amount": 30000 / vouching.len()}))
                .collect::<Vec<_>>(),
            "consent": {
                "policy_id": self.rules.id, "accepted": true, "deposit_hold": deposit,
                "rate_bps": domain::rate_bps(product, domain::band_for(50, params).unwrap()),
                "stroops": domain::required_collateral_stroops(xlm, params.xlm_min_collateral_pct, RATE),
            },
        });
        apply::apply(self.ext(), m.h.clone(), Json(from_value(input).unwrap())).await.map(|r| r.0)
    }

    /// The borrower's signed lock for `loan`, on the stand-in's chain.
    async fn lock(&self, loan: Uuid) -> String {
        let (wallet, vault, amount, principal, ratio): (String, String, i64, i64, i32) =
            sqlx::query_as(
                "SELECT wallet_address,contract_id,required_stroops,principal_centavos,collateral_ratio_bps
                   FROM xlm_collateral WHERE loan_id=$1",
            )
            .bind(loan)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        let position = Position {
            wallet: &wallet,
            amount,
            principal,
            price: RATE,
            usd_xlm: 39_005_000,
            php_usd: 5850,
            ratio,
        };
        let hash = format!("{0}{0}", loan.simple());
        self.network.lock(&hash, &vault, loan, &position);
        hash
    }

    async fn confirm(
        &self,
        m: &Member,
        loan: Uuid,
        hash: &str,
    ) -> Result<&'static str, (StatusCode, &'static str)> {
        let input = Json(from_value(json!({"loan_id": loan, "tx_hash": hash})).unwrap());
        collateral::confirm(self.ext(), m.h.clone(), input).await.map(|r| r.0.status)
    }

    async fn accept(
        &self,
        loan: Uuid,
        (id, _, h): &(Uuid, String, HeaderMap),
    ) -> Result<String, (StatusCode, &'static str)> {
        let invite: Uuid = sqlx::query_scalar(
            "SELECT id FROM loan_guarantors WHERE loan_id=$1 AND guarantor_id=$2",
        )
        .bind(loan)
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        let input = Json(from_value(json!({"invite_id": invite, "accept": true})).unwrap());
        guarantors::respond(self.ext(), h.clone(), input).await.map(|r| r.0.loan_status)
    }

    async fn books(&self, loan: Uuid) -> Books {
        sqlx::query_as(
            "SELECT l.status,
                (SELECT count(*) FROM ledger_events WHERE loan_id=l.id AND kind='loan_disbursed') payouts,
                (SELECT coalesce(sum(d.amount),0)::bigint FROM ledger_events e JOIN deposits d ON d.id=e.deposit_id
                  WHERE e.loan_id=l.id AND e.kind='loan_disbursed') proceeds,
                (SELECT count(*) FROM loan_schedule WHERE loan_id=l.id) schedule,
                (SELECT count(*) FROM ledger_events WHERE loan_id=l.id AND kind='collateral_locked') locks
               FROM loans l WHERE l.id=$1",
        )
        .bind(loan)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// The loan names its borrower's identity, and its history says what the
    /// contract answered when it was taken and when it was paid out.
    async fn vouched(&self, m: &Member, loan: Uuid) {
        let hash: Option<Vec<u8>> = sqlx::query_scalar("SELECT member_hash FROM loans WHERE id=$1")
            .bind(loan)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        assert_eq!(hash.as_ref(), Some(&m.hash));
        let checks: Vec<Value> = sqlx::query_scalar(
            "SELECT payload->'identity_check' FROM ledger_events
              WHERE loan_id=$1 AND kind IN ('loan_applied','loan_disbursed')",
        )
        .bind(loan)
        .fetch_all(&self.pool)
        .await
        .unwrap();
        assert_eq!(checks.len(), 2);
        for check in checks {
            assert_eq!(check["contract"], kyc::test_registry());
            assert_eq!((&check["status"], &check["ledger"]), (&json!("verified"), &json!(100_000)));
            assert!(check["checked_at"].as_i64().unwrap() > 1_700_000_000);
        }
    }

    /// Rows a refused application could have left behind.
    async fn traces(&self, id: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM loans WHERE borrower_id=$1)
                + (SELECT count(*) FROM ledger_events WHERE user_id=$1 AND kind LIKE 'loan%')
                + (SELECT count(*) FROM deposits WHERE user_id=$1 AND badge<>'available')
                + (SELECT count(*) FROM xlm_collateral WHERE user_id=$1)",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

#[tokio::test]
#[ignore = "requires a disposable PLR_TEST_DATABASE_URL, the test registry and vault, and SOROBAN_RPC_URL on this machine"]
async fn a_loan_needs_the_identity_contracts_yes() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap()).await.unwrap();
    assert_eq!(identity::registry().unwrap(), kyc::test_registry());
    assert!(stellar::contract_id().is_some());
    let rules = policy::active(&pool).await.unwrap();
    let network = Network::start(&pool).await;
    let w = World { pool, rules, network };
    let one = w.guarantor().await;
    let two = w.guarantor().await;
    let names = [one.1.as_str(), two.1.as_str()];
    const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;
    const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

    // Nobody the contract doesn't vouch for gets a loan, of any kind.
    let a = w.borrower(213).await;
    let products: [(&str, i64, &[&str]); 3] =
        [("deposit_backed", 0, &[]), ("xlm_collateral", 60000, &[]), ("guarantor", 0, &names)];
    let mut refused = 0;
    for (product, xlm, vouching) in products {
        for (said, code, words) in [
            (Some("Expired"), FORBIDDEN, "Your verification has expired. Renew it before borrowing."),
            (Some("Unknown"), FORBIDDEN, "Your identity isn't confirmed on the contract yet."),
            (Some("Revoked"), UNAVAILABLE, "We can't check your verification right now. Please try again."),
            (None, UNAVAILABLE, "We can't check your verification right now. Please try again."),
        ] {
            w.network.says(&a.hash, said);
            assert_eq!(w.apply(&a, product, xlm, vouching).await.err(), Some((code, words)), "{product}");
            refused += 1;
        }
    }
    // A node that hasn't seen the confirmed result yet can't vouch for it.
    w.network.says(&a.hash, YES);
    w.network.at_ledger(600 + 213 - 1);
    assert_eq!(w.apply(&a, "deposit_backed", 0, &[]).await.err().unwrap().0, UNAVAILABLE);
    w.network.at_ledger(100_000);
    assert_eq!((w.network.asked(), w.traces(a.id).await), (refused + 1, 0));

    // Deposit-backed: taken and paid out in one step.
    let deposit = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    assert_eq!(w.books(deposit).await, Books::new("active", true, 0));
    w.vouched(&a, deposit).await;

    // XLM: paid out once the lock is on chain, and only the first time.
    let b = w.borrower(214).await;
    let xlm = w.apply(&b, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    let hash = w.lock(xlm).await;
    assert_eq!(w.books(xlm).await, Books::new("pending", false, 0));
    assert_eq!(w.confirm(&b, xlm, &hash).await, Ok("active"));
    w.vouched(&b, xlm).await;
    // Confirming it again doesn't depend on the contract, or pay again.
    w.network.says(&b.hash, None);
    assert_eq!(w.confirm(&b, xlm, &hash).await, Ok("active"));
    assert_eq!(w.books(xlm).await, Books::new("active", true, 1));

    // Guarantors: only the pledge that completes the backing pays out, so only
    // that one needs the answer.
    let c = w.borrower(215).await;
    let guaranteed = w.apply(&c, "guarantor", 0, &names).await.unwrap().loan_id;
    w.network.says(&c.hash, None);
    assert_eq!(w.accept(guaranteed, &one).await, Ok("pending".into()));
    let (code, words) = w.accept(guaranteed, &two).await.unwrap_err();
    assert_eq!(code, UNAVAILABLE);
    assert!(words.contains("Your pledge wasn't taken"));
    assert_eq!(w.books(guaranteed).await, Books::new("pending", false, 0));
    w.network.says(&c.hash, YES);
    assert_eq!(w.accept(guaranteed, &two).await, Ok("active".into()));
    assert_eq!(w.accept(guaranteed, &two).await.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(w.books(guaranteed).await, Books::new("active", true, 0));
    w.vouched(&c, guaranteed).await;

    // Expired after applying: the XLM is recorded, no money moves, and the same
    // lock pays out once after a renewal.
    let d = w.borrower(216).await;
    let late = w.apply(&d, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    let hash = w.lock(late).await;
    let locked = Books::new("pending", false, 1);
    w.network.says(&d.hash, None);
    let (code, words) = w.confirm(&d, late, &hash).await.unwrap_err();
    assert_eq!(code, UNAVAILABLE);
    assert!(words.starts_with("Your XLM is locked and safe, but we can't check"));
    assert_eq!(w.books(late).await, locked);
    w.expire(&d).await;
    let asked = w.network.asked();
    for _ in 0..2 {
        let (code, words) = w.confirm(&d, late, &hash).await.unwrap_err();
        assert_eq!(code, FORBIDDEN);
        assert!(words.starts_with("Your XLM is locked and safe, but your verification has expired"));
        assert_eq!(w.books(late).await, locked);
    }
    // The database already said no, so there was nothing to ask.
    assert_eq!(w.network.asked(), asked);
    w.renew(&d).await;
    for _ in 0..2 {
        assert_eq!(w.confirm(&d, late, &hash).await, Ok("active"));
        assert_eq!(w.books(late).await, Books::new("active", true, 1));
    }
    w.vouched(&d, late).await;

    // The same for a guarantor loan with the borrower's half in XLM. Locking the
    // coins isn't the last step here, so it doesn't wait for the contract.
    let e = w.borrower(217).await;
    let mixed = w.apply(&e, "guarantor", 30000, &names[..1]).await.unwrap().loan_id;
    let hash = w.lock(mixed).await;
    w.expire(&e).await;
    assert_eq!(w.confirm(&e, mixed, &hash).await, Ok("pending"));
    let pledged = async || {
        sqlx::query_scalar::<_, i64>(
            "SELECT coalesce(sum(amount),0)::bigint FROM deposits WHERE backing_loan=$1 AND badge='pledged'",
        )
        .bind(mixed)
        .fetch_one(&w.pool)
        .await
        .unwrap()
    };
    let (code, words) = w.accept(mixed, &one).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(words.starts_with("The borrower's verification isn't current"));
    assert_eq!((w.books(mixed).await, pledged().await), (Books::new("pending", false, 1), 0));
    w.renew(&e).await;
    assert_eq!(w.accept(mixed, &one).await, Ok("active".into()));
    assert_eq!((w.books(mixed).await, pledged().await), (Books::new("active", true, 1), 30000));
    w.vouched(&e, mixed).await;

    // A borrower who can't renew can still cancel and get the XLM back.
    let f = w.borrower(218).await;
    let dropped = w.apply(&f, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    let hash = w.lock(dropped).await;
    w.expire(&f).await;
    assert_eq!(w.confirm(&f, dropped, &hash).await.unwrap_err().0, FORBIDDEN);
    let input = Json(from_value(json!({"loan_id": dropped})).unwrap());
    let _ = cancel::cancel(w.ext(), f.h.clone(), input).await.unwrap();
    let queued: Vec<String> = sqlx::query_scalar(
        "SELECT a.action FROM collateral_actions a JOIN xlm_collateral c ON c.id=a.collateral_id
          WHERE c.loan_id=$1 ORDER BY a.id",
    )
    .bind(dropped)
    .fetch_all(&w.pool)
    .await
    .unwrap();
    assert_eq!(queued, ["mark_repaid", "release"]);
    assert_eq!(w.books(dropped).await, Books::new("cancelled", false, 1));

    // Repaying never asks: an expired member settles the loan, and only then
    // finds that a new one needs a renewal.
    w.expire(&a).await;
    let asked = w.network.asked();
    for left in [40000, 20000, 0] {
        let (claim, payment) = regression::payment(&w.pool, a.id, Some(deposit)).await;
        let paid = repay::apply_captured(&w.pool, &w.rules, a.id, deposit, &claim, "stripe", &payment)
            .await
            .unwrap();
        assert_eq!(paid.principal_outstanding, left);
    }
    assert_eq!(w.books(deposit).await.status, "closed");
    assert_eq!(w.apply(&a, "deposit_backed", 0, &[]).await.err().unwrap().0, FORBIDDEN);
    assert_eq!(w.network.asked(), asked);

    // The contract was never asked with a database transaction open.
    assert_eq!(w.network.held(), 0);
    println!(
        "loan-check | 1.2 | verified: deposit, XLM, guarantor and mixed loans each paid out once, the contract's answer kept with each | expired, unknown, unreadable, unreachable or behind: no loan, nothing saved"
    );
    println!(
        "loan-check | 1.2 | expired or unreachable before payout: lock recorded, no money moved, paid once after renewing | cancelling and repaying work after expiry"
    );
}
