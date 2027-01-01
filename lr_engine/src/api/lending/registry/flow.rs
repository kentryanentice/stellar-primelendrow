//! Loans with the registry switched on, from the application to the last update,
//! through the same handlers members use. Stellar is played on this machine and
//! the signer runs beside a made-up node (`regression::fixture`).
//!
//! Each check has its own run in scripts/check_integration.sh, like the ones in
//! `identity_check` whose helpers it shares.
use super::*;
use crate::api::lending::{
    admin, cancel, guarantors,
    identity_check::{Books, Member, World},
    loans, payments,
    progress::{ProgressResponse, pay_reserved},
    public, recovery, regression as lending, repay,
};
use axum::{Json, extract::Path, http::HeaderMap};
use identity::Work;
use serde_json::{Value, from_value, json};
use worker::step_with;

mod copies;

const WAITING: (Stage, bool) = (Stage::Waiting, true);

impl World {
    /// Runs the signer until nothing is left to send. The contract refuses
    /// every new update with `code`, if there is one.
    async fn sign(&self, code: Option<i32>) {
        while self.sign_one(code).await == Work::Advanced {}
    }

    async fn sign_one(&self, code: Option<i32>) -> Work {
        let contract = contract().unwrap().unwrap();
        step_with(&self.pool, &contract, regression::fixture(code)).await.unwrap()
    }

    /// What the borrower's page asks while it waits.
    async fn ask(&self, m: &Member, loan: Uuid) -> ProgressResponse {
        let input = Json(from_value(json!({"loan_id": loan})).unwrap());
        progress::progress(self.ext(), m.h.clone(), input).await.unwrap().0
    }

    /// The same, as (where the reservation stands, whether to ask again).
    async fn stage(&self, m: &Member, loan: Uuid) -> (Stage, bool) {
        let answer = self.ask(m, loan).await;
        (answer.reservation.unwrap().state, answer.waiting)
    }

    /// The minute check, for borrowers who have left the page.
    async fn sweep(&self) {
        pay_reserved(&self.pool, &contract().unwrap().unwrap()).await.unwrap();
    }

    async fn cancel(&self, m: &Member, loan: Uuid) {
        let input = Json(from_value(json!({"loan_id": loan})).unwrap());
        let _ = cancel::cancel(self.ext(), m.h.clone(), input).await.unwrap();
    }

    /// A guarantor says no.
    async fn turn_down(&self, loan: Uuid, (id, _, h): &(Uuid, String, HeaderMap)) {
        let invite: Uuid =
            sqlx::query_scalar("SELECT id FROM loan_guarantors WHERE loan_id=$1 AND guarantor_id=$2")
                .bind(loan)
                .bind(id)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        let input = Json(from_value(json!({"invite_id": invite, "accept": false})).unwrap());
        let _ = guarantors::respond(self.ext(), h.clone(), input).await.unwrap();
    }

    /// An administrator asks for what they need to send the loan's XLM home,
    /// with the outcome already recorded in the vault.
    async fn release(&self, admin: &HeaderMap, loan: Uuid) -> Result<(), E> {
        let queued = "SELECT a.id FROM collateral_actions a JOIN xlm_collateral c ON c.id=a.collateral_id
                       WHERE c.loan_id=$1 AND a.action=$2";
        let action = async |name: &str| -> i64 {
            sqlx::query_scalar(queued).bind(loan).bind(name).fetch_one(&self.pool).await.unwrap()
        };
        sqlx::query("UPDATE collateral_actions SET status='done' WHERE id=$1")
            .bind(action("mark_repaid").await)
            .execute(&self.pool)
            .await
            .unwrap();
        let input = Json(from_value(json!({"action_id": action("release").await})).unwrap());
        admin::actions::prepare(self.ext(), admin.clone(), input).await.map(|_| ())
    }

    /// Pays what the loan asks for next. Returns the principal still owed.
    async fn pay(&self, m: &Member, loan: Uuid) -> i64 {
        let (claim, payment) = lending::payment(&self.pool, m.id, Some(loan)).await;
        repay::apply_captured(&self.pool, &self.rules, m.id, loan, &claim, "stripe", &payment)
            .await
            .unwrap()
            .principal_outstanding
    }

