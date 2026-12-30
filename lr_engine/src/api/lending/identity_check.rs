//! Week 3, 1.2: a loan is taken, and paid out, only while the credit identity
//! contract says its borrower is verified. Everything else about a loan goes on
//! without it. And a member has one loan at a time, whichever wallet they use.
//!
//! Each check has its own run in scripts/check_integration.sh, with the test
//! registry, a test vault and a stand-in for Stellar on this machine.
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
const UNSETTLED: (StatusCode, &str) =
    (StatusCode::CONFLICT, "You have an outstanding loan — settle it before borrowing again");

pub(super) struct Member {
    pub(super) id: Uuid,
    pub(super) h: HeaderMap,
    /// Seeds their made-up document, person and wallet.
    seed: u8,
    pub(super) hash: Vec<u8>,
}

pub(super) struct World {
    pub(super) pool: PgPool,
    pub(super) rules: policy::Policy,
    pub(super) network: Network,
}

/// Everything a refusal must leave alone, and a payout may do only once.
#[derive(Debug, PartialEq, sqlx::FromRow)]
pub(super) struct Books {
    pub(super) status: String,
    /// `loan_disbursed` events, proceeds credited and schedule rows.
    payouts: i64,
    proceeds: i64,
    schedule: i64,
    /// `collateral_locked` events.
    locks: i64,
}

impl Books {
    pub(super) fn new(status: &str, paid: bool, locks: i64) -> Self {
        let paid = i64::from(paid);
        Self { status: status.into(), payouts: paid, proceeds: paid * 60000, schedule: paid * 3, locks }
    }
}

