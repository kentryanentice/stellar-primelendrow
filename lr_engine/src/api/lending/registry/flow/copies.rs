//! Loans from before the contract, copied into it by `lr_engine loan-import`:
//! what is copied, what is left out, and whether the comparison sees it when a
//! copy isn't the same. It counts every loan there is, so it needs a database of
//! its own.
use super::*;
use crate::{
    api::kyc::regression as kyc,
    infra::stellar::stand_in::{map, variant},
};
use import::{reading, run};
use stellar_xdr::ScVal;

/// A loan the way the contract returns it.
fn on_chain(loan: &Record) -> ScVal {
    let date = |at: Option<i64>| at.map_or(ScVal::Void, |at| ScVal::U64(at.try_into().unwrap()));
    let money = |centavos: i64| ScVal::from(i128::from(centavos));
    let address = |text: &str| ScVal::Address(text.parse().unwrap());
    let small = |n: i32| ScVal::U32(n.try_into().unwrap());
    let kind = match loan.terms.product.as_str() {
        "deposit_backed" => "DepositBacked",
        "xlm_collateral" => "XlmCollateral",
        _ => "Guarantor",
    };
    let collateral = match &loan.collateral {
        None => variant("None", vec![]),
        Some(at) => {
            let at = map(vec![("vault", address(&at.vault)), ("wallet", address(&at.wallet))]);
            variant("Xlm", vec![at])
        }
    };
    let mut status = loan.status.clone();
    status[..1].make_ascii_uppercase();
    let member = (0..32).map(|n| u8::from_str_radix(&loan.member_hash[2 * n..2 * n + 2], 16).unwrap());
    map(vec![
        ("closed_at", date(loan.closed_at)),
        ("collateral", collateral),
        ("created_at", date(Some(loan.created_at))),
        ("defaulted_at", date(loan.defaulted_at)),
        ("disbursed_at", date(loan.disbursed_at)),
        ("imported_at", date(Some(1_800_000_000))),
        ("member_hash", ScVal::Bytes(member.collect::<Vec<u8>>().try_into().unwrap())),
        ("principal_outstanding", money(loan.principal_outstanding)),
        ("status", variant(&status, vec![])),
        (
            "terms",
            map(vec![
                ("policy_version", date(Some(loan.terms.policy_version))),
                ("principal", money(loan.terms.principal)),
                ("product", variant(kind, vec![])),
                ("rate_bps", small(loan.terms.rate_bps)),
                ("term_months", small(loan.terms.term_months.into())),
            ]),
        ),
        ("unsettled", money(loan.unsettled)),
        ("updated_at", date(Some(1_800_000_000))),
    ])
}

/// One change to every field, in the order the comparison prints them.
fn changes(loan: &Record) -> Vec<(&'static str, Record)> {
    let changed = |change: &dyn Fn(&mut Record)| {
        let mut loan = loan.clone();
        change(&mut loan);
        loan
    };
    let xlm = |change: &dyn Fn(&mut XlmLock)| changed(&|l| change(l.collateral.as_mut().unwrap()));
    vec![
        ("Member hash", changed(&|l| l.member_hash.replace_range(20..22, "00"))),
        ("Kind of loan", changed(&|l| l.terms.product = "guarantor".into())),
        ("Principal", changed(&|l| l.terms.principal += 1)),
        ("Rate per month", changed(&|l| l.terms.rate_bps += 1)),
        ("Months", changed(&|l| l.terms.term_months += 1)),
        ("Rules version", changed(&|l| l.terms.policy_version += 1)),
        ("Vault", xlm(&|at| at.vault = kyc::test_registry())),
        ("Wallet", xlm(&|at| at.wallet = format!("{}", stellar_strkey::ed25519::PublicKey([9; 32])))),
        ("Applied", changed(&|l| l.created_at += 1)),
        ("Paid out", changed(&|l| l.disbursed_at = l.disbursed_at.map(|at| at + 1))),
        ("Status", changed(&|l| l.status = "active".into())),
        ("Still owed", changed(&|l| l.principal_outstanding -= 1)),
        ("Left to settle", changed(&|l| l.unsettled += 1)),
        ("Defaulted", changed(&|l| l.defaulted_at = None)),
        ("Finished", changed(&|l| l.closed_at = Some(1_800_000_000))),
    ]
}