    /// An administrator calls the loan in, with ₱100 left for recovery to take,
    /// however many lots it is in. Returns whether the XLM has to be seized next.
    async fn default(&self, admin: &HeaderMap, m: &Member, loan: Uuid) -> bool {
        sqlx::query(
            "UPDATE deposits d SET amount=CASE lot.n WHEN 1 THEN 10001-lot.lots ELSE 1 END
               FROM (SELECT id, row_number() OVER () n, count(*) OVER () lots
                       FROM deposits WHERE user_id=$1 AND badge='available') lot
              WHERE d.id=lot.id",
        )
        .bind(m.id)
        .execute(&self.pool)
        .await
        .unwrap();
        let input = Json(from_value(json!({"loan_id": loan, "reason": "synthetic default"})).unwrap());
        admin::default::declare(self.ext(), admin.clone(), input).await.unwrap().0.awaiting_seizure
    }

    /// The borrower may settle the default. Returns what they have to pay.
    async fn reopen(&self, admin: &HeaderMap, loan: Uuid) -> i64 {
        let input = Json(from_value(json!({"loan_id": loan, "reason": "synthetic default"})).unwrap());
        admin::reconcile::reopen(self.ext(), admin.clone(), input).await.unwrap().0.arrears
    }

    async fn settle(&self, admin: &HeaderMap, loan: Uuid) {
        let input = Json(from_value(json!({"loan_id": loan, "reason": "synthetic default"})).unwrap());
        let _ = admin::reconcile::mark_paid(self.ext(), admin.clone(), input).await.unwrap();
        assert_eq!(self.books(loan).await.status, "reconciled");
    }

