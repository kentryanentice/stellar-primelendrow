//! Copies the loans that are older than the contract into it, before it takes
//! new ones. A person runs this as `lr_engine loan-import`, or through
//! `scripts/loan_import.sh` to keep the output. The API never does.
//!
//!   (nothing)   Shows which loans would be copied, and which can't be and why.
//!               Only reads, and works while the registry is off.
//!   queue N     Queues the copies for the signer, if there are still N of them.
//!   compare     Sets each loan as it was when it was queued beside what the
//!               contract says and what the engine says now. Only reads.
//!
//! Only loans that aren't over and whose borrower has an identity hash are
//! copied. Each copy is taken and queued under the lock on the loan's row, so
//! every later payment is queued behind it.
//!
//! Exit status: 0 all well, 1 something has to be looked at first, 2 not
//! finished, or it could not be done.
use super::*;
use crate::{api::lending::admin::reconcile::arrears, infra::stellar::read};
use serde_json::{Value, from_value, json};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

const USAGE: &str = "Use: loan-import, loan-import queue <number of loans>, or loan-import compare";

/// The exit status, or why the question couldn't be answered.
type Outcome = Result<i32, &'static str>;

pub(crate) async fn import(pool: &PgPool, args: &[String]) -> i32 {
    let (report, status) = run(pool, args).await;
    print!("{report}");
    status
}

/// The same, with what it prints.
pub(super) async fn run(pool: &PgPool, args: &[String]) -> (String, i32) {
    let mut out = String::new();
    let outcome = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => preview(pool, &mut out).await,
        ["queue", number] => match number.parse() {
            Ok(number) => queue(pool, number, &mut out).await,
            Err(_) => Err(USAGE),
        },
        ["compare"] => compare(pool, &mut out).await,
        _ => Err(USAGE),
    };
    let status = outcome.unwrap_or_else(|why| {
        let _ = writeln!(out, "\nNOT DONE. {}.", why.trim_end_matches('.'));
        2
    });
    (out, status)
}

/// A transaction the database itself refuses to write in.
pub(super) async fn reading(pool: &PgPool) -> Result<Transaction<'static, Postgres>, &'static str> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(|e| db_err(e, "loan import").1)
}

#[derive(sqlx::FromRow)]
struct Saved {
    id: Uuid,
    member_hash: Option<String>,
    product: String,
    principal: i64,
    rate_bps: i32,
    term_months: i16,
    policy_version: i64,
    status: String,
    principal_outstanding: i64,
    created_at: i64,
    disbursed_at: Option<i64>,
    defaulted_at: Option<i64>,
    closed_at: Option<i64>,
    vault: Option<String>,
    wallet: Option<String>,
}

/// These loans as the engine has them, or every loan that isn't over. A
/// borrower without an identity has an empty hash.
async fn loans(
    tx: &mut Transaction<'_, Postgres>,
    only: Option<&[Uuid]>,
) -> Result<Vec<(Uuid, Record)>, E> {
    // The end of a recovery is stored in `closed_at` too, but such a loan isn't
    // over. XLM that was never locked backs nothing.
    let saved: Vec<Saved> = sqlx::query_as(
        "SELECT l.id, encode(l.member_hash,'hex') member_hash, l.product, l.principal, l.rate_bps,
                l.term_months, l.policy_version, l.status, l.principal_outstanding, l.created_at,
                l.disbursed_at, l.defaulted_at,
                CASE WHEN l.status IN ('closed','reconciled') THEN l.closed_at END closed_at,
                c.contract_id vault, c.wallet_address wallet
           FROM public.loans l LEFT JOIN public.xlm_collateral c
             ON c.loan_id=l.id AND c.status IN ('locked','released','seized')
          WHERE CASE WHEN $1::uuid[] IS NULL
                     THEN l.status IN ('pending','active','defaulted','reconciling')
                     ELSE l.id=ANY($1) END
          ORDER BY l.created_at, l.id",
    )
    .bind(only)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| db_err(e, "loans to copy"))?;
    let mut loans = Vec::new();
    for l in saved {
        let unsettled = if l.status == "reconciling" { arrears(tx, l.id).await? } else { 0 };
        let terms = Terms {
            product: l.product,
            principal: l.principal,
            rate_bps: l.rate_bps,
            term_months: l.term_months,
            policy_version: l.policy_version,
        };
        let record = Record {
            member_hash: l.member_hash.unwrap_or_default(),
            terms,
            collateral: l.vault.zip(l.wallet).map(|(vault, wallet)| XlmLock { vault, wallet }),
            status: l.status,
            principal_outstanding: l.principal_outstanding,
            unsettled,
            created_at: l.created_at,
            disbursed_at: l.disbursed_at,
            defaulted_at: l.defaulted_at,
            closed_at: l.closed_at,
        };
        loans.push((l.id, record));
    }
    Ok(loans)
}