impl World {
    async fn command(&self, line: &str) -> (String, i32) {
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        let (report, status) = run(&self.pool, &args).await;
        println!("--- loan-import {line} -> {status}\n{report}");
        (report, status)
    }

    /// A row in `loans` as an older engine could have left it.
    async fn old(&self, borrower: Uuid, hash: Option<&[u8]>, status: &str, paid: Option<i64>) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO loans(borrower_id,member_hash,product,principal,rate_bps,term_months,policy_version,
                status,principal_outstanding,disbursed_at,defaulted_at,closed_at)
             VALUES($1,$2,'deposit_backed',60000,200,3,$3,$4,CASE WHEN $4='closed' THEN 0 ELSE 60000 END,$5,
                CASE WHEN $4='defaulted' THEN 1700000100 END,CASE WHEN $4='closed' THEN 1700000200 END)
             RETURNING id",
        )
        .bind(borrower)
        .bind(hash)
        .bind(self.rules.id)
        .bind(status)
        .bind(paid)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// XLM on record for such a loan.
    async fn coins(&self, m: &Member, loan: Uuid, status: &str, wallet: &str) {
        sqlx::query(
            "INSERT INTO xlm_collateral(loan_id,user_id,wallet_address,required_stroops,locked_stroops,status,
                principal_centavos,contract_id)
             VALUES($1,$2,$3,1,CASE WHEN $4='locked' THEN 1 ELSE 0 END,$4,60000,$5)",
        )
        .bind(loan)
        .bind(m.id)
        .bind(wallet)
        .bind(status)
        .bind(kyc::test_registry())
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// Paid out while the registry didn't exist yet.
    async fn before_the_contract(&self) {
        sqlx::query("DELETE FROM loan_registry_jobs").execute(&self.pool).await.unwrap();
    }

    /// Everything a copy must not touch, and the queue.
    async fn everything(&self) -> (String, i64) {
        sqlx::query_as(
            "SELECT md5(string_agg(x,'|' ORDER BY x)), (SELECT count(*) FROM loan_registry_jobs) FROM (
                SELECT l::text x FROM loans l UNION ALL SELECT c::text FROM xlm_collateral c
                UNION ALL SELECT d::text FROM deposits d UNION ALL SELECT r::text FROM loan_recoveries r
                UNION ALL SELECT e::text FROM ledger_events e UNION ALL SELECT s::text FROM loan_schedule s
                UNION ALL SELECT g::text FROM loan_guarantors g) t",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// The loan as it was when it was queued.
    async fn sent(&self, loan: Uuid) -> Record {
        let call: String =
            sqlx::query_scalar("SELECT call FROM loan_registry_jobs WHERE loan_id=$1 AND step=0")
                .bind(loan)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        match serde_json::from_str::<Call>(&call).unwrap().action {
            Action::ImportLoan(record) => record,
            other => panic!("expected a copy, got {}", other.name()),
        }
    }

    async fn sql(&self, change: &str, loan: Uuid) {
        let changed = sqlx::query(change).bind(loan).execute(&self.pool).await.unwrap();
        assert_eq!(changed.rows_affected(), 1, "{change}");
    }
}

