//! The loan update queue against real PostgreSQL, with the real SDK signing for
//! a made-up node. Each test has a contract of its own, so its own queue.
use super::*;
use crate::api::lending::regression::member;
use identity::Work;
use std::time::Instant;
use tokio::process::Command;
use worker::step_with;

const REFUSED: i32 = 7;

/// The signer beside a made-up node, whose contract refuses new updates with
/// `code`.
pub(super) fn fixture(code: Option<i32>) -> Command {
    let mut process = Command::new("node");
    process
        .arg("scripts/loan_registry.fixture.mjs")
        .args(code.map(|code| code.to_string()))
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap());
    process
}

struct Queue {
    pool: PgPool,
    contract: String,
}

impl Queue {
    async fn new(seed: u8) -> Self {
        let pool = PgPool::connect(&env::var("PLR_TEST_DATABASE_URL").unwrap()).await.unwrap();
        Self { pool, contract: format!("{}", stellar_strkey::Contract([seed; 32])) }
    }

    async fn loan(&self) -> Uuid {
        let (borrower, ..) = member(&self.pool, "User").await;
        sqlx::query_scalar(
            "INSERT INTO loans(borrower_id,product,principal,rate_bps,term_months,policy_version,status)
             SELECT $1,'deposit_backed',60000,200,3,id,'closed' FROM policy_versions WHERE active RETURNING id",
        )
        .bind(borrower)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Queue `actions` for one loan, as the engine would.
    async fn queue(&self, loan: Uuid, actions: impl IntoIterator<Item = Action>) -> Vec<bool> {
        let mut tx = self.pool.begin().await.unwrap();
        let mut queued = Vec::new();
        for action in actions {
            queued.push(enqueue(&mut tx, &self.contract, loan, action).await.unwrap());
        }
        tx.commit().await.unwrap();
        queued
    }

    /// One step with the fixture's node, which refuses new updates with `code`.
    async fn step(&self, code: Option<i32>) -> Result<Work, E> {
        step_with(&self.pool, &self.contract, fixture(code)).await
    }

    /// One step with a signing process that runs `script`.
    async fn step_sh(&self, script: &str) -> Result<Work, E> {
        let mut process = Command::new("sh");
        process.arg("-c").arg(format!("cat >/dev/null; {script}"));
        step_with(&self.pool, &self.contract, process).await
    }

    /// Every state of one loan's updates, in order.
    async fn states(&self, loan: Uuid) -> String {
        sqlx::query_scalar(
            "SELECT string_agg(state, ' ' ORDER BY step) FROM loan_registry_jobs
              WHERE loan_id=$1 AND contract_id=$2",
        )
        .bind(loan)
        .bind(&self.contract)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Change this queue's unfinished rows. `change` is this file's own SQL.
    async fn set(&self, change: &str) {
        let sql = format!(
            "UPDATE loan_registry_jobs SET {change} WHERE contract_id=$1 AND state IN ('queued','prepared')"
        );
        sqlx::query(&sql).bind(&self.contract).execute(&self.pool).await.unwrap();
    }

    /// Seconds until the first unfinished update is tried again.
    async fn wait(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT retry_at-extract(epoch FROM now())::bigint FROM loan_registry_jobs
              WHERE contract_id=$1 AND state IN ('queued','prepared') ORDER BY id LIMIT 1",
        )
        .bind(&self.contract)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Whether `resume` starts the signer.
    async fn starts(&self) -> bool {
        let mut started = false;
        resume(&self.pool, &self.contract, async {
            started = true;
            Ok(())
        })
        .await
        .unwrap();
        started
    }
}

fn reserve() -> Action {
    Action::Reserve {
        member_hash: "ab".repeat(32),
        terms: Terms {
            product: "xlm_collateral".into(),
            principal: 60000,
            rate_bps: 200,
            term_months: 3,
            policy_version: 1,
        },
        collateral: Some(XlmLock {
            vault: format!("{}", stellar_strkey::Contract([5; 32])),
            wallet: format!("{}", stellar_strkey::ed25519::PublicKey([6; 32])),
        }),
    }
}

const ACTIVATE: Action = Action::Activate { disbursed_at: 1_800_000_000 };

fn copy() -> Action {
    let Action::Reserve { member_hash, terms, collateral } = reserve() else { unreachable!() };
    Action::ImportLoan(Record {
        member_hash,
        terms,
        collateral,
        status: "active".into(),
        principal_outstanding: 40000,
        unsettled: 0,
        created_at: 1_700_000_000,
        disbursed_at: Some(1_700_000_100),
        defaulted_at: None,
        closed_at: None,
    })
}

#[test]
fn an_update_keeps_the_contracts_names() {
    let json = |action: &Action| serde_json::to_value(action).unwrap();
    for action in [
        reserve(),
        copy(),
        ACTIVATE,
        Action::ReducePrincipal { outstanding: 5, amount: 2 },
        Action::Close { closed_at: 1 },
        Action::Decline,
        Action::Cancel,
        Action::MarkDefaulted { defaulted_at: 1 },
        Action::Reopen { unsettled: 5 },
        Action::Settle { unsettled: 5, amount: 2 },
        Action::Reconcile { closed_at: 1 },
    ] {
        assert_eq!(json(&action)["name"], action.name());
        assert_eq!(serde_json::from_value::<Action>(json(&action)).unwrap(), action);
    }
    assert!(serde_json::from_str::<Action>(r#"{"name":"open","args":{"imported":0}}"#).is_err());
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn nothing_is_queued_or_signed_while_the_registry_is_off() {
    let q = Queue::new(40).await;
    assert!(env::var_os("LOAN_REGISTRY_CONTRACT_ID").is_none());
    let loan = q.loan().await;
    let mut tx = q.pool.begin().await.unwrap();
    for action in [reserve(), ACTIVATE] {
        assert!(!record(&mut tx, loan, action).await.unwrap());
    }
    // The engine starts, and the signer finishes, even before migration 063. No
    // loan is reserved, none waits for it, and none says anything about it.
    sqlx::query("DROP TABLE loan_registry_jobs").execute(&mut *tx).await.unwrap();
    assert!(!record(&mut tx, loan, Action::Cancel).await.unwrap());
    assert!(!super::reserve(&mut tx, loan).await.unwrap());
    assert!(reserved(&mut tx, loan).await.unwrap());
    tx.rollback().await.unwrap();
    assert!(reservations(&q.pool, &[loan]).await.unwrap().is_empty());
    assert!(recorded(&q.pool, &[loan]).await.unwrap().is_empty());
    assert_eq!(coins_may_leave(&q.pool, loan).await, Ok(()));
    assert_eq!(ready(&q.pool).await, Ok(None));
    assert_eq!(drain(&q.pool).await, Ok(()));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM loan_registry_jobs WHERE loan_id=$1")
        .bind(loan)
        .fetch_one(&q.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);

    // Before migration 063 the old loans can already be listed, and nothing else.
    let rename = async |from: &str, to: &str| {
        sqlx::query(&format!("ALTER TABLE {from} RENAME TO {to}")).execute(&q.pool).await.unwrap();
    };
    rename("loan_registry_jobs", "not_there_yet").await;
    let copy = async |args: &[&str]| {
        import::run(&q.pool, &args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>()).await
    };
    let listed = copy(&[]).await;
    let refused = [copy(&["queue", "0"]).await, copy(&["compare"]).await];
    rename("not_there_yet", "loan_registry_jobs").await;
    assert_eq!(listed.1, 0);
    assert!(listed.0.contains("\nTo copy: ") && !listed.0.contains("loan-import queue"));
    for (words, status) in refused {
        assert_eq!((words.trim(), status), ("NOT DONE. Set LOAN_REGISTRY_CONTRACT_ID first.", 2));
    }
}

#[tokio::test]
#[ignore = "needs isolated PostgreSQL, Node and the locked Stellar SDK"]
async fn updates_are_sent_in_order_and_one_at_a_time() {
    let q = Queue::new(41).await;
    let (first, second) = (q.loan().await, q.loan().await);
    // A loan the contract never took is not reported to it.
    assert_eq!(q.queue(first, [ACTIVATE]).await, [false]);
    let paid = Action::ReducePrincipal { outstanding: 60000, amount: 60000 };
    assert_eq!(q.queue(first, [reserve(), ACTIVATE, paid]).await, [true; 3]);
    assert_eq!(q.queue(second, [reserve()]).await, [true]);
    // Reserved or copied in, and only once.
    for again in [reserve(), copy()] {
        let mut tx = q.pool.begin().await.unwrap();
        let again = enqueue(&mut tx, &q.contract, first, again).await;
        assert_eq!(again.unwrap_err().0, StatusCode::CONFLICT);
        tx.rollback().await.unwrap();
    }

    for expected in [
        "prepared queued queued | queued",
        "confirmed queued queued | queued",
        "confirmed prepared queued | queued",
        "confirmed confirmed queued | queued",
        "confirmed confirmed prepared | queued",
        "confirmed confirmed confirmed | queued",
        "confirmed confirmed confirmed | prepared",
        "confirmed confirmed confirmed | confirmed",
    ] {
        assert_eq!(q.step(None).await.unwrap(), Work::Advanced);
        assert_eq!(format!("{} | {}", q.states(first).await, q.states(second).await), expected);
    }
    assert_eq!(q.step(None).await.unwrap(), Work::Idle);
    let (hashes, ledgers, envelopes): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(DISTINCT tx_hash),count(ledger),count(envelope) FROM loan_registry_jobs WHERE contract_id=$1",
    )
    .bind(&q.contract)
    .fetch_one(&q.pool)
    .await
    .unwrap();
    assert_eq!((hashes, ledgers, envelopes), (4, 4, 0));
}

#[tokio::test]
#[ignore = "needs isolated PostgreSQL, Node and the locked Stellar SDK"]
async fn a_refusal_stops_only_its_own_loan() {
    let q = Queue::new(42).await;
    let (refused, other) = (q.loan().await, q.loan().await);
    q.queue(refused, [reserve(), Action::Cancel]).await;
    q.queue(other, [reserve(), ACTIVATE, Action::Close { closed_at: 1 }]).await;

    // Refused at the start: the loan isn't on the contract, so nothing follows.
    assert_eq!(q.step(Some(REFUSED)).await.unwrap(), Work::Advanced);
    assert_eq!(q.states(refused).await, "refused dropped");
    assert_eq!(q.queue(refused, [Action::Cancel]).await, [false]);
    let code: i32 = sqlx::query_scalar("SELECT refusal FROM loan_registry_jobs WHERE loan_id=$1 AND step=0")
        .bind(refused)
        .fetch_one(&q.pool)
        .await
        .unwrap();
    assert_eq!(code, REFUSED);

    // Refused later: the rest waits for a person, and stays on record.
    q.step(None).await.unwrap();
    q.step(None).await.unwrap();
    assert_eq!(q.step(Some(REFUSED)).await.unwrap(), Work::Advanced);
    assert_eq!(q.states(other).await, "confirmed refused queued");
    assert_eq!(q.queue(other, [Action::Cancel]).await, [true]);
    assert_eq!(q.step(None).await.unwrap(), Work::Idle);

    // Waiting for a person doesn't start the signer every minute.
    q.set("created_at=1").await;
    assert!(!q.starts().await);
    let third = q.loan().await;
    q.queue(third, [reserve()]).await;
    assert_eq!(q.step(None).await.unwrap(), Work::Advanced);
    assert_eq!(q.states(third).await, "prepared");
}

#[tokio::test]
#[ignore = "needs isolated PostgreSQL, Node and the locked Stellar SDK"]
async fn a_lost_update_is_signed_again_and_an_uncertain_one_is_not() {
    let q = Queue::new(43).await;
    let (first, second) = (q.loan().await, q.loan().await);
    q.queue(first, [reserve()]).await;
    q.queue(second, [reserve()]).await;
    let hash = async || -> Option<String> {
        sqlx::query_scalar("SELECT tx_hash FROM loan_registry_jobs WHERE loan_id=$1")
            .bind(first)
            .fetch_one(&q.pool)
            .await
            .unwrap()
    };
    q.step(None).await.unwrap();
    let signed = hash().await.unwrap();
    let envelope: String =
        sqlx::query_scalar("SELECT envelope FROM loan_registry_jobs WHERE loan_id=$1")
            .bind(first)
            .fetch_one(&q.pool)
            .await
            .unwrap();

    // On its way: everyone else waits for it, and it is asked about again soon.
    let pending = r#"printf '{"state":"pending"}'"#;
    assert_eq!(q.step_sh(pending).await.unwrap(), Work::Advanced);
    assert_eq!(q.step(None).await.unwrap(), Work::Leased);
    assert_eq!(q.states(second).await, "queued");

    // Its window is over and no node can say what happened: it is kept, and no
    // longer holds up the others.
    q.set("valid_until=CASE WHEN state='prepared' THEN 1 END,retry_at=0").await;
    assert_eq!(q.step(None).await.unwrap(), Work::Advanced);
    assert_eq!((q.states(first).await, q.states(second).await), ("prepared".into(), "prepared".into()));
    q.step(None).await.unwrap();
    assert_eq!(q.states(second).await, "confirmed");
    assert_eq!(q.step_sh(pending).await.unwrap(), Work::Advanced);
    assert_eq!((q.states(first).await, hash().await.as_ref()), ("prepared".into(), Some(&signed)));
    assert!(q.wait().await > 10);
    assert_eq!(q.step(None).await.unwrap(), Work::Idle);

    // Certain that it never took effect: a new transaction for the same update.
    q.set("retry_at=0").await;
    assert_eq!(q.step_sh(r#"printf '{"state":"lost"}'"#).await.unwrap(), Work::Advanced);
    assert_eq!((q.states(first).await, hash().await), ("queued".into(), None));
    assert!(q.wait().await > 10);
    // A signed transaction is stored only under its own hash.
    q.set("retry_at=0").await;
    let other = "0".repeat(64);
    let reply = format!(r#"printf '{{"state":"prepared","tx_hash":"{other}","envelope":"{envelope}"}}'"#);
    assert!(q.step_sh(&reply).await.is_err());
    assert_eq!((q.states(first).await, hash().await), ("queued".into(), None));
    q.set("retry_at=0").await;
    q.step(None).await.unwrap();
    q.step(None).await.unwrap();
    assert_eq!(q.states(first).await, "confirmed");
}

#[tokio::test]
#[ignore = "needs isolated PostgreSQL, Node and the locked Stellar SDK"]
async fn a_changed_or_failing_update_is_never_signed_and_lets_others_pass() {
    let q = Queue::new(44).await;
    let (first, second) = (q.loan().await, q.loan().await);
    q.queue(first, [reserve()]).await;
    let genuine: String = sqlx::query_scalar("SELECT call FROM loan_registry_jobs WHERE loan_id=$1")
        .bind(first)
        .fetch_one(&q.pool)
        .await
        .unwrap();
    for change in [
        "call=replace(call,'60000','90000')".to_owned(),
        "call=call||' '".to_owned(),
        format!("loan_id='{second}'"),
        "call_mac=repeat('0',64)".to_owned(),
        "action='import_loan'".to_owned(),
    ] {
        q.set(&format!("{change},retry_at=0")).await;
        assert!(q.step(None).await.is_err(), "signed after {change}");
        let seal = seal(&genuine).unwrap();
        q.set(&format!("call='{genuine}',call_mac='{seal}',loan_id='{first}',action='reserve'")).await;
        assert_eq!(q.states(first).await, "queued");
    }

    // The signer or the node is down. The update waits longer each time, and
    // the next one gets its turn.
    q.set("attempts=0,retry_at=0").await;
    q.queue(second, [reserve()]).await;
    for reply in ["exit 1", "printf nonsense", r#"printf '{"state":"confirmed","tx_hash":"x","ledger":1}'"#] {
        let before = q.wait().await;
        q.set("retry_at=0").await;
        assert!(q.step_sh(reply).await.is_err());
        assert!(q.wait().await > before.max(10));
        assert_eq!(q.states(first).await, "queued");
    }
    q.step(None).await.unwrap();
    q.step(None).await.unwrap();
    assert_eq!((q.states(first).await, q.states(second).await), ("queued".into(), "confirmed".into()));
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn two_signers_never_work_on_one_queue_at_once() {
    let q = Queue::new(45).await;
    q.queue(q.loan().await, [reserve()]).await;
    q.queue(q.loan().await, [reserve()]).await;
    let begun = Instant::now();
    let (slow, quick) = tokio::join!(q.step_sh("sleep 1; exit 1"), async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        q.step_sh("exit 1").await
    });
    assert!(slow.is_err() && begun.elapsed() >= Duration::from_secs(1));
    assert_eq!(quick.unwrap(), Work::Leased);
}

#[tokio::test]
#[ignore = "requires a fresh, disposable PLR_TEST_DATABASE_URL with all migrations"]
async fn the_signer_is_started_for_updates_left_waiting() {
    let q = Queue::new(46).await;
    assert!(!q.starts().await);
    q.queue(q.loan().await, [reserve(), ACTIVATE]).await;
    assert!(!q.starts().await, "the first minute is the signer's");
    q.set("created_at=1").await;
    assert!(q.starts().await);
    assert!(!q.starts().await, "once per minute, whichever instance asks");
    q.set("retry_at=0,leased_until=2100000000").await;
    assert!(!q.starts().await, "somebody is working on it");
}