/// Why the contract can't take this loan as it stands. Its own rules, so that
/// they show up in the preview and not as a refusal.
fn obstacle(loan: &Record) -> Option<&'static str> {
    let fits = |amount| (0..=loan.terms.principal).contains(&amount);
    let settling = loan.status == "reconciling";
    let coins = match (loan.terms.product.as_str(), &loan.collateral) {
        ("deposit_backed", Some(_)) | ("xlm_collateral", None) => false,
        (_, Some(at)) => at.wallet.parse::<stellar_strkey::ed25519::PublicKey>().is_ok(),
        _ => true,
    };
    if loan.status == "pending" {
        Some("Not paid out yet. Its borrower has to cancel it and apply again.")
    } else if loan.member_hash.is_empty() {
        Some("Its borrower has no identity hash. It can still be repaid.")
    } else if loan.created_at <= 0
        || loan.disbursed_at.is_none()
        || loan.defaulted_at.is_some() == (loan.status == "active")
    {
        Some("Its dates don't fit its status.")
    } else if !fits(loan.principal_outstanding)
        || !fits(loan.unsettled)
        || (settling && loan.principal_outstanding != 0)
    {
        Some("Its balance doesn't fit its status.")
    } else if !coins {
        Some("Its XLM on record doesn't fit the kind of loan.")
    } else {
        None
    }
}

/// Every loan that isn't over, sorted by what happens to it.
struct Plan {
    /// To copy, with the contract's error number if it refused it before.
    copy: Vec<(Uuid, Record, Option<i32>)>,
    /// On the contract or on its way there, with the state of that update.
    sent: Vec<(Uuid, Record, String)>,
    left: Vec<(Uuid, Record, &'static str)>,
}

async fn plan(tx: &mut Transaction<'_, Postgres>, contract: Option<&str>) -> Result<Plan, E> {
    // While the registry is off the queue may not even exist.
    let started: Vec<(Uuid, String, Option<i32>)> = match contract {
        Some(contract) => sqlx::query_as(
            "SELECT loan_id, state, refusal FROM public.loan_registry_jobs
              WHERE contract_id=$1 AND step=0",
        )
        .bind(contract)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| db_err(e, "copied loans"))?,
        None => Vec::new(),
    };
    let mut started: HashMap<_, _> =
        started.into_iter().map(|(loan, state, code)| (loan, (state, code))).collect();
    let loans = loans(tx, None).await?;

    // The contract keeps one unfinished loan per member and one member per
    // wallet. It would take whichever came first, so a person has to choose.
    let mut members: HashMap<String, usize> = HashMap::new();
    let mut wallets: HashMap<String, HashSet<String>> = HashMap::new();
    for (_, loan) in loans.iter().filter(|(_, loan)| obstacle(loan).is_none()) {
        *members.entry(loan.member_hash.clone()).or_default() += 1;
        if let Some(at) = &loan.collateral {
            wallets.entry(at.wallet.clone()).or_default().insert(loan.member_hash.clone());
        }
    }
    let shared = |loan: &Record| {
        if members.get(&loan.member_hash).is_some_and(|loans| *loans > 1) {
            Some("Its borrower has another loan that isn't over, and the contract takes one. Finish one of them first.")
        } else if loan.collateral.as_ref().is_some_and(|at| wallets.get(&at.wallet).is_some_and(|m| m.len() > 1)) {
            Some("Its wallet also backs another member's loan. Finish one of them first.")
        } else {
            None
        }
    };