impl World {
    pub(super) async fn start() -> Self {
        let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap()).await.unwrap();
        assert_eq!(identity::registry().unwrap(), kyc::test_registry());
        assert!(stellar::contract_id().is_some());
        let rules = policy::active(&pool).await.unwrap();
        let network = Network::start(&pool).await;
        Self { pool, rules, network }
    }

    pub(super) fn ext(&self) -> Extension<PgPool> {
        Extension(self.pool.clone())
    }

    async fn fund(&self, id: Uuid) {
        let (claim, payment) = regression::payment(&self.pool, id, None).await;
        let captured = rails::Captured { payment, rail: "stripe" };
        deposit::credit(&self.pool, id, &claim, captured).await.unwrap();
    }

    /// A member with a confirmed identity the contract vouches for, and ₱2,000.
    pub(super) async fn borrower(&self, seed: u8) -> Member {
        let (doc, person) = (format!("check-doc-{seed}"), format!("check-person-{seed}"));
        let (id, h, _) = kyc::enroll(&self.pool, &doc, &person, seed, 600 + u32::from(seed)).await;
        self.fund(id).await;
        let registry = identity::registry().unwrap();
        let hash = identity::confirmed_member(&self.pool, id, &registry).await.unwrap().unwrap();
        self.network.says(&hash, YES);
        Member { id, h, seed, hash }
    }

    /// Someone who can vouch: their username and session.
    pub(super) async fn guarantor(&self) -> (Uuid, String, HeaderMap) {
        let member = regression::member(&self.pool, "User").await;
        self.fund(member.0).await;
        member
    }

    /// The verification runs out, in the database and on the contract.
    pub(super) async fn expire(&self, m: &Member) {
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

    pub(super) async fn renew(&self, m: &Member) {
        let (doc, person) = (format!("check-doc-{}", m.seed), format!("check-person-{}", m.seed));
        let (attempt, proof) = kyc::renewal(&self.pool, m.id, &m.h, &doc, &person, m.seed).await;
        assert_eq!(kyc::finish(&self.pool, &m.h, &proof).await, StatusCode::ACCEPTED);
        kyc::confirmed(&self.pool, attempt, 900 + u32::from(m.seed)).await;
        self.network.says(&m.hash, YES);
    }

    /// The wallet they enrolled with, and a second one linked to the same member.
    async fn two_wallets(&self, m: &Member) -> [Uuid; 2] {
        sqlx::query("INSERT INTO wallets(user_id,address,source,status) VALUES($1,$2,'user_added','active')")
            .bind(m.id)
            .bind(format!("{}", stellar_strkey::ed25519::PublicKey([m.seed; 32])))
            .execute(&self.pool)
            .await
            .unwrap();
        let wallets: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM wallets WHERE user_id=$1 AND status='active' ORDER BY source")
                .bind(m.id)
                .fetch_all(&self.pool)
                .await
                .unwrap();
        wallets.try_into().unwrap()
    }

    /// `apply_from` the member's only wallet.
    pub(super) async fn apply(
        &self,
        m: &Member,
        product: &str,
        xlm: i64,
        vouching: &[&str],
    ) -> Result<apply::ApplyResponse, (StatusCode, &'static str)> {
        let wallet: Uuid =
            sqlx::query_scalar("SELECT id FROM wallets WHERE user_id=$1 AND status='active'")
                .bind(m.id)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        self.apply_from(wallet, m, product, xlm, vouching).await
    }

    /// ₱600 over three months. `xlm` centavos of it rest on the borrower's
    /// coins, and `vouching` guarantors carry half of it between them.
    async fn apply_from(
        &self,
        wallet: Uuid,
        m: &Member,
        product: &str,
        xlm: i64,
        vouching: &[&str],
    ) -> Result<apply::ApplyResponse, (StatusCode, &'static str)> {
        pricing::agree(RATE).await;
        let params = &self.rules.params;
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
    pub(super) async fn lock(&self, loan: Uuid) -> String {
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

    pub(super) async fn confirm(
        &self,
        m: &Member,
        loan: Uuid,
        hash: &str,
    ) -> Result<&'static str, (StatusCode, &'static str)> {
        let input = Json(from_value(json!({"loan_id": loan, "tx_hash": hash})).unwrap());
        collateral::confirm(self.ext(), m.h.clone(), input).await.map(|r| r.0.status)
    }

    pub(super) async fn accept(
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

    pub(super) async fn books(&self, loan: Uuid) -> Books {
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
    let w = World::start().await;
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

#[tokio::test]
#[ignore = "requires a disposable PLR_TEST_DATABASE_URL, the test registry and vault, and SOROBAN_RPC_URL on this machine"]
async fn a_default_blocks_new_loans_until_it_is_settled() {
    let w = World::start().await;
    let (_, _, admin) = regression::member(&w.pool, "Admin").await;
    let (_, name, _) = w.guarantor().await;
    let m = w.borrower(231).await;
    let [a, b] = w.two_wallets(&m).await;
    // A settled default costs 5 points and borrowing needs 50.
    sqlx::query("UPDATE credit_scores SET score=55 WHERE user_id=$1")
        .bind(m.id)
        .execute(&w.pool)
        .await
        .unwrap();

    // An XLM loan from A, paid out and partly repaid before it defaults.
    let loan = w.apply_from(a, &m, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    let hash = w.lock(loan).await;
    assert_eq!(w.confirm(&m, loan, &hash).await, Ok("active"));
    let (claim, payment) = regression::payment(&w.pool, m.id, Some(loan)).await;
    let paid =
        repay::apply_captured(&w.pool, &w.rules, m.id, loan, &claim, "stripe", &payment).await.unwrap();
    assert_eq!(paid.principal_outstanding, 40000);

    // Every kind of loan, through either wallet, leaving nothing behind.
    let vouching = [name.as_str()];
    let refused = async |status: &str| {
        assert_eq!(w.books(loan).await.status, status);
        let before = w.traces(m.id).await;
        for wallet in [a, b] {
            for (product, xlm, vouching) in [
                ("deposit_backed", 0, &[][..]),
                ("xlm_collateral", 60000, &[]),
                ("guarantor", 0, &vouching),
                ("guarantor", 30000, &vouching),
            ] {
                let answer = w.apply_from(wallet, &m, product, xlm, vouching).await;
                assert_eq!(answer.err(), Some(UNSETTLED), "{status}: {product} {xlm}");
            }
        }
        assert_eq!(w.traces(m.id).await, before);
    };
    let settle = json!({"loan_id": loan, "reason": "synthetic default"});
    let input = Json(from_value(settle.clone()).unwrap());
    let declared = admin::default::declare(w.ext(), admin.clone(), input).await.unwrap().0;
    // Their own deposit covered it all. It still isn't settled.
    assert_eq!(declared.shortfall, 0);
    refused("defaulted").await;
    let input = Json(from_value(settle.clone()).unwrap());
    let reopened = admin::reconcile::reopen(w.ext(), admin.clone(), input).await.unwrap().0;
    assert_eq!(reopened.arrears, 0);
    refused("reconciling").await;

    // Settling it is what lifts the block.
    let input = Json(from_value(settle).unwrap());
    let _ = admin::reconcile::mark_paid(w.ext(), admin, input).await.unwrap();
    assert_eq!(w.books(loan).await.status, "reconciled");
    let next = w.apply_from(b, &m, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    assert_eq!(w.books(next).await, Books::new("pending", false, 0));
    println!(
        "loan-check | 1.2 | partly repaid loan in default, then being settled | every kind of loan refused through both wallets, nothing saved | allowed once settled"
    );
}

#[tokio::test]
#[ignore = "requires a disposable PLR_TEST_DATABASE_URL, the test registry and vault, and SOROBAN_RPC_URL on this machine"]
async fn two_applications_at_once_make_one_loan() {
    let w = World::start().await;
    for (seed, product, xlm) in [(233, "xlm_collateral", 60000), (234, "deposit_backed", 0)] {
        let m = w.borrower(seed).await;
        let [a, b] = w.two_wallets(&m).await;
        // The member's row is held until both applications are waiting for it,
        // so they overlap on every run and not just by luck.
        let mut gate = w.pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
            .bind(m.id)
            .execute(&mut *gate)
            .await
            .unwrap();
        let open = async {
            for _ in 0..500 {
                let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE NOT granted")
                    .fetch_one(&w.pool)
                    .await
                    .unwrap();
                if waiting == 2 {
                    return gate.commit().await.unwrap();
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("both applications should wait for the member's row");
        };
        let (one, two, ()) = tokio::join!(
            w.apply_from(a, &m, product, xlm, &[]),
            w.apply_from(b, &m, product, xlm, &[]),
            open
        );
        let (loan, loser, other) = match (one, two) {
            (Ok(loan), Err(refusal)) => (loan.loan_id, refusal, b),
            (Err(refusal), Ok(loan)) => (loan.loan_id, refusal, a),
            (one, two) => panic!("{product}: one loan expected, got {} and {}", one.is_ok(), two.is_ok()),
        };
        assert_eq!(loser, UNSETTLED, "{product}");

        // One loan, one backing, and one payout where nothing is left to lock.
        // Trying again changes nothing.
        let paid = product == "deposit_backed";
        let made = w.traces(m.id).await;
        assert_eq!(w.apply_from(other, &m, product, xlm, &[]).await.err(), Some(UNSETTLED), "{product}");
        assert_eq!(w.books(loan).await, Books::new(if paid { "active" } else { "pending" }, paid, 0));
        assert_eq!(w.traces(m.id).await, made);
        let (loans, positions, held): (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM loans WHERE borrower_id=$1),
                (SELECT count(*) FROM xlm_collateral WHERE user_id=$1),
                (SELECT coalesce(sum(amount),0)::bigint FROM deposits WHERE user_id=$1 AND badge='collateral')",
        )
        .bind(m.id)
        .fetch_one(&w.pool)
        .await
        .unwrap();
        let hold = domain::required_deposit_collateral(60000, w.rules.params.deposit_ltv_pct);
        assert_eq!((loans, positions, held), if paid { (1, 0, hold) } else { (1, 1, 0) }, "{product}");
    }
    println!(
        "loan-check | 1.2 | two applications at the same moment through two wallets, XLM and deposit | one loan and one backing each | the other refused, and again on a retry"
    );
}
