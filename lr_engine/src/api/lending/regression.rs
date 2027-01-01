use super::*;
use axum::{Extension, Json, extract::Path, http::HeaderMap};
use serde_json::{from_value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) async fn member(pool: &PgPool, role: &str) -> (Uuid, String, HeaderMap) {
    let username = format!("sim{}", Uuid::new_v4().simple());
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO users(username,email,role,password_hash) VALUES($1,$2,$3,'fake') RETURNING id",
    )
    .bind(&username)
    .bind(format!("{username}@example.invalid"))
    .bind(role)
    .fetch_one(pool)
    .await
    .unwrap();
    if role == "User" {
        sqlx::query(
            "INSERT INTO kyc_submissions(user_id,status,id_type,first_name_enc,last_name_enc,
                 dob_enc,id_number_enc,id_number_hash)
             VALUES($1,'approved','passport','x','x','x','x',$2)",
        )
        .bind(id).bind(&username).execute(pool).await.unwrap();
    }
    let sid = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sessions(id,user_id,created_at,expires_at) VALUES($1,$2,0,2100000000)",
    )
    .bind(sid)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    let mut h = HeaderMap::new();
    h.insert(
        "cookie",
        format!("{}={sid}", crate::api::users::shared::session_cookie_name())
            .parse()
            .unwrap(),
    );
    (id, username, h)
}
pub(super) async fn payment(
    pool: &PgPool,
    id: Uuid,
    loan: Option<Uuid>,
) -> (intents::Claimed, rails::CapturedPayment) {
    let (r, purpose) = if let Some(l) = loan {
        (
            intents::reserve_repay(pool, id, "stripe", l).await.unwrap(),
            "repay",
        )
    } else {
        (
            intents::reserve_deposit(pool, id, "stripe", 200000)
                .await
                .unwrap(),
            "deposit",
        )
    };
    let key = Uuid::new_v4().to_string();
    assert!(intents::open(pool, r.id, &key).await.unwrap());
    let intents::Claim::Proceed(claim) =
        intents::claim(pool, id, &rails_ref_for_session(&key), purpose)
            .await
            .unwrap()
    else {
        panic!()
    };
    // A simultaneous redirect/webhook cannot take ownership a second time.
    assert!(matches!(
        intents::claim(pool, id, &rails_ref_for_session(&key), purpose).await,
        Err((axum::http::StatusCode::CONFLICT, _))
    ));
    let c = rails::CapturedPayment {
        centavos: r.amount,
        capture_id: format!("stripe:pi_{key}"),
        fee: Some(r.amount - claim.applies.unwrap()),
    };
    (claim, c)
}
/// A card deposit under the active rates (060). The member gets the round number
/// they typed, `cash` rises by what Stripe left, and the gap between the fee
/// they paid and the one Stripe took is on the books instead of hidden.
#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn a_card_deposit_books_the_fee_stripe_took() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let fees = policy::active(&pool).await.unwrap().params.payment_fees;
    assert_eq!((fees.stripe.receive_bps, fees.stripe.receive_fixed), (540, 2000));
    assert_eq!((fees.stripe.payout_bps, fees.stripe.payout_cap), (0, 0));
    // The PayPal rates are untouched.
    assert_eq!((fees.paypal.receive_bps, fees.paypal.receive_fixed), (340, 1500));
    assert_eq!((fees.paypal.payout_bps, fees.paypal.payout_cap), (200, 0));

    let (id, _, _) = member(&pool, "User").await;
    let (claim, mut c) = payment(&pool, id, None).await;
    let (gross, paid_fee) = (c.centavos, c.centavos - 200000);
    let reference = c.capture_id.clone();
    // Stripe took ₱1 less than the member was charged for.
    c.fee = Some(paid_fee - 100);
    let d = deposit::credit(&pool, id, &claim, rails::Captured { payment: c, rail: "stripe" })
        .await
        .unwrap();
    assert_eq!((d.amount, d.paid, d.fee), (200000, gross, paid_fee));
    let mut postings: Vec<(String, i64)> = sqlx::query_as(
        "SELECT p.account, p.amount FROM ledger_postings p
           JOIN ledger_events e ON e.id = p.event_id WHERE e.rail_ref = $1",
    )
    .bind(&reference)
    .fetch_all(&pool)
    .await
    .unwrap();
    postings.sort();
    assert_eq!(
        postings,
        [
            ("cash".to_string(), gross - paid_fee + 100),
            ("member_deposits".to_string(), -200000),
            ("payment_fee_variance".to_string(), -100),
        ]
    );
}
// Run serially on the private cluster so the query count belongs to this call.
#[tokio::test]
#[ignore = "requires the disposable cluster with pg_stat_statements"]
async fn loan_list_query_count_is_constant() {
    async fn reads(pool: &PgPool) -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(calls),0)::BIGINT FROM pg_stat_statements
             WHERE dbid=(SELECT oid FROM pg_database WHERE datname=current_database())
               AND query LIKE 'SELECT%' AND query NOT LIKE '%pg_stat_statements%'",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (borrower, _, headers) = member(&pool, "User").await;
    let policy = policy::active(&pool).await.unwrap();
    let mut previous = 0;
    for count in [1, 10, 100] {
        sqlx::query(
            "INSERT INTO loans (borrower_id,product,principal,rate_bps,term_months,
                                policy_version,status,disbursed_at,closed_at)
             SELECT $1,'deposit_backed',60000,200,3,$2,'closed',1,2
               FROM generate_series(1,$3::integer)",
        )
        .bind(borrower)
        .bind(policy.id)
        .bind(count - previous)
        .execute(&pool)
        .await
        .unwrap();
        previous = count;
        for recent in [false, true] {
            let before = reads(&pool).await;
            let result = loans::list(
                Extension(pool.clone()),
                headers.clone(),
                axum::extract::Query(from_value(json!({ "recent": recent })).unwrap()),
            )
            .await
            .unwrap()
            .0;
            let queries = reads(&pool).await - before;
            println!("{count} loans, recent={recent}, {queries} reads");
            // Session, policy, loans, four batches of related rows and totals.
            assert_eq!(queries, 8);
            assert_eq!(result.repaid_count, i64::from(count));
            assert_eq!(result.borrowed_total, i64::from(count) * 60000);
            let expected = if recent { count.min(6) } else { count };
            assert_eq!(result.loans.len(), expected as usize);
        }
    }
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn repayment_and_guarantor_settlement() {
    let _ = tracing_subscriber::fmt::try_init();
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let rules = policy::active(&pool).await.unwrap();
    let (b, _, bh) = member(&pool, "User").await;
    let (g, name, gh) = member(&pool, "User").await;
    let (_, _, ah) = member(&pool, "Admin").await;
    let ext = Extension(pool.clone());
    for id in [b, g] {
        let (claim, c) = payment(&pool, id, None).await;
        let d = deposit::credit(
            &pool,
            id,
            &claim,
            rails::Captured {
                payment: c,
                rail: "stripe",
            },
        )
        .await
        .unwrap();
        assert_eq!(d.amount, 200000);
        if id == b {
            let reference: String =
                sqlx::query_scalar("SELECT provider_ref FROM payment_intents WHERE id=$1")
                    .bind(claim.id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let same = deposit::deposit(
                ext.clone(),
                bh.clone(),
                Json(from_value(json!({"session_id":reference})).unwrap()),
            )
            .await
            .unwrap()
            .0;
            assert_eq!(same.lot_id, d.lot_id);
        }
    }
    let loan = apply::apply(
        ext.clone(),
        bh.clone(),
        Json(
            from_value(json!({"product":"deposit_backed","amount":60000,"term_months":3,"consent":{"policy_id":rules.id,"rate_bps":200,"deposit_hold":66667,"stroops":0,"accepted":true}})).unwrap(),
        ),
    )
    .await
    .unwrap()
    .0
    .loan_id;
    sqlx::query("UPDATE loan_schedule SET due_at=1 WHERE loan_id=$1 AND installment=1")
        .bind(loan)
        .execute(&pool)
        .await
        .unwrap();
    let view = loans::list(
        ext.clone(),
        bh.clone(),
        axum::extract::Query(from_value(json!({"recent":true})).unwrap()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(view.loans[0].schedule[0].status, "late");
    let summary = pool::summary(ext.clone(), bh.clone()).await.unwrap().0;
    assert_eq!(summary.me.deposits_total, 200000);
    assert_eq!(summary.me.proceeds_total, 60000);
    assert_eq!(summary.me.available + summary.me.collateral, 260000);
    let credit = credit_history::history(ext.clone(), bh.clone())
        .await
        .unwrap()
        .0;
    let history = loans::history(
        ext.clone(),
        bh.clone(),
        Json(from_value(json!({})).unwrap()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(history.items[0].schedule[0].status, "late");
    let quote = quote::quote(
        ext.clone(),
        bh.clone(),
        axum::extract::Query(from_value(json!({"amount":60000,"term_months":3})).unwrap()),
    )
    .await
    .unwrap()
    .0;
    assert!(!quote.eligible);
    if let Ok(path) = std::env::var("PLR_TEST_SNAPSHOT") {
        let deposits = deposits_list::list(
            ext.clone(),
            bh.clone(),
            Json(from_value(json!({})).unwrap()),
        )
        .await
        .unwrap()
        .0;
        let movements = transactions::list(
            ext.clone(),
            bh.clone(),
            Json(from_value(json!({})).unwrap()),
        )
        .await
        .unwrap()
        .0;
        let paid = payments::list(
            ext.clone(),
            bh.clone(),
            Json(from_value(json!({})).unwrap()),
        )
        .await
        .unwrap()
        .0;
        let snapshot = json!({
            "/auth/session":{"id":b,"role":"User","username":"Borrower","email":"member@example.invalid","created_at":1700000000,"expires_at":2100000000},
            "/pool":summary,"/loans":view,"/loans/history":history,"/credit/history":credit,
            "/pool/deposits":deposits,"/pool/transactions":movements,"/loans/payments":paid,
            "/loans/quote":quote,"/wallets":{"wallets":[]},"/payouts":{"payouts":[]},
            "/guarantors/invites":{"invites":[]},"/paypal/account":{"connected":false},
            "/stripe/account":{"connected":false}
        });
        std::fs::write(path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    }
    for expected in [40000, 20000, 0] {
        let (claim, c) = payment(&pool, b, Some(loan)).await;
        let blocked = admin::default::declare(
            ext.clone(),
            ah.clone(),
            Json(from_value(json!({"loan_id":loan,"reason":"payment in flight"})).unwrap()),
        )
        .await;
        assert!(matches!(
            blocked,
            Err((axum::http::StatusCode::CONFLICT, _))
        ));
        let x = repay::apply_captured(&pool, &rules, b, loan, &claim, "stripe", &c)
            .await
            .unwrap();
        assert_eq!(x.principal_outstanding, expected);
        assert_eq!(x.score_rise_at.is_some(), expected == 0);
        let reference: String =
            sqlx::query_scalar("SELECT provider_ref FROM payment_intents WHERE id=$1")
                .bind(claim.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let receipt = repay::repay(
            ext.clone(),
            bh.clone(),
            Json(from_value(json!({"session_id":reference,"loan_id":loan})).unwrap()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(receipt.amount_received, x.amount_received);
        assert_eq!(receipt.principal_outstanding, expected);
        // Refunding an already posted capture must fail before a provider call.
        let (_, message) = intents::refund(&pool, &claim, &c.capture_id, "duplicate").await;
        assert_eq!(message, "Payment already processed or refund in progress");
    }
    let score: i16 = sqlx::query_scalar("SELECT score FROM credit_scores WHERE user_id=$1")
        .bind(b)
        .fetch_one(&pool)
        .await
        .unwrap();
    let detail = public::detail(ext.clone(), Path(loan)).await.unwrap().0;
    assert!(detail.loan_registry_contract_id.is_none());
    assert!(detail.payments.iter().all(|payment| payment.recorded.is_none()));
    assert_eq!(score, 50);
    let rate = domain::rate_bps("guarantor", domain::band_for(50, &rules.params).unwrap());
    let mut request = json!({
        "product":"guarantor", "amount":60000, "term_months":3, "deposit_cover":30000,
        "consent":{"policy_id":rules.id,"rate_bps":rate,"deposit_hold":30000,"stroops":0,"accepted":true},
        "guarantors":[{"username":name,"pledge_amount":30000}]
    });
    // A legacy handle collision must never silently select either account.
    let (collision, _, _) = member(&pool, "User").await;
    let alias = format!(" {} ", name.to_uppercase());
    let mut tx = pool.begin().await.unwrap();
    assert!(
        !crate::api::users::shared::reserve_username(&mut tx, &alias)
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE users SET username=$1 WHERE id=$2")
        .bind(alias)
        .bind(collision)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        apply::apply(
            ext.clone(),
            bh.clone(),
            Json(from_value(request.clone()).unwrap())
        )
        .await,
        Err((axum::http::StatusCode::UNPROCESSABLE_ENTITY, _))
    ));
    sqlx::query("UPDATE users SET username=$1 WHERE id=$2")
        .bind(format!("sim{}", collision.simple()))
        .bind(collision)
        .execute(&pool)
        .await
        .unwrap();
    let (_, other, _) = member(&pool, "User").await;
    for by_guarantor in [true, false] {
        let mut split = request.clone();
        split["guarantors"] = json!([{"username":name,"pledge_amount":15000},{"username":other,"pledge_amount":15000}]);
        let pending = apply::apply(ext.clone(), bh.clone(), Json(from_value(split).unwrap()))
            .await
            .unwrap()
            .0
            .loan_id;
        let invite: Uuid = sqlx::query_scalar(
            "SELECT id FROM loan_guarantors WHERE loan_id=$1 AND guarantor_id=$2",
        )
        .bind(pending)
        .bind(g)
        .fetch_one(&pool)
        .await
        .unwrap();
        let response =
            |accept| Json(from_value(json!({"invite_id":invite,"accept":accept})).unwrap());
        let cancel_input = Json(from_value(json!({"loan_id":pending})).unwrap());
        if by_guarantor {
            let pledge = guarantors::respond(ext.clone(), gh.clone(), response(true))
                .await
                .unwrap()
                .0;
            assert_eq!(pledge.loan_status, "pending");
            let invites = guarantors::invites(ext.clone(), gh.clone())
                .await
                .unwrap()
                .0;
            assert!(
                invites
                    .invites
                    .iter()
                    .any(|v| v.id == invite && v.can_withdraw)
            );
            assert!(matches!(
                cancel::cancel(ext.clone(), bh.clone(), cancel_input).await,
                Err((axum::http::StatusCode::CONFLICT, _))
            ));
            assert!(
                guarantors::respond(ext.clone(), gh.clone(), response(false))
                    .await
                    .is_err()
            );
            let withdrawal = Json(
                from_value(json!({"invite_id":invite,"accept":false,"withdraw":true})).unwrap(),
            );
            let _ = guarantors::respond(ext.clone(), gh.clone(), withdrawal)
                .await
                .unwrap();
        } else {
            let _ = cancel::cancel(ext.clone(), bh.clone(), cancel_input)
                .await
                .unwrap();
        }
        let frozen: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deposits WHERE backing_loan=$1")
            .bind(pending)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(frozen, 0);
    }
    request["consent"]["accepted"] = json!(false);
    assert!(
        apply::apply(
            ext.clone(),
            bh.clone(),
            Json(from_value(request.clone()).unwrap())
        )
        .await
        .is_err()
    );
    request["consent"]["accepted"] = json!(true);
    let l = apply::apply(ext.clone(), bh.clone(), Json(from_value(request).unwrap()))
        .await
        .unwrap()
        .0
        .loan_id;
    let invite: Uuid = sqlx::query_scalar("SELECT id FROM loan_guarantors WHERE loan_id=$1")
        .bind(l)
        .fetch_one(&pool)
        .await
        .unwrap();
    let accepted = guarantors::respond(
        ext.clone(),
        gh.clone(),
        Json(from_value(json!({"invite_id":invite,"accept":true})).unwrap()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(accepted.loan_status, "active");
    // Simulate a withdrawal by consuming all available borrower lots before default.
    let tx_amount:i64=sqlx::query_scalar("WITH spent AS (DELETE FROM deposits WHERE user_id=$1 AND badge='available' RETURNING amount) SELECT sum(amount)::bigint FROM spent").bind(b).fetch_one(&pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        ledger::commit_event(
            &mut tx,
            ledger::EventDraft {
                kind: "audit_spent",
                user_id: Some(b),
                loan_id: None,
                deposit_id: None,
                rail_ref: None,
                payload: json!({}),
                actor_id: None
            },
            &[
                ledger::Posting {
                    account: "member_deposits",
                    amount: tx_amount
                },
                ledger::Posting {
                    account: "cash",
                    amount: -tx_amount
                }
            ]
        )
        .await
        .is_ok()
    );
    tx.commit().await.unwrap();
    let input = json!({"loan_id":l,"reason":"synthetic database test"});
    let _default = admin::default::declare(
        ext.clone(),
        ah.clone(),
        Json(from_value(input.clone()).unwrap()),
    )
    .await
    .unwrap();
    let opened = admin::reconcile::reopen(ext.clone(), ah, Json(from_value(input).unwrap()))
        .await
        .unwrap()
        .0;
    assert_eq!(opened.arrears, 30000);
    let (claim, c) = payment(&pool, b, Some(l)).await;
    let res = repay::apply_captured(&pool, &rules, b, l, &claim, "stripe", &c).await;
    let state:(String,i64,i64)=sqlx::query_as("SELECT status, (SELECT sum(amount-refunded)::bigint FROM loan_recoveries WHERE loan_id=$2 AND source='guarantor_deposit'),(SELECT count(*) FROM loan_payments WHERE loan_id=$2) FROM payment_intents WHERE id=$1").bind(claim.id).bind(l).fetch_one(&pool).await.unwrap();
    assert_eq!(res.unwrap().excess_to_deposit, 0);
    assert_eq!(state, ("consumed".to_owned(), 0, 1));
    let payments = payments::list(ext, bh, Json(from_value(json!({})).unwrap()))
        .await
        .unwrap()
        .0;
    assert_eq!(payments.totals.arrears_paid, 30000);
    assert_eq!(payments.items[0].arrears_paid, 30000);
}

/// The borrower signing for their own XLM (061): who may be given the engine's
/// "this loan owes nothing", and what one confirmed return settles.
#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn a_settled_loan_returns_its_xlm_once() {
    use axum::http::StatusCode;
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let policy = policy::active(&pool).await.unwrap().id;
    // A loan in some state with 10 stroops in the vault, and what was queued.
    let make = |status: &'static str, outstanding: i64, funded: bool, queued: &'static [&'static str]| {
        let pool = pool.clone();
        async move {
            let (b, _, h) = member(&pool, "User").await;
            let l: Uuid = sqlx::query_scalar(
                "INSERT INTO loans (borrower_id,product,principal,rate_bps,term_months,policy_version,
                     status,principal_outstanding,disbursed_at)
                 VALUES ($1,'xlm_collateral',50000,200,3,$2,$3,$4,$5) RETURNING id",
            )
            .bind(b).bind(policy).bind(status).bind(outstanding).bind(funded.then_some(1_i64))
            .fetch_one(&pool).await.unwrap();
            let c: Uuid = sqlx::query_scalar(
                "INSERT INTO xlm_collateral
                     (loan_id,user_id,wallet_address,required_stroops,locked_stroops,status,principal_centavos)
                 VALUES ($1,$2,'synthetic',10,10,'locked',50000) RETURNING id",
            )
            .bind(l).bind(b).fetch_one(&pool).await.unwrap();
            for action in queued {
                sqlx::query("INSERT INTO collateral_actions (collateral_id,action) VALUES ($1,$2)")
                    .bind(c).bind(action).execute(&pool).await.unwrap();
            }
            (b, l, c, h)
        }
    };
    const RETURN: &[&str] = &["mark_repaid", "release"];

    for (status, outstanding, funded, queued, due) in [
        ("closed", 0, true, RETURN, true),
        ("reconciled", 0, true, RETURN, true),
        ("cancelled", 0, false, RETURN, true),
        ("declined", 0, false, RETURN, true),
        // Still owed, whatever the queue or the label says.
        ("active", 50000, true, &[], false),
        ("active", 50000, true, RETURN, false),
        ("closed", 1, true, RETURN, false),
        ("reconciling", 0, true, RETURN, false),
        ("cancelled", 0, true, RETURN, false),
        // A default was recorded, or nothing was queued.
        ("defaulted", 50000, true, &["mark_defaulted", "seize"], false),
        ("closed", 0, true, &["mark_defaulted", "seize", "release"], false),
        ("closed", 0, true, &[], false),
    ] {
        let (b, l, _, h) = make(status, outstanding, funded, queued).await;
        let found = claim::position(&pool, b, l).await.unwrap();
        assert_eq!(found.due, due, "{status} {outstanding} {funded} {queued:?}");
        // No key is set here, so even a due return is refused, and says why.
        let refused = claim::prepare(Extension(pool.clone()), h, Json(from_value(json!({"loan_id":l})).unwrap()))
            .await
            .err()
            .unwrap();
        assert_eq!(refused.0, StatusCode::CONFLICT);
        assert_eq!(refused.1.contains("administrator"), due, "{}", refused.1);
    }

    // Someone else's loan does not resolve at all.
    let (b, l, c, h) = make("closed", 0, true, RETURN).await;
    let (stranger, _, _) = member(&pool, "User").await;
    assert!(matches!(claim::position(&pool, stranger, l).await, Err((StatusCode::NOT_FOUND, _))));

    // It stays on the short loan list however many loans came after it.
    for _ in 0..7 {
        sqlx::query(
            "INSERT INTO loans (borrower_id,product,principal,rate_bps,term_months,policy_version,status,
                 principal_outstanding,created_at,disbursed_at)
             VALUES ($1,'deposit_backed',50000,200,3,$2,'closed',0,4000000000,4000000000)",
        )
        .bind(b).bind(policy).execute(&pool).await.unwrap();
    }
    let recent = || async {
        let scope = axum::extract::Query(from_value(json!({"recent":true})).unwrap());
        let listed = loans::list(Extension(pool.clone()), h.clone(), scope).await.unwrap().0.loans;
        listed.into_iter().find(|v| v.id == l).and_then(|v| v.collateral)
    };
    let shown = recent().await.unwrap();
    assert!(shown.return_due && !shown.can_claim);

    // One transaction settles both steps, once.
    let rows = |c: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, String, Option<String>, Option<i64>)>(
                "SELECT action,status,tx_hash,moved_stroops FROM collateral_actions
                  WHERE collateral_id=$1 ORDER BY id",
            )
            .bind(c).fetch_all(&pool).await.unwrap()
        }
    };
    let done = |action: &str, hash: &str, moved| (action.to_string(), "done".to_string(), Some(hash.to_string()), moved);
    let (first, second) = ("a1".repeat(32), "b2".repeat(32));
    claim::settle(&pool, c, &first, 10).await.unwrap();
    let returned = [done("mark_repaid", &first, None), done("release", &first, Some(10))];
    assert_eq!(rows(c).await, returned);
    let status = || async { claim::position(&pool, b, l).await.unwrap() };
    assert!(!status().await.due);
    assert!(recent().await.is_none());
    claim::settle(&pool, c, &second, 10).await.unwrap();
    assert_eq!(rows(c).await, returned);
    // Confirming again is not an error: the XLM is already back.
    let again = json!({"loan_id":l,"tx_hash":first});
    assert!(claim::confirm(Extension(pool.clone()), h.clone(), Json(from_value(again).unwrap())).await.is_ok());

    // The same transaction cannot return a second loan's XLM.
    let (b2, l2, c2, _) = make("closed", 0, true, RETURN).await;
    assert!(matches!(claim::settle(&pool, c2, &first, 10).await, Err((StatusCode::CONFLICT, _))));
    assert!(claim::position(&pool, b2, l2).await.unwrap().due);

    // A repayment the admin recorded first keeps its own transaction.
    sqlx::query("UPDATE collateral_actions SET status='done',tx_hash=$1 WHERE collateral_id=$2 AND action='mark_repaid'")
        .bind(&second).bind(c2).execute(&pool).await.unwrap();
    let third = "c3".repeat(32);
    claim::settle(&pool, c2, &third, 10).await.unwrap();
    assert_eq!(rows(c2).await, [done("mark_repaid", &second, None), done("release", &third, Some(10))]);
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn vault_outcome_and_overlapping_recovery() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let rules = policy::active(&pool).await.unwrap();
    let (actor, _, ah) = member(&pool, "Admin").await;
    let ext = Extension(pool.clone());
    let make_loan = |status: &'static str| {
        let pool = pool.clone();
        async move {
            let (b, _, _) = member(&pool, "User").await;
            let l:Uuid=sqlx::query_scalar("INSERT INTO loans (borrower_id,product,principal,rate_bps,term_months,policy_version,status,principal_outstanding,disbursed_at)
              VALUES ($1,'xlm_collateral',50000,200,3,$2,$3,50000,1) RETURNING id")
                .bind(b).bind(rules.id).bind(status).fetch_one(&pool).await.unwrap();
            (b, l)
        }
    };
    for covered in [true, false] {
        let (b, l) = make_loan("active").await;
        if covered {
            let (claim, c) = payment(&pool, b, None).await;
            deposit::credit(
                &pool,
                b,
                &claim,
                rails::Captured {
                    payment: c,
                    rail: "stripe",
                },
            )
            .await
            .unwrap();
        }
        let cid:Uuid=sqlx::query_scalar("INSERT INTO xlm_collateral
             (loan_id,user_id,wallet_address,required_stroops,locked_stroops,status,principal_centavos)
             VALUES ($1,$2,'synthetic',10,10,'locked',50000) RETURNING id")
            .bind(l).bind(b).fetch_one(&pool).await.unwrap();
        let input = json!({"loan_id":l,"reason":"synthetic recovery test"});
        let outcome = admin::default::declare(
            ext.clone(),
            ah.clone(),
            Json(from_value(input.clone()).unwrap()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(outcome.awaiting_seizure, !covered);
        if covered {
            let reopened = admin::reconcile::reopen(
                ext.clone(),
                ah.clone(),
                Json(from_value(input.clone()).unwrap()),
            )
            .await
            .unwrap()
            .0;
            assert_eq!(reopened.arrears, 0);
            let _ = admin::reconcile::mark_paid(
                ext.clone(),
                ah.clone(),
                Json(from_value(input).unwrap()),
            )
            .await
            .unwrap();
        }
        let pair: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id,action FROM collateral_actions WHERE collateral_id=$1 ORDER BY id",
        )
        .bind(cid)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(pair.len(), 2);
        assert!(
            admin::actions::validate_queue(&pool, cid, pair[0].0, &pair[0].1)
                .await
                .is_ok()
        );
        assert!(
            admin::actions::validate_queue(&pool, cid, pair[1].0, &pair[1].1)
                .await
                .is_err()
        );
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM collateral_actions WHERE collateral_id=$1 ORDER BY id",
        )
        .bind(cid)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            actions,
            if covered {
                ["mark_repaid", "release"]
            } else {
                ["mark_defaulted", "seize"]
            }
        );
    }
    let (_, one) = make_loan("defaulted").await;
    let (_, two) = make_loan("defaulted").await;
    let mut tx = pool.begin().await.unwrap();
    ledger::commit_event(
        &mut tx,
        ledger::EventDraft {
            kind: "test_fund",
            user_id: None,
            loan_id: None,
            deposit_id: None,
            rail_ref: None,
            payload: json!({}),
            actor_id: None,
        },
        &[
            ledger::Posting {
                account: "cash",
                amount: 2160,
            },
            ledger::Posting {
                account: "recovery_fund",
                amount: -2160,
            },
        ],
    )
    .await
    .unwrap();
    recovery::advance(&mut tx, one, actor).await.unwrap();
    let mut other = pool.begin().await.unwrap();
    let finish = async move {
        recovery::advance(&mut other, two, actor).await.unwrap();
        other.commit().await.unwrap();
    };
    tokio::pin!(finish);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut finish)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), finish)
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar(
        "SELECT -SUM(amount)::BIGINT FROM ledger_postings WHERE account='recovery_fund'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0);
    let held = ledger::retained_funds(&pool).await.unwrap();
    assert!(held >= 0);
    let free = ledger::free_cash(&pool).await.unwrap();
    assert!(free - held <= free);
    let unbalanced:i64=sqlx::query_scalar("SELECT count(*) FROM (SELECT event_id FROM ledger_postings GROUP BY event_id HAVING sum(amount)<>0) bad")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(unbalanced, 0);
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn final_acceptance_and_pledge_withdrawal_are_exclusive() {
    let pool = PgPool::connect(&std::env::var("PLR_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let ext = Extension(pool.clone());
    let rules = policy::active(&pool).await.unwrap();
    let rate = domain::rate_bps("guarantor", domain::band_for(50, &rules.params).unwrap());
    let (borrower, _, borrower_headers) = member(&pool, "User").await;
    let (first, name, first_headers) = member(&pool, "User").await;
    let (last, other, last_headers) = member(&pool, "User").await;
    for id in [borrower, first, last] {
        let (claim, payment) = payment(&pool, id, None).await;
        deposit::credit(
            &pool,
            id,
            &claim,
            rails::Captured {
                payment,
                rail: "stripe",
            },
        )
        .await
        .unwrap();
    }
    let request = json!({
        "product":"guarantor", "amount":60000, "term_months":3, "deposit_cover":30000,
        "consent":{"policy_id":rules.id,"rate_bps":rate,"deposit_hold":30000,"stroops":0,"accepted":true},
        "guarantors":[{"username":name,"pledge_amount":15000},{"username":other,"pledge_amount":15000}]
    });
    let loan = apply::apply(
        ext.clone(),
        borrower_headers,
        Json(from_value(request).unwrap()),
    )
    .await
    .unwrap()
    .0
    .loan_id;
    let invitation = async |id: Uuid| {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM loan_guarantors WHERE loan_id=$1 AND guarantor_id=$2",
        )
        .bind(loan)
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let first_id = invitation(first).await;
    let last_id = invitation(last).await;
    let reply = |id: Uuid, accept: bool| {
        Json(from_value(json!({"invite_id":id,"accept":accept,"withdraw":!accept})).unwrap())
    };
    let _ = guarantors::respond(ext.clone(), first_headers.clone(), reply(first_id, true))
        .await
        .unwrap();
    let (withdrawal, acceptance) = tokio::join!(
        guarantors::respond(ext.clone(), first_headers, reply(first_id, false)),
        guarantors::respond(ext, last_headers, reply(last_id, true))
    );
    let (winner, loser) = match (withdrawal, acceptance) {
        (Ok(_), Err(err)) => ("declined", err),
        (Err(err), Ok(_)) => ("active", err),
        _ => panic!("exactly one decision must commit"),
    };
    assert_eq!(loser.0, axum::http::StatusCode::CONFLICT);
    let state: (String, bool, i64) = sqlx::query_as(
        "SELECT status, disbursed_at IS NOT NULL,
            (SELECT COALESCE(SUM(amount),0)::bigint FROM deposits
              WHERE backing_loan=$1 AND badge='pledged')
         FROM loans WHERE id=$1",
    )
    .bind(loan)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        state,
        (
            winner.to_owned(),
            winner == "active",
            if winner == "active" { 30000 } else { 0 }
        )
    );
}