    let mut plan = Plan { copy: Vec::new(), sent: Vec::new(), left: Vec::new() };
    for (id, loan) in loans {
        match started.remove(&id) {
            Some((state, None)) => plan.sent.push((id, loan, state)),
            before => match obstacle(&loan).or_else(|| shared(&loan)) {
                Some(why) => plan.left.push((id, loan, why)),
                None => plan.copy.push((id, loan, before.and_then(|(_, code)| code))),
            },
        }
    }
    Ok(plan)
}

fn pesos(centavos: i64) -> String {
    format!("₱{}.{:02}", centavos / 100, centavos % 100)
}

/// One loan on one line.
fn summary(id: Uuid, loan: &Record) -> String {
    let owed = match loan.status.as_str() {
        "pending" => "nothing paid out".to_owned(),
        "reconciling" => format!("{} left to settle", pesos(loan.unsettled)),
        _ => format!("{} still owed", pesos(loan.principal_outstanding)),
    };
    format!("  {id}  {:<14}  {:<11}  {owed} of {}", loan.terms.product, loan.status, pesos(loan.terms.principal))
}

impl Plan {
    fn print(&self, out: &mut String) {
        let _ = writeln!(out, "To copy: {}", self.copy.len());
        for (id, loan, refused) in &self.copy {
            let _ = writeln!(out, "{}", summary(*id, loan));
            if let Some(code) = refused {
                let _ = writeln!(out, "    The contract refused it before, with error {code}. It will be sent again.");
            }
        }
        let _ = writeln!(out, "\nCan't be copied: {}", self.left.len());
        for (id, loan, why) in &self.left {
            let _ = writeln!(out, "{}\n    {why}", summary(*id, loan));
        }
        if !self.sent.is_empty() {
            let _ = writeln!(out, "\nAlready sent: {}", self.sent.len());
            for (id, loan, state) in &self.sent {
                let _ = writeln!(out, "{}  {state}", summary(*id, loan));
            }
        }
    }
}

async fn preview(pool: &PgPool, out: &mut String) -> Outcome {
    let contract = ready(pool).await?;
    let mut tx = reading(pool).await?;
    let plan = plan(&mut tx, contract.as_deref()).await.map_err(|e| e.1)?;
    // Not part of the copy, but the contract won't know about these coins.
    let coins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.xlm_collateral c JOIN public.loans l ON l.id=c.loan_id
          WHERE c.status='locked' AND l.status IN ('closed','reconciled','declined','cancelled')",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db_err(e, "finished loans with XLM").1)?;
    let _ = writeln!(out, "Loans to copy into the loan registry. Nothing is changed by this.\n");
    plan.print(out);
    if coins > 0 {
        let _ = writeln!(out, "\nFinished loans with XLM still in the vault: {coins}. They aren't copied.");
    }
    let next = match (contract, plan.copy.len()) {
        (_, 0) => "There is nothing to copy.".to_owned(),
        (None, _) => "The registry is off, so nothing can be queued yet.".to_owned(),
        (Some(_), loans) => format!("To queue them: loan-import queue {loans}"),
    };
    let _ = writeln!(out, "\n{next}");
    Ok(0)
}

#[derive(Deserialize)]
struct Config {
    identity_registry: String,
    open: bool,
    imported: i64,
}

async fn config(contract: &str) -> Result<Config, &'static str> {
    let (config, _) = read::view(contract, "get_config", &[]).await?;
    let config: Config =
        from_value(config).map_err(|_| "LOAN_REGISTRY_CONTRACT_ID isn't a loan registry")?;
    if config.identity_registry != identity::contract()? {
        return Err("The loan registry asks a different credit identity contract");
    }
    Ok(config)
}

async fn queue(pool: &PgPool, number: usize, out: &mut String) -> Outcome {
    let contract = ready(pool).await?.ok_or("Set LOAN_REGISTRY_CONTRACT_ID first")?;
    if !identity::same_secret(pool).await? {
        return Err("KYC_HASH_SECRET isn't the one the engine uses, so nothing queued here would be signed");
    }
    if config(&contract).await?.open {
        return Err("The contract is open already, so it takes no more old loans");
    }
    let mut tx = reading(pool).await?;
    let found = plan(&mut tx, Some(&contract)).await.map_err(|e| e.1)?;
    drop(tx);
    if found.copy.len() != number {
        found.print(out);
        let _ = writeln!(out, "\nNothing was queued: there are {} loans to copy now, not {number}.", found.copy.len());
        return Ok(1);
    }
    let mut queued = 0;
    for (loan, ..) in found.copy {
        let done = queue_one(pool, &contract, loan).await.map_err(|e| e.1)?;
        queued += usize::from(done);
        let said = if done { "queued" } else { "left out, because it changed just now" };
        let _ = writeln!(out, "  {loan}  {said}");
    }
    let _ = writeln!(out, "\nQueued {queued} of {number}. The signer starts within about two minutes. Then run: loan-import compare");
    Ok(i32::from(queued != number))
}