    /// Everything the contract is told about a loan, in order, and how far each
    /// update got.
    async fn told(&self, loan: Uuid) -> Vec<String> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT call, state FROM loan_registry_jobs WHERE loan_id=$1 ORDER BY step",
        )
        .bind(loan)
        .fetch_all(&self.pool)
        .await
        .unwrap();
        let mut told = Vec::new();
        for (call, state) in rows {
            let action = serde_json::from_str::<Call>(&call).unwrap().action;
            let said = match &action {
                Action::ReducePrincipal { outstanding, amount } => format!(" {amount} of {outstanding}"),
                Action::Settle { unsettled, amount } => format!(" {amount} of {unsettled}"),
                Action::Reopen { unsettled } => format!(" {unsettled}"),
                _ => String::new(),
            };
            told.push(format!("{}{said} {state}", action.name()));
        }
        told
    }

    /// Money of this member frozen for a loan, and XLM movements queued for it.
    async fn frozen(&self, loan: Uuid) -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT coalesce(sum(amount),0)::bigint FROM deposits
                      WHERE backing_loan=$1 AND badge IN ('collateral','pledged')),
                (SELECT count(*) FROM collateral_actions a JOIN xlm_collateral c ON c.id=a.collateral_id
                  WHERE c.loan_id=$1)",
        )
        .bind(loan)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// The loan as its borrower's list shows it.
    async fn shown(&self, m: &Member, loan: Uuid) -> Value {
        let page = Json(from_value(json!({"page": 1})).unwrap());
        let list = loans::history(self.ext(), m.h.clone(), page).await.unwrap().0;
        let found = list.items.iter().find(|l| l.id == loan).unwrap();
        serde_json::to_value(found).unwrap()
    }

    /// The link to Stellar in its borrower's list, or null. Operations has the
    /// same one. The public page gets the contract address alone.
    async fn recorded(&self, admin: &HeaderMap, m: &Member, loan: Uuid) -> Value {
        let link = self.shown(m, loan).await["recorded"].take();
        let mut page = 1;
        let listed = loop {
            let input = Json(from_value(json!({"page": page})).unwrap());
            let list = admin::loans::list(self.ext(), admin.clone(), input).await.unwrap().0;
            if let Some(found) = list.items.iter().find(|l| l.id == loan) {
                break serde_json::to_value(found).unwrap()["recorded"].take();
            }
            assert!(page < list.total_pages);
            page += 1;
        };
        assert_eq!(listed, link);
        let shared = public::detail(self.ext(), Path(loan)).await.unwrap().0;
        assert_eq!(shared.loan_registry_contract_id.as_deref(), link["contract_id"].as_str());
        if let Some(hash) = link["tx_hash"].as_str() {
            assert!(!serde_json::to_string(&shared).unwrap().contains(hash));
        }
        link
    }

    /// The same, as it should be once the contract has the loan.
    async fn link(&self, loan: Uuid) -> Value {
        let (contract_id, tx_hash): (String, String) = sqlx::query_as(
            "SELECT contract_id, tx_hash FROM loan_registry_jobs WHERE loan_id=$1 AND step=0 AND state='confirmed'",
        )
        .bind(loan)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        assert_eq!((Some(&contract_id), tx_hash.len()), (contract().unwrap().as_ref(), 64));
        json!({"contract_id": contract_id, "tx_hash": tx_hash})
    }

    /// The links to Stellar in the borrower's payment history, oldest payment
    /// first, with null for one that has none. The public record must match
    /// each repayment without exposing internal payment IDs.
    async fn payments(&self, m: &Member, loan: Uuid) -> Vec<Value> {
        let page = Json(from_value(json!({"page": 1})).unwrap());
        let list = payments::list(self.ext(), m.h.clone(), page).await.unwrap().0;
        let links: Vec<Value> = list
            .items
            .iter()
            .rev()
            .filter(|p| p.loan_id == loan)
            .map(|p| serde_json::to_value(p).unwrap()["recorded"].take())
            .collect();
        let shared = public::detail(self.ext(), Path(loan)).await.unwrap().0;
        assert_eq!(shared.payments.len(), links.len());
        for (payment, link) in shared.payments.iter().zip(&links) {
            let view = serde_json::to_value(payment).unwrap();
            assert_eq!(&view["recorded"], link);
            assert!(view.get("id").is_none());
            assert!(view.get("rail_ref").is_none());
        }
        links
    }

    /// The same, as it should be once the contract has the updates at `steps`.
    async fn sent_as(&self, loan: Uuid, steps: &[i32]) -> Vec<Value> {
        let hashes: Vec<String> = sqlx::query_scalar(
            "SELECT tx_hash FROM loan_registry_jobs WHERE loan_id=$1 AND step=ANY($2) AND state='confirmed'
              ORDER BY step",
        )
        .bind(loan)
        .bind(steps)
        .fetch_all(&self.pool)
        .await
        .unwrap();
        assert_eq!(hashes.len(), steps.len());
        let contract_id = contract().unwrap().unwrap();
        hashes.iter().map(|hash| json!({"contract_id": contract_id, "tx_hash": hash})).collect()
    }
}

/// A payment the contract hasn't been told about yet.
fn unsent() -> Value {
    json!({"contract_id": contract().unwrap().unwrap(), "tx_hash": null})
}