#[tokio::test]
#[ignore = "requires an empty, disposable PLR_TEST_DATABASE_URL of its own, the test registries and vault, Node, and SOROBAN_RPC_URL on this machine"]
async fn old_loans_are_copied_as_they_stand_and_compared() {
    let w = World::start().await;
    let (_, _, admin) = lending::member(&w.pool, "Admin").await;
    let one = w.guarantor().await;
    let hex = |m: &Member| m.hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let settings = |open, imported| w.network.settings(&kyc::test_registry(), open, imported);
    settings(false, 0);

    // Three that can be copied. One being repaid, with its XLM locked.
    let a = w.borrower(232).await;
    let repaying = w.apply(&a, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    // One in default, whose XLM isn't seized yet.
    let b = w.borrower(235).await;
    let defaulted = w.apply(&b, "xlm_collateral", 60000, &[]).await.unwrap().loan_id;
    w.sign(None).await;
    for (m, loan) in [(&a, repaying), (&b, defaulted)] {
        let hash = w.lock(loan).await;
        assert_eq!(w.confirm(m, loan, &hash).await, Ok("active"));
    }
    assert_eq!(w.pay(&a, repaying).await, 40000);
    assert!(w.default(&admin, &b, defaulted).await);
    // The end of a recovery is saved like the end of a loan, and isn't one.
    w.sql("UPDATE loans SET closed_at=1700000300 WHERE id=$1", defaulted).await;
    // One reopened: the guarantor is still short of what they covered.
    let c = w.borrower(236).await;
    let settling = w.apply(&c, "guarantor", 0, &[one.1.as_str()]).await.unwrap().loan_id;
    w.sign(None).await;
    assert_eq!(w.accept(settling, &one).await, Ok("active".into()));
    assert!(!w.default(&admin, &c, settling).await);
    assert_eq!(w.reopen(&admin, settling).await, 20000);

    // Eight that can't: not paid out yet, no identity, two for one member (both),
    // two members with one wallet (both), no payout date (and XLM that was never
    // locked), and a finished one with its XLM still in the vault.
    let d = w.borrower(237).await;
    let pending = w.apply(&d, "deposit_backed", 0, &[]).await.unwrap().loan_id;
    let (stranger, ..) = lending::member(&w.pool, "User").await;
    let unnamed = w.old(stranger, None, "active", Some(1_700_000_000)).await;
    let e = w.borrower(238).await;
    let first = w.old(e.id, Some(&e.hash), "defaulted", Some(1_700_000_000)).await;
    let second = w.old(e.id, Some(&e.hash), "active", Some(1_700_000_000)).await;
    let (f, g, h) = (w.borrower(239).await, w.borrower(240).await, w.borrower(241).await);
    let undated = w.old(f.id, Some(&f.hash), "active", None).await;
    let shared = [
        w.old(g.id, Some(&g.hash), "active", Some(1_700_000_000)).await,
        w.old(h.id, Some(&h.hash), "active", Some(1_700_000_000)).await,
    ];
    for loan in [undated, shared[0], shared[1]] {
        w.sql("UPDATE loans SET product='guarantor' WHERE id=$1", loan).await;
    }
    let finished = w.old(e.id, Some(&e.hash), "closed", Some(1_700_000_000)).await;
    let wallet = |n| format!("{}", stellar_strkey::ed25519::PublicKey([n; 32]));
    w.coins(&f, undated, "pending", &wallet(1)).await;
    w.coins(&g, shared[0], "locked", &wallet(2)).await;
    w.coins(&h, shared[1], "locked", &wallet(2)).await;
    w.coins(&e, finished, "locked", &wallet(3)).await;
    w.before_the_contract().await;

    // The preview says all that and changes nothing.
    let before = w.everything().await;
    assert_eq!(before.1, 0);
    let (report, status) = w.command("").await;
    assert_eq!((status, w.everything().await), (0, before.clone()));
    let mut tx = reading(&w.pool).await.unwrap();
    assert!(sqlx::query("DELETE FROM loan_registry_jobs").execute(&mut *tx).await.is_err());
    tx.rollback().await.unwrap();
    let (copied, rest) = report.split_once("Can't be copied: 7").unwrap();
    assert!(copied.contains("To copy: 3\n"));
    for (loan, words) in [
        (repaying, "xlm_collateral  active       ₱400.00 still owed of ₱600.00"),
        (defaulted, "xlm_collateral  defaulted    ₱500.00 still owed of ₱600.00"),
        (settling, "guarantor       reconciling  ₱200.00 left to settle of ₱600.00"),
    ] {
        assert!(copied.contains(&format!("{loan}  {words}\n")), "{words}");
    }
    let twice = "Its borrower has another loan that isn't over";
    let both = "Its wallet also backs another member's loan";
    for (loan, why) in [
        (shared[0], both),
        (shared[1], both),
        (pending, "Not paid out yet"),
        (unnamed, "Its borrower has no identity hash"),
        (first, twice),
        (second, twice),
        (undated, "Its dates don't fit"),
    ] {
        let said = rest.split_once(&loan.to_string()).unwrap().1.lines().nth(1).unwrap();
        assert!(said.trim().starts_with(why), "{said}");
    }
    assert!(!report.contains(&finished.to_string()));
    assert!(rest.contains("Finished loans with XLM still in the vault: 1."));
    assert!(rest.ends_with("To queue them: loan-import queue 3\n"));

    // Nothing is queued on a wrong number, a command that isn't one, a contract
    // that is open or isn't this one, a node that doesn't answer, or a machine
    // with another secret than the signer's.
    for (line, status) in [("queue 2", 1), ("queue", 2), ("queue three", 2), ("Compare", 2), ("queue 3 now", 2)] {
        assert_eq!(w.command(line).await.1, status, "{line}");
    }
    settings(true, 0);
    assert!(w.command("queue 3").await.0.contains("The contract is open already"));
    w.network.settings(&contract().unwrap().unwrap(), false, 0);
    assert!(w.command("queue 3").await.0.contains("a different credit identity contract"));
    settings(false, 0);
    let other_seal = "UPDATE identity_registry_jobs SET receipt_mac=reverse(receipt_mac)
        WHERE state='confirmed' AND ledger=(SELECT max(ledger) FROM identity_registry_jobs)";
    for right in [false, true] {
        sqlx::query(other_seal).execute(&w.pool).await.unwrap();
        if !right {
            let (report, status) = w.command("queue 3").await;
            assert!(status == 2 && report.contains("KYC_HASH_SECRET isn't the one"));
        }
    }
    assert_eq!(w.everything().await, before);

    // Queued, and a payment before any of it is sent goes behind the copy.
    assert_eq!(w.command("queue 3").await.1, 0);
    assert_eq!(w.everything().await, (before.0, 3));
    assert_eq!(w.pay(&a, repaying).await, 20000);
    assert_eq!(
        w.told(repaying).await,
        ["import_loan queued", "reduce_principal 20000 of 40000 queued"]
    );
    // The payment from before the copy is part of its balance, not an update.
    assert_eq!(w.payments(&a, repaying).await, [Value::Null, unsent()]);
    let copy = w.sent(repaying).await;
    // A second time there is nothing left to queue.
    assert_eq!(w.command("queue 3").await.1, 1);
    assert_eq!(w.everything().await.1, 4);

    // What the contract is told is what the engine saved.
    let (rate_bps, policy_version, created_at, disbursed_at, vault, wallet): (i32, i64, i64, i64, String, String) =
        sqlx::query_as(
            "SELECT l.rate_bps,l.policy_version,l.created_at,l.disbursed_at,c.contract_id,c.wallet_address
               FROM loans l JOIN xlm_collateral c ON c.loan_id=l.id WHERE l.id=$1",
        )
        .bind(repaying)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    let product = "xlm_collateral".to_owned();
    let expected = Record {
        member_hash: hex(&a),
        terms: Terms { product, principal: 60000, rate_bps, term_months: 3, policy_version },
        collateral: Some(XlmLock { vault, wallet }),
        status: "active".into(),
        principal_outstanding: 40000,
        unsettled: 0,
        created_at,
        disbursed_at: Some(disbursed_at),
        defaulted_at: None,
        closed_at: None,
    };
    assert_eq!(copy, expected);
    let (in_default, reopened) = (w.sent(defaulted).await, w.sent(settling).await);
    let state = |l: &Record| {
        (l.status.clone(), l.principal_outstanding, l.unsettled, l.collateral.is_some(), l.defaulted_at.is_some(), l.closed_at)
    };
    assert_eq!(state(&in_default), ("defaulted".into(), 50000, 0, true, true, None));
    assert_eq!(state(&reopened), ("reconciling".into(), 0, 20000, false, true, None));

    // Not there yet, then sent like every other update. The contract may have
    // one before the queue knows, and that isn't a difference.
    settings(false, 1);
    let (report, status) = w.command("compare").await;
    assert!(status == 2 && report.contains("NOT FINISHED. Loans with updates still to be sent: 3."));
    let copied = [(&a, repaying), (&b, defaulted), (&c, settling)];
    for (m, loan) in copied {
        assert_eq!(w.recorded(&admin, m, loan).await, Value::Null);
    }
    w.sign(None).await;
    // It was never reserved, so its borrower isn't told it was, but they can
    // look it up on Stellar like any other.
    for (m, loan) in copied {
        assert!(w.told(loan).await.iter().all(|update| update.ends_with(" confirmed")));
        assert!(w.shown(m, loan).await.get("reservation").is_none());
        assert_eq!(w.recorded(&admin, m, loan).await, w.link(loan).await);
    }
    assert_eq!(w.payments(&a, repaying).await[1..], w.sent_as(repaying, &[1]).await);
    // One sent to an earlier contract isn't on this one.
    for (id, here) in [(kyc::test_registry(), false), (contract().unwrap().unwrap(), true)] {
        let moved = format!("UPDATE loan_registry_jobs SET contract_id='{id}' WHERE loan_id=$1");
        w.sql(&moved, defaulted).await;
        assert_eq!(w.recorded(&admin, &b, defaulted).await.is_object(), here);
    }

    // The same in all three places.
    settings(false, 3);
    let paid = Record { principal_outstanding: 20000, ..copy.clone() };
    w.network.keeps(repaying, Some(on_chain(&paid)));
    w.network.keeps(defaulted, Some(on_chain(&in_default)));
    w.network.keeps(settling, Some(on_chain(&reopened)));
    let (report, status) = w.command("compare").await;
    assert_eq!(status, 0);
    assert!(report.contains("ALL THE SAME.\nThe contract can be opened with the number 3.\n"));

    // Any field the contract has wrong is named, and it stays closed.
    let fields = changes(&in_default);
    assert_eq!(fields.len(), 15);
    for (field, wrong) in &fields {
        w.network.keeps(defaulted, Some(on_chain(wrong)));
        let (report, status) = w.command("compare").await;
        let named = format!("{defaulted}: changed while it was copied: {field}\n");
        assert!(status == 1 && report.contains(&named), "{field}");
        assert!(report.contains(&format!("{defaulted}: the contract and the engine disagree: {field}\n")));
        assert!(!report.contains("can be opened"));
    }
    w.network.keeps(defaulted, Some(on_chain(&in_default)));
    // After a payment only the balance may differ from the copy.
    let moved = Record { created_at: paid.created_at + 1, ..paid.clone() };
    w.network.keeps(repaying, Some(on_chain(&moved)));
    assert!(w.command("compare").await.0.contains("changed while it was copied: Applied\n"));
    w.network.keeps(repaying, Some(on_chain(&Record { principal_outstanding: 40000, ..paid.clone() })));
    assert!(w.command("compare").await.0.contains("the contract and the engine disagree: Still owed\n"));
    w.network.keeps(repaying, None);
    assert!(w.command("compare").await.0.contains("the contract has no copied loan under this ID"));
    w.network.keeps(repaying, Some(on_chain(&paid)));
    // One more on the contract than was ever queued.
    settings(false, 4);
    assert!(w.command("compare").await.0.contains("The contract counts 4 copied loans and the queue 3"));
    settings(false, 3);
    // A node that is behind isn't believed.
    w.network.at_ledger(1);
    let (report, status) = w.command("compare").await;
    assert!(status == 2 && report.contains("The Stellar node is behind"));
    w.network.at_ledger(100_000);
    // A row changed by hand, and put back.
    for (status, changed) in [(1, true), (0, false)] {
        w.sql("UPDATE loan_registry_jobs SET call_mac=reverse(call_mac) WHERE loan_id=$1 AND step=0", settling).await;
        let (report, found) = w.command("compare").await;
        let named = report.contains(&format!("{settling}: the queued copy was changed by hand\n"));
        assert_eq!((found, named), (status, changed));
    }

    // The loan without a date gets one. It changes once more while it is being
    // queued: the copy waits for that, and has it.
    w.sql("UPDATE loans SET disbursed_at=1700000000 WHERE id=$1", undated).await;
    let (report, status) = w.command("compare").await;
    assert!(status == 2 && report.contains("NOT FINISHED. Loans still to be queued: 1."));
    // Until here Stellar was never asked with a database transaction open. The
    // next question sees only the one opened here.
    assert_eq!(w.network.held(), 0);
    let mut tx = w.pool.begin().await.unwrap();
    sqlx::query("UPDATE loans SET principal_outstanding=50000 WHERE id=$1")
        .bind(undated)
        .execute(&mut *tx)
        .await
        .unwrap();
    let ((_, status), ()) = tokio::join!(w.command("queue 1"), async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        tx.commit().await.unwrap();
    });
    assert_eq!((status, w.sent(undated).await.principal_outstanding), (0, 50000));

    // The contract refuses it. The loan goes on as before, and no payment is
    // sent, before or after. It can be queued again as it is by then.
    let pays = async |outstanding: i64, amount: i64| -> bool {
        let mut tx = w.pool.begin().await.unwrap();
        let queued = record(&mut tx, undated, Action::ReducePrincipal { outstanding, amount }).await.unwrap();
        sqlx::query("UPDATE loans SET principal_outstanding=$2 WHERE id=$1")
            .bind(undated)
            .bind(outstanding - amount)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        queued
    };
    assert!(pays(50000, 4000).await);
    let running = w.books(undated).await;
    w.sign(Some(9)).await;
    assert_eq!(
        w.told(undated).await,
        ["import_loan refused", "reduce_principal 4000 of 50000 dropped"]
    );
    assert_eq!(w.books(undated).await, running);
    assert!(w.shown(&f, undated).await.get("reservation").is_none());
    assert_eq!(w.recorded(&admin, &f, undated).await, Value::Null);
    let (report, status) = w.command("compare").await;
    assert!(status == 1 && report.contains(&format!("{undated}: the contract refused it with error 9\n")));
    assert!(!pays(46000, 6000).await);
    assert!(w.command("").await.0.contains("The contract refused it before, with error 9. It will be sent again."));
    assert_eq!(w.command("queue 1").await.1, 0);
    w.sign(None).await;
    assert_eq!(w.told(undated).await, ["import_loan confirmed"]);
    let last = w.sent(undated).await;
    assert_eq!((last.principal_outstanding, &last.collateral), (40000, &None));
    w.network.keeps(undated, Some(on_chain(&last)));
    settings(false, 4);
    assert_eq!(w.command("compare").await.1, 0);

    // The copied loans go on, to the end: repaid, and settled.
    assert_eq!(w.pay(&a, repaying).await, 0);
    w.pay(&c, settling).await;
    let (report, status) = w.command("compare").await;
    assert!(status == 2 && report.contains("Later updates not sent yet: 2"));
    // Those explain another balance, never other terms.
    for (change, status) in [("+1", 1), ("-1", 2)] {
        w.sql(&format!("UPDATE loans SET created_at=created_at{change} WHERE id=$1"), settling).await;
        let (report, found) = w.command("compare").await;
        let named = report.contains(&format!("{settling}: the contract and the engine disagree: Applied\n"));
        assert_eq!((found, named), (status, status == 1));
    }
    w.settle(&admin, settling).await;
    w.sign(None).await;
    assert_eq!(
        w.told(settling).await,
        ["import_loan confirmed", "settle 20000 of 20000 confirmed", "reconcile confirmed"]
    );
    assert_eq!(w.told(repaying).await.last().unwrap(), "close confirmed");
    let ended = async |loan: Uuid| -> Option<i64> {
        sqlx::query_scalar("SELECT closed_at FROM loans WHERE id=$1").bind(loan).fetch_one(&w.pool).await.unwrap()
    };
    let closed = Record { status: "closed".into(), principal_outstanding: 0, closed_at: ended(repaying).await, ..paid };
    let settled = Record { status: "reconciled".into(), unsettled: 0, closed_at: ended(settling).await, ..reopened };
    w.network.keeps(repaying, Some(on_chain(&closed)));
    w.network.keeps(settling, Some(on_chain(&settled)));
    // One of the two loans of one member is over, so the other could be copied.
    // Once the contract is open it can't be, and there is nothing to wait for.
    w.sql("UPDATE loans SET status='closed',principal_outstanding=0 WHERE id=$1", second).await;
    settings(false, 4);
    assert!(w.command("compare").await.0.contains("NOT FINISHED. Loans still to be queued: 1."));
    settings(true, 4);
    let (report, status) = w.command("compare").await;
    assert!(status == 0 && report.ends_with("The contract counts 4 and is open.\nALL THE SAME.\n"));

    // An update the contract refused is never passed over.
    w.sql(
        "UPDATE loan_registry_jobs SET state='refused',refusal=21,ledger=NULL WHERE loan_id=$1 AND action='close'",
        repaying,
    )
    .await;
    let (report, status) = w.command("compare").await;
    assert!(status == 1 && report.contains(&format!("{repaying}: the contract refused a later update\n")));

    assert_eq!(w.network.held(), 1);
    println!(
        "loan-check | registry | 3 of 10 unfinished old loans copied as they stood, 7 left out with the reason, 1 more once it was repaired | payments before, during and after the copy counted once | every changed field found"
    );
}