/// Queue one loan exactly as it stands. Whatever changes it waits for the lock
/// taken here, and is queued after it.
async fn queue_one(pool: &PgPool, contract: &str, loan: Uuid) -> Result<bool, E> {
    let failed = |e| db_err(e, "queue old loan");
    let mut tx = pool.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED").await.map_err(failed)?;
    sqlx::query("SELECT 1 FROM public.loans WHERE id=$1 FOR UPDATE")
        .bind(loan)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    let now = plan(&mut tx, Some(contract)).await?.copy.into_iter().find(|(id, ..)| *id == loan);
    let Some((_, record, refused)) = now else {
        return Ok(false);
    };
    if refused.is_some() {
        // The contract never took it, so none of this reached the ledger.
        sqlx::query(
            "DELETE FROM public.loan_registry_jobs
              WHERE loan_id=$1 AND contract_id=$2 AND state IN ('refused','dropped')",
        )
        .bind(loan)
        .bind(contract)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    }
    let queued = enqueue(&mut tx, contract, loan, Action::ImportLoan(record)).await?;
    tx.commit().await.map_err(failed)?;
    Ok(queued)
}

/// The contract's own record of a copied loan, in the engine's spelling.
fn stored(mut loan: Value) -> Option<Record> {
    let status = loan["status"][0].as_str()?.to_lowercase();
    let product = match loan["terms"]["product"][0].as_str()? {
        "DepositBacked" => "deposit_backed",
        "XlmCollateral" => "xlm_collateral",
        "Guarantor" => "guarantor",
        _ => return None,
    };
    let collateral = match loan["collateral"][0].as_str()? {
        "None" => Value::Null,
        "Xlm" => loan["collateral"][1].take(),
        _ => return None,
    };
    loan["status"] = json!(status);
    loan["terms"]["product"] = json!(product);
    loan["collateral"] = collateral;
    let fields = loan.as_object_mut()?;
    // Set by the contract itself, and only on a loan that was copied in.
    fields.remove("imported_at")?.as_i64()?;
    fields.remove("updated_at")?;
    from_value(loan).ok()
}

/// The first of `Record::lines`, which nothing may ever change.
const FIXED: usize = 10;