#[tokio::test]
#[ignore = "requires a disposable PLR_TEST_DATABASE_URL, the test registries and vault, Node, and SOROBAN_RPC_URL on this machine"]
async fn a_new_loan_waits_for_the_loan_registry() {
    let w = World::start().await;
    let (_, _, admin) = lending::member(&w.pool, "Admin").await;
    let (one, two) = (w.guarantor().await, w.guarantor().await);
    let names = [one.1.as_str(), two.1.as_str()];
    let pending = |locks| Books::new("pending", false, locks);
    let paid = |locks| Books::new("active", true, locks);

    // Deposit: taken, held, and not paid until the contract has it.
    // The signer is woken at once.
    let a = w.borrower(219).await;
    let mut bell = sqlx::postgres::PgListener::connect_with(&w.pool).await.unwrap();
    bell.listen("plr_identity_ready").await.unwrap();
    let made = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), bell.recv()).await.unwrap().unwrap();
    drop(bell);
    let loan = made.loan_id;
    assert_eq!((made.status, made.reservation), ("pending", Some(Reservation::WAITING)));
    assert!(w.frozen(loan).await.0 > 60000);
    w.sweep().await;
    assert_eq!((w.stage(&a, loan).await, w.books(loan).await), (WAITING, pending(0)));
    assert_eq!(w.shown(&a, loan).await["reservation"], json!({"state": "waiting"}));
    // Sent and not confirmed is still not a yes.
    assert_eq!(w.sign_one(None).await, Work::Advanced);
    w.sweep().await;
    assert_eq!((w.stage(&a, loan).await, w.books(loan).await), (WAITING, pending(0)));
    assert_eq!(w.recorded(&admin, &a, loan).await, Value::Null);
    assert_eq!(w.sign_one(None).await, Work::Advanced);
    let answer = w.ask(&a, loan).await;
    assert_eq!((answer.status.as_str(), answer.waiting, answer.message), ("active", false, None));
    // Asking again, or the minute check, doesn't pay again.
    w.ask(&a, loan).await;
    w.sweep().await;
    assert_eq!(w.books(loan).await, paid(0));
    assert_eq!(w.told(loan).await, ["reserve confirmed", "activate queued"]);
    assert_eq!(w.shown(&a, loan).await["reservation"], json!({"state": "reserved"}));
    assert_eq!(w.recorded(&admin, &a, loan).await, w.link(loan).await);

    // XLM, in the usual order: reserved, locked, paid by the confirmation.
    let b = w.borrower(191).await;
    let loan = w.apply(&b, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    w.sign(None).await;
    assert_eq!(w.stage(&b, loan).await, (Stage::Reserved, false));
    assert_eq!(w.books(loan).await, pending(0));
    let hash = w.lock(loan).await;
    assert_eq!(w.confirm(&b, loan, &hash).await, Ok("active"));
    assert_eq!(w.books(loan).await, paid(1));
    // The contract has to see the coins before anybody can take them out, even
    // when the loan is already repaid.
    for left in [40000, 20000, 0] {
        assert_eq!(w.pay(&b, loan).await, left);
    }
    let (code, words) = w.release(&admin, loan).await.unwrap_err();
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(words.starts_with("This loan is still being recorded on Stellar"));
    w.sign(None).await;
    assert_eq!(w.release(&admin, loan).await, Ok(()));

    // The confirmation from Stellar comes last: after the XLM of one borrower
    // and the pledges of another. Nobody is left to pay them out, so the page
    // does it for the first and the minute check for the second.
    let c = w.borrower(192).await;
    let early = w.apply(&c, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    let hash = w.lock(early).await;
    assert_eq!(w.confirm(&c, early, &hash).await, Ok("pending"));
    let d = w.borrower(193).await;
    let vouched = w.apply(&d, "guarantor", 0, &names).await.unwrap().loan_id;
    for guarantor in [&one, &two] {
        assert_eq!(w.accept(vouched, guarantor).await, Ok("pending".into()));
    }
    assert_eq!(w.frozen(vouched).await.0, 60000);
    assert_eq!((w.books(early).await, w.books(vouched).await), (pending(1), pending(0)));
    w.sign(None).await;
    assert_eq!(w.ask(&c, early).await.status, "active");
    assert_eq!((w.books(early).await, w.books(vouched).await), (paid(1), pending(0)));
    w.sweep().await;
    assert_eq!(w.books(vouched).await, paid(0));

    // Verification runs out while the loan waits: nothing is paid, the page is
    // told why, and renewing is enough.
    let e = w.borrower(194).await;
    let late = w.apply(&e, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    w.sign(None).await;
    w.expire(&e).await;
    for _ in 0..2 {
        w.sweep().await;
        let answer = w.ask(&e, late).await;
        assert_eq!((answer.status.as_str(), answer.waiting), ("pending", true));
        assert!(answer.message.unwrap().starts_with("Your verification has expired"));
    }
    assert_eq!(w.books(late).await, pending(0));
    w.renew(&e).await;
    // After a day only the borrower themself sets it off.
    sqlx::query("UPDATE loans SET created_at=created_at-86401 WHERE id=$1")
        .bind(late)
        .execute(&w.pool)
        .await
        .unwrap();
    w.sweep().await;
    assert_eq!(w.books(late).await, pending(0));
    assert_eq!(w.ask(&e, late).await.status, "active");
    assert_eq!(w.books(late).await, paid(0));

    // Nobody else can ask about it, and the identity contract was never asked
    // with a database transaction open.
    let input = Json(from_value(json!({"loan_id": late})).unwrap());
    let stranger = progress::progress(w.ext(), a.h.clone(), input).await;
    assert_eq!(stranger.err().unwrap().0, StatusCode::NOT_FOUND);
    assert_eq!(w.network.held(), 0);

    // Two applications at once, then everything that can pay at once.
    let f = w.borrower(195).await;
    let (x, y) =
        tokio::join!(w.apply(&f, "deposit_backed", 0, &[]), w.apply(&f, "deposit_backed", 0, &[]));
    let loan = match (x, y) {
        (Ok(made), Err(no)) | (Err(no), Ok(made)) if no.0 == StatusCode::CONFLICT => made.loan_id,
        (x, y) => panic!("one loan expected, got {} and {}", x.is_ok(), y.is_ok()),
    };
    w.sign(None).await;
    let (x, y, (), ()) = tokio::join!(w.ask(&f, loan), w.ask(&f, loan), w.sweep(), w.sweep());
    for answer in [x, y] {
        assert_eq!((answer.status.as_str(), answer.waiting, answer.message), ("active", false, None));
    }
    assert_eq!(w.books(loan).await, paid(0));
    w.sign(None).await;
    assert_eq!(w.told(loan).await, ["reserve confirmed", "activate confirmed"]);
    println!(
        "loan-check | registry | deposit, XLM and guarantor loans | nothing paid before the contract took them, then paid once by the page, the lock, or the minute check | expired while waiting: paid after renewing"
    );
}

#[tokio::test]
#[ignore = "requires a disposable PLR_TEST_DATABASE_URL, the test registries and vault, Node, and SOROBAN_RPC_URL on this machine"]
async fn a_refused_or_cancelled_loan_gives_everything_back() {
    let w = World::start().await;
    let one = w.guarantor().await;
    let names = [one.1.as_str()];

    // Refused: the application ends, and what it held is free again. A deposit,
    // XLM that was locked too early, and a pledge beside XLM not locked yet.
    let a = w.borrower(225).await;
    let b = w.borrower(226).await;
    let c = w.borrower(227).await;
    let deposit = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    let xlm = w.apply(&b, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    let hash = w.lock(xlm).await;
    assert_eq!(w.confirm(&b, xlm, &hash).await, Ok("pending"));
    let mixed = w.apply(&c, "guarantor", 30000, &names).await.unwrap().loan_id;
    assert_eq!(w.accept(mixed, &one).await, Ok("pending".into()));
    w.sign(Some(10)).await;
    for (m, loan, locks) in [(&a, deposit, 0), (&b, xlm, 1), (&c, mixed, 0)] {
        w.sweep().await;
        let answer = w.ask(m, loan).await;
        assert_eq!((answer.status.as_str(), answer.waiting), ("declined", false));
        let reservation = answer.reservation.unwrap();
        assert_eq!(reservation.state, Stage::Refused);
        assert!(reservation.message.unwrap().starts_with("XLM was locked under this loan"));
        assert_eq!(w.books(loan).await, Books::new("declined", false, locks));
        // XLM in the vault goes back; coins that never moved need nothing.
        assert_eq!(w.frozen(loan).await, (0, locks * 2));
        assert_eq!(w.told(loan).await, ["reserve refused"]);
        let events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ledger_events WHERE loan_id=$1 AND kind='loan_refused_by_registry'
                AND payload->>'refusal'='10'",
        )
        .bind(loan)
        .fetch_one(&w.pool)
        .await
        .unwrap();
        assert_eq!(events, 1);
    }
    let left: (String, String) = sqlx::query_as(
        "SELECT (SELECT status FROM xlm_collateral WHERE loan_id=$1),
            (SELECT status FROM loan_guarantors WHERE loan_id=$1)",
    )
    .bind(mixed)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!(left, ("cancelled".into(), "released".into()));

    // Cancelled while the reservation is on its way. The contract hears both, in
    // order, and a confirmation that comes afterwards pays nothing.
    let again = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    assert_eq!(w.sign_one(None).await, Work::Advanced);
    w.cancel(&a, again).await;
    assert_eq!(w.told(again).await, ["reserve prepared", "cancel queued"]);
    assert_eq!(w.frozen(again).await, (0, 0));

    // Their next loan isn't sent before that one is over on the contract too.
    let next = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    assert_eq!(w.sign_one(None).await, Work::Advanced);
    let hold = async |until: i64| {
        sqlx::query("UPDATE loan_registry_jobs SET retry_at=$2 WHERE loan_id=$1 AND state='queued'")
            .bind(again)
            .bind(until)
            .execute(&w.pool)
            .await
            .unwrap();
    };
    hold(2_100_000_000).await;
    assert_eq!(w.sign_one(None).await, Work::Idle);
    assert_eq!(w.told(next).await, ["reserve queued"]);
    hold(0).await;
    w.sign(None).await;
    w.sweep().await;
    assert_eq!(w.told(again).await, ["reserve confirmed", "cancel confirmed"]);
    assert_eq!(w.books(again).await, Books::new("cancelled", false, 0));
    assert_eq!(w.books(next).await, Books::new("active", true, 0));

    // Cancelled first, refused after: it stays the borrower's own decision.
    let mine = w.apply(&c, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    w.sign_one(None).await;
    w.sign_one(None).await;
    w.cancel(&c, mine).await;
    let last = w.apply(&c, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    w.sign(None).await;
    w.cancel(&c, last).await;
    w.sign(None).await;
    let fresh = w.apply(&c, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    w.cancel(&c, fresh).await;
    w.sign(Some(7)).await;
    assert_eq!(w.told(fresh).await, ["reserve refused", "cancel dropped"]);
    assert_eq!(w.books(fresh).await, Books::new("cancelled", false, 0));

    // A guarantor's no ends the application here and on the contract.
    let unwanted = w.apply(&c, "guarantor", 0, &names).await.unwrap().loan_id;
    w.turn_down(unwanted, &one).await;
    w.sign(None).await;
    assert_eq!(w.told(unwanted).await, ["reserve confirmed", "decline confirmed"]);
    assert_eq!(w.books(unwanted).await, Books::new("declined", false, 0));

    // An application from before the registry was never sent. It isn't paid out,
    // and its borrower is told to make a new one.
    let old = w.apply(&b, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    sqlx::query("DELETE FROM loan_registry_jobs WHERE loan_id=$1")
        .bind(old)
        .execute(&w.pool)
        .await
        .unwrap();
    w.sweep().await;
    assert_eq!(w.stage(&b, old).await, (Stage::Missing, false));
    assert_eq!(w.books(old).await, Books::new("pending", false, 0));
    w.cancel(&b, old).await;
    assert!(w.told(old).await.is_empty());
    assert_eq!(w.frozen(old).await, (0, 0));
    println!(
        "loan-check | registry | refused, cancelled while waiting, or older than the registry | nothing paid, deposits and pledges free, locked XLM queued to go back | the next loan waits for the last one"
    );
}

#[tokio::test]
#[ignore = "requires a disposable PLR_TEST_DATABASE_URL, the test registries and vault, Node, and SOROBAN_RPC_URL on this machine"]
async fn the_loan_registry_hears_every_step_of_a_loan() {
    let w = World::start().await;
    let (_, _, admin) = lending::member(&w.pool, "Admin").await;
    let one = w.guarantor().await;

    // Repaid while Stellar is down: no payment waits, and all of it is kept.
    let a = w.borrower(228).await;
    let repaid = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    w.sign(None).await;
    w.ask(&a, repaid).await;
    for left in [40000, 20000, 0] {
        assert_eq!(w.pay(&a, repaid).await, left);
    }
    assert_eq!(w.books(repaid).await.status, "closed");
    assert_eq!(
        w.told(repaid).await,
        [
            "reserve confirmed",
            "activate queued",
            "reduce_principal 20000 of 60000 queued",
            "reduce_principal 20000 of 40000 queued",
            "reduce_principal 20000 of 20000 queued",
            "close queued",
        ]
    );
    assert_eq!(w.payments(&a, repaid).await, [unsent(), unsent(), unsent()]);

    // What the contract is told is what the engine saved.
    let calls: Vec<String> =
        sqlx::query_scalar("SELECT call FROM loan_registry_jobs WHERE loan_id=$1 ORDER BY step")
            .bind(repaid)
            .fetch_all(&w.pool)
            .await
            .unwrap();
    let action = |n: usize| serde_json::from_str::<Call>(&calls[n]).unwrap().action;
    let (rate_bps, policy_version, disbursed_at, closed_at): (i32, i64, i64, i64) = sqlx::query_as(
        "SELECT rate_bps,policy_version,disbursed_at,closed_at FROM loans WHERE id=$1",
    )
    .bind(repaid)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    let product = "deposit_backed".to_owned();
    assert_eq!(
        [action(0), action(1), action(5)],
        [
            Action::Reserve {
                member_hash: a.hash.iter().map(|byte| format!("{byte:02x}")).collect(),
                terms: Terms { product, principal: 60000, rate_bps, term_months: 3, policy_version },
                collateral: None,
            },
            Action::Activate { disbursed_at },
            Action::Close { closed_at },
        ]
    );

    // The next loan follows once the contract has the last of that.
    let next = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    w.sign(None).await;
    assert!(w.told(repaid).await.iter().all(|update| update.ends_with(" confirmed")));
    // Three equal payments, each with its own transaction.
    assert_eq!(w.payments(&a, repaid).await, w.sent_as(repaid, &[2, 3, 4]).await);
    assert_eq!(w.ask(&a, next).await.status, "active");

    // An update the contract refuses stays for a person to look at. It doesn't
    // hold up the member's payments or, for ever, their next application: the
    // contract itself answers that one.
    assert_eq!(w.pay(&a, next).await, 40000);
    w.sign(Some(21)).await;
    assert_eq!((w.pay(&a, next).await, w.pay(&a, next).await), (20000, 0));
    assert_eq!(w.told(next).await[1], "activate refused");
    // Nothing behind it will be sent, so no payment is shown as waiting.
    assert_eq!(w.payments(&a, next).await, [Value::Null, Value::Null, Value::Null]);
    assert_eq!(w.books(next).await.status, "closed");
    let third = w.apply(&a, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    w.sign(Some(7)).await;
    assert_eq!(w.told(third).await, ["reserve refused"]);
    assert_eq!(w.books(third).await, Books::new("declined", false, 0));

    // A default that takes every source in turn: the borrower's deposit, their
    // XLM, then the guarantor, who is paid back when it is settled.
    let b = w.borrower(229).await;
    let loan = w.apply(&b, "guarantor", 30000, &[one.1.as_str()]).await.unwrap().loan_id;
    w.sign(None).await;
    let hash = w.lock(loan).await;
    assert_eq!(w.confirm(&b, loan, &hash).await, Ok("pending"));
    assert_eq!(w.accept(loan, &one).await, Ok("active".into()));
    assert_eq!(w.pay(&b, loan).await, 40000);
    assert!(w.default(&admin, &b, loan).await);
    let mut tx = w.pool.begin().await.unwrap();
    let actor: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE role='Admin' LIMIT 1")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    recovery::record_seizure(&mut tx, loan, b.id, 1, 18000, actor).await.unwrap();
    sqlx::query("UPDATE xlm_collateral SET status='seized' WHERE loan_id=$1")
        .bind(loan)
        .execute(&mut *tx)
        .await
        .unwrap();
    recovery::advance(&mut tx, loan, actor).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(w.reopen(&admin, loan).await, 12000);
    w.pay(&b, loan).await;
    w.settle(&admin, loan).await;
    w.sign(None).await;
    assert_eq!(
        w.told(loan).await,
        [
            "reserve confirmed",
            "activate confirmed",
            "reduce_principal 20000 of 60000 confirmed",
            "mark_defaulted confirmed",
            "reduce_principal 10000 of 40000 confirmed",
            "reduce_principal 18000 of 30000 confirmed",
            "reduce_principal 12000 of 12000 confirmed",
            "reopen 12000 confirmed",
            "settle 12000 of 12000 confirmed",
            "reconcile confirmed",
        ]
    );
    // What recovery took in between wasn't a payment of theirs.
    assert_eq!(w.payments(&b, loan).await, w.sent_as(loan, &[2, 8]).await);
    println!(
        "loan-check | registry | repaid with Stellar down, and a default covered by the borrower, their XLM and a guarantor, then settled | every balance told in order | payments never waited"
    );
}