impl Record {
    /// Every field in words. Two loans are the same only if all of these are.
    fn lines(&self) -> [(&'static str, String); 15] {
        let date = |at: Option<i64>| {
            at.map_or("-".to_owned(), |at| {
                chrono::DateTime::from_timestamp(at, 0)
                    .map_or_else(|| at.to_string(), |at| at.format("%Y-%m-%d %H:%M:%S").to_string())
            })
        };
        let (vault, wallet) = match &self.collateral {
            Some(at) => (at.vault.clone(), at.wallet.clone()),
            None => ("-".into(), "-".into()),
        };
        [
            ("Member hash", self.member_hash.clone()),
            ("Kind of loan", self.terms.product.clone()),
            ("Principal", pesos(self.terms.principal)),
            ("Rate per month", format!("{}.{:02}%", self.terms.rate_bps / 100, self.terms.rate_bps % 100)),
            ("Months", self.terms.term_months.to_string()),
            ("Rules version", self.terms.policy_version.to_string()),
            ("Vault", vault),
            ("Wallet", wallet),
            ("Applied", date(Some(self.created_at))),
            ("Paid out", date(self.disbursed_at)),
            ("Status", self.status.clone()),
            ("Still owed", pesos(self.principal_outstanding)),
            ("Left to settle", pesos(self.unsettled)),
            ("Defaulted", date(self.defaulted_at)),
            ("Finished", date(self.closed_at)),
        ]
    }
}

/// Hashes and addresses are compared whole and shown by their two ends.
fn short(value: &str) -> String {
    if value.len() < 56 {
        return value.to_owned();
    }
    format!("{}...{}", &value[..8], &value[value.len() - 8..])
}

#[derive(sqlx::FromRow)]
struct Copied {
    loan_id: Uuid,
    state: String,
    refusal: Option<i32>,
    call: String,
    call_mac: String,
    /// Later updates of this loan: still to be sent, confirmed and refused.
    waiting: i64,
    since: i64,
    refused: i64,
}

/// What `compare` found out about one loan.
#[derive(Default)]
struct Verdict {
    problems: Vec<String>,
    waiting: bool,
}

impl Copied {
    /// Compare the loan when it was queued, on the contract, and here now.
    async fn check(&self, contract: &str, now: &Record, latest: i64, out: &mut String) -> Result<Verdict, &'static str> {
        let mut verdict = Verdict::default();
        let mut problem = |what: &str| verdict.problems.push(format!("{}: {what}", self.loan_id));
        let _ = writeln!(out, "\nLoan {}", self.loan_id);
        let genuine = seal(&self.call).is_some_and(|mac| mac == self.call_mac);
        let call = serde_json::from_str::<Call>(&self.call).ok().filter(|call| {
            genuine && call.contract == contract && call.loan_id == self.loan_id
        });
        let Some(Call { action: Action::ImportLoan(before), .. }) = call else {
            problem("the queued copy was changed by hand");
            return Ok(verdict);
        };
        match self.state.as_str() {
            "confirmed" => {}
            "refused" => {
                problem(&format!("the contract refused it with error {}", self.refusal.unwrap_or(0)));
                return Ok(verdict);
            }
            _ => {
                let _ = writeln!(out, "  Not on the contract yet.");
                verdict.waiting = true;
                return Ok(verdict);
            }
        }
        let (answer, ledger) = read::view(contract, "get_loan", &[self.loan_id.as_bytes()]).await?;
        if i64::from(ledger) < latest {
            return Err("The Stellar node is behind. Try again in a minute");
        }
        let Some(after) = stored(answer) else {
            problem("the contract has no copied loan under this ID");
            return Ok(verdict);
        };

        // Every column is compared before the balances are given a pass for
        // updates that came later.
        let _ = writeln!(out, "  {:<16}{:<24}{:<24}In the engine now", "", "Before", "On the contract");
        let (mut moved, mut differs) = (Vec::new(), Vec::new());
        let columns = before.lines().into_iter().zip(after.lines()).zip(now.lines());
        for (n, (((name, before), (_, after)), (_, now))) in columns.enumerate() {
            if before != after && (n < FIXED || self.since == 0) {
                moved.push(name);
            }
            if after != now && (n < FIXED || self.waiting == 0) {
                differs.push(name);
            }
            let line = format!("  {name:<16}{:<24}{:<24}{:<24}", short(&before), short(&after), short(&now));
            let _ = writeln!(out, "{}", line.trim_end());
        }
        if !moved.is_empty() {
            problem(&format!("changed while it was copied: {}", moved.join(", ")));
        }
        if !differs.is_empty() {
            problem(&format!("the contract and the engine disagree: {}", differs.join(", ")));
        }
        if self.refused > 0 {
            problem("the contract refused a later update");
        }
        if self.since > 0 {
            let _ = writeln!(out, "  Later updates on the contract: {}", self.since);
        }
        if self.waiting > 0 {
            let _ = writeln!(out, "  Later updates not sent yet: {}", self.waiting);
            // Those behind a refused one never will be.
            verdict.waiting = self.refused == 0;
        }
        Ok(verdict)
    }
}

async fn compare(pool: &PgPool, out: &mut String) -> Outcome {
    let contract = ready(pool).await?.ok_or("Set LOAN_REGISTRY_CONTRACT_ID first")?;
    let mut tx = reading(pool).await?;
    let copies: Vec<Copied> = sqlx::query_as(
        "SELECT j.loan_id, j.state, j.refusal, j.call, j.call_mac, u.*
           FROM public.loan_registry_jobs j CROSS JOIN LATERAL (
                SELECT count(*) FILTER (WHERE state IN ('queued','prepared')) waiting,
                       count(*) FILTER (WHERE state='confirmed') since,
                       count(*) FILTER (WHERE state='refused') refused
                  FROM public.loan_registry_jobs l
                 WHERE l.loan_id=j.loan_id AND l.contract_id=j.contract_id AND l.step>0) u
          WHERE j.contract_id=$1 AND j.action='import_loan' ORDER BY j.id",
    )
    .bind(&contract)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db_err(e, "copied loans").1)?;
    let latest: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(ledger),0) FROM public.loan_registry_jobs WHERE contract_id=$1",
    )
    .bind(&contract)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db_err(e, "latest loan registry ledger").1)?;
    let ids: Vec<Uuid> = copies.iter().map(|copy| copy.loan_id).collect();
    let now: HashMap<Uuid, Record> =
        loans(&mut tx, Some(&ids)).await.map_err(|e| e.1)?.into_iter().collect();
    let left = plan(&mut tx, Some(&contract)).await.map_err(|e| e.1)?.copy.len();
    // The contract is asked without a transaction open.
    drop(tx);

    let config = config(&contract).await?;
    let _ = writeln!(out, "Copied loans, before and after. Times are UTC.\nContract {contract}");
    let mut problems = Vec::new();
    let mut waiting = 0;
    for copy in &copies {
        let verdict = copy.check(&contract, &now[&copy.loan_id], latest, out).await?;
        problems.extend(verdict.problems);
        waiting += usize::from(verdict.waiting);
    }
    let confirmed = copies.iter().filter(|copy| copy.state == "confirmed").count();
    let settled = copies.iter().all(|copy| matches!(copy.state.as_str(), "confirmed" | "refused"));
    if settled && config.imported != i64::try_from(confirmed).unwrap_or(-1) {
        problems.push(format!("The contract counts {} copied loans and the queue {confirmed}", config.imported));
    }
    let door = if config.open { "open" } else { "not open yet" };
    let _ = writeln!(out, "\nCopied {confirmed} of {}. The contract counts {} and is {door}.", copies.len(), config.imported);
    if !problems.is_empty() {
        let _ = writeln!(out, "NOT THE SAME:");
        for problem in &problems {
            let _ = writeln!(out, "  {problem}");
        }
        return Ok(1);
    }
    if waiting > 0 {
        let _ = writeln!(out, "NOT FINISHED. Loans with updates still to be sent: {waiting}. Run this again in a few minutes.");
        return Ok(2);
    }
    if left > 0 && !config.open {
        let _ = writeln!(out, "NOT FINISHED. Loans still to be queued: {left}.");
        return Ok(2);
    }
    let _ = writeln!(out, "ALL THE SAME.");
    if !config.open {
        let _ = writeln!(out, "The contract can be opened with the number {confirmed}.");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the test below and `loan_registry.test.mjs` both expect of the same
    /// loan: an XLM loan that is being settled, copied into the real contract.
    const SETTLING: &str = "AAAAEQAAAAEAAAAMAAAADwAAAAljbG9zZWRfYXQAAAAAAAABAAAADwAAAApjb2xsYXRlcmFsAAAAAAAQAAAAAQAAAAIAAAAPAAAAA1hsbQAAAAARAAAAAQAAAAIAAAAPAAAABXZhdWx0AAAAAAAAEgAAAAEZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGRkZGQAAAA8AAAAGd2FsbGV0AAAAAAASAAAAAAAAAAAGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgYGBgAAAA8AAAAKY3JlYXRlZF9hdAAAAAAABQAAAABlU83YAAAADwAAAAxkZWZhdWx0ZWRfYXQAAAAFAAAAAGVT3XgAAAAPAAAADGRpc2J1cnNlZF9hdAAAAAUAAAAAZVPRwAAAAA8AAAALaW1wb3J0ZWRfYXQAAAAABQAAAABlU/EAAAAADwAAAAttZW1iZXJfaGFzaAAAAAANAAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAAAADwAAABVwcmluY2lwYWxfb3V0c3RhbmRpbmcAAAAAAAAKAAAAAAAAAAAAAAAAAAAAAAAAAA8AAAAGc3RhdHVzAAAAAAAQAAAAAQAAAAEAAAAPAAAAC1JlY29uY2lsaW5nAAAAAA8AAAAFdGVybXMAAAAAAAARAAAAAQAAAAUAAAAPAAAADnBvbGljeV92ZXJzaW9uAAAAAAAFAAAAAAAAAAEAAAAPAAAACXByaW5jaXBhbAAAAAAAAAoAAAAAAAAAAAAAAAAAB6EgAAAADwAAAAdwcm9kdWN0AAAAABAAAAABAAAAAQAAAA8AAAANWGxtQ29sbGF0ZXJhbAAAAAAAAA8AAAAIcmF0ZV9icHMAAAADAAAAyAAAAA8AAAALdGVybV9tb250aHMAAAAAAwAAAAMAAAAPAAAACXVuc2V0dGxlZAAAAAAAAAoAAAAAAAAAAAAAAAAAAC7gAAAADwAAAAp1cGRhdGVkX2F0AAAAAAAFAAAAAGVT8QA=";

    fn settling() -> Record {
        Record {
            member_hash: "01".repeat(32),
            terms: Terms {
                product: "xlm_collateral".into(),
                principal: 500_000,
                rate_bps: 200,
                term_months: 3,
                policy_version: 1,
            },
            collateral: Some(XlmLock {
                vault: format!("{}", stellar_strkey::Contract([25; 32])),
                wallet: format!("{}", stellar_strkey::ed25519::PublicKey([6; 32])),
            }),
            status: "reconciling".into(),
            principal_outstanding: 0,
            unsettled: 12_000,
            created_at: 1_699_991_000,
            disbursed_at: Some(1_699_992_000),
            defaulted_at: Some(1_699_995_000),
            closed_at: None,
        }
    }

    #[test]
    fn the_contracts_own_record_is_read_back_field_for_field() {
        let answer = read::decoded(SETTLING).unwrap();
        assert_eq!(stored(answer.clone()), Some(settling()));
        // Not a loan, not one that was copied in, or not in a shape known here.
        assert_eq!(stored(Value::Null), None);
        for (field, value) in [
            ("imported_at", Value::Null),
            ("collateral", json!(["Bank"])),
            ("status", json!("Active")),
            ("principal_outstanding", json!("0")),
            ("another", json!(1)),
        ] {
            let mut other = answer.clone();
            other[field] = value;
            assert_eq!(stored(other), None, "{field}");
        }
    }

    #[test]
    fn a_loan_the_contract_would_refuse_is_left_out() {
        type Change<'a> = &'a dyn Fn(&mut Record);
        let changed = |change: Change| {
            let mut loan = settling();
            change(&mut loan);
            obstacle(&loan)
        };
        let fine: [Change; 6] = [
            &|_| {},
            &|l| l.unsettled = 0,
            &|l| l.terms.product = "guarantor".into(),
            &|l| (l.terms.product, l.collateral) = ("guarantor".into(), None),
            &|l| (l.status, l.principal_outstanding, l.unsettled) = ("defaulted".into(), 500_000, 0),
            &|l| {
                (l.status, l.defaulted_at) = ("active".into(), None);
                (l.principal_outstanding, l.unsettled) = (1, 0);
            },
        ];
        for change in fine {
            assert_eq!(changed(change), None);
        }
        let refused: [(&str, Change); 12] = [
            ("Not paid out yet", &|l| l.status = "pending".into()),
            ("Its borrower has no identity hash", &|l| l.member_hash.clear()),
            ("Its dates", &|l| l.created_at = 0),
            ("Its dates", &|l| l.disbursed_at = None),
            ("Its dates", &|l| l.defaulted_at = None),
            ("Its dates", &|l| l.status = "active".into()),
            ("Its balance", &|l| l.principal_outstanding = 1),
            ("Its balance", &|l| l.unsettled = 500_001),
            ("Its balance", &|l| (l.status, l.principal_outstanding) = ("defaulted".into(), 500_001)),
            ("Its XLM", &|l| l.collateral = None),
            ("Its XLM", &|l| l.terms.product = "deposit_backed".into()),
            ("Its XLM", &|l| l.collateral.as_mut().unwrap().wallet = format!("G{}", "D".repeat(55))),
        ];
        for (words, change) in refused {
            assert!(changed(change).is_some_and(|why| why.starts_with(words)), "{words}");
        }
    }
}
