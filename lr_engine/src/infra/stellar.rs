//! Horizon-side verification of on-chain collateral movements.
//!
//! Whoever signs — the borrower for a `lock` or a `claim`, the vault admin for a
//! release or a seizure — the engine never trusts the claim that it happened. It
//! re-derives the truth from Horizon: the transaction must exist, have
//! succeeded, and show the native-XLM transfer it is supposed to have made.
//! The amount recorded is whatever the chain says moved, never what the client
//! posted.
//!
//! The confirmation handlers also check the network, contract event,
//! loan key, terms and current lock through the RPC evidence in `proof`.
//!
//! Env: HORIZON_URL (default testnet), COLLATERAL_CONTRACT_ID (C... address;
//! unset = XLM collateral loans are refused, failing closed like KYC storage).

use std::sync::OnceLock;

use base64::Engine as _;
use serde::{Deserialize, Deserializer};

/// Horizon writes `null` where a field has nothing to say — a contract call
/// that moved no coins carries `"asset_balance_changes": null`, not an empty
/// array and not an absent key. `#[serde(default)]` alone does NOT cover that:
/// it fills in a MISSING field, and an explicit null is a present one, so the
/// whole response fails to decode. Every optional field below goes through
/// this instead.
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("reqwest client")
    })
}

fn horizon_base() -> String {
    std::env::var("HORIZON_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://horizon-testnet.stellar.org".to_string())
}

/// The passphrase of the network this deployment works on.
fn network_passphrase() -> Result<&'static str, &'static str> {
    match std::env::var("STELLAR_NETWORK").as_deref() {
        Ok("public") => Ok("Public Global Stellar Network ; September 2015"),
        Ok("testnet") | Err(_) => Ok("Test SDF Network ; September 2015"),
        _ => Err("Unknown Stellar network configuration"),
    }
}

/// The vault new loans lock into. `None` = not configured. A loan that already
/// has a position keeps the vault written on it (`xlm_collateral.contract_id`).
pub fn contract_id() -> Option<String> {
    std::env::var("COLLATERAL_CONTRACT_ID")
        .ok()
        .filter(|v| v.len() == 56 && v.starts_with('C'))
}

/// Where seized collateral goes. Read from the environment rather than taken
/// from the request, so an admin signing a seizure cannot point the coins at
/// an address of their choosing — the same reason a release's destination is
/// the contract's business and not the caller's.
///
/// Returns the reason on failure rather than a bare `None`: "not configured"
/// is the wrong thing to say about a value that IS configured and wrong, and
/// an operator staring at a populated `.env` has no way to guess which.
pub fn treasury_address() -> Result<String, &'static str> {
    let value = std::env::var("TREASURY_ADDRESS")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or("No treasury address is configured — set TREASURY_ADDRESS to the Stellar account seized collateral should go to")?;

    // A Soroban `Address` is either an account (G) or a contract (C), and the
    // vault accepts both. A treasury contract is a legitimate choice; it just
    // has to be one that can move XLM out again.
    if value.len() != 56 || !(value.starts_with('G') || value.starts_with('C')) {
        return Err("TREASURY_ADDRESS isn't a Stellar address — it must be a 56-character G… account, or a C… contract that can hold and move XLM");
    }

    // The one destination that is never right. Coins sent to the vault arrive
    // with no `Lock` record behind them, and both ways out of that contract
    // require one — so they would be stranded there permanently.
    if contract_id().is_some_and(|vault| vault == value) {
        return Err("TREASURY_ADDRESS is the vault contract itself — seized coins sent there would have no lock record and could never be moved out again");
    }

    Ok(value)
}

#[derive(Deserialize)]
struct TxResponse {
    successful: bool,
}

#[derive(Deserialize)]
struct OperationsResponse {
    #[serde(rename = "_embedded")]
    embedded: Embedded,
}

#[derive(Deserialize)]
struct Embedded {
    records: Vec<Operation>,
}

#[derive(Deserialize)]
struct Operation {
    #[serde(rename = "type")]
    op_type: String,
    #[serde(default, deserialize_with = "null_default")]
    asset_balance_changes: Vec<BalanceChange>,
    /// The invocation's arguments as base64 XDR. The second one is the
    /// contract function's name — see `invoked_function`.
    #[serde(default, deserialize_with = "null_default")]
    parameters: Vec<Parameter>,
}

#[derive(Deserialize)]
struct Parameter {
    #[serde(rename = "type")]
    param_type: String,
    #[serde(default, deserialize_with = "null_default")]
    value: String,
}

/// Horizon decodes Soroban SAC movements into these for invoke_host_function
/// operations — which is what lets us verify the transfer from plain JSON
/// instead of parsing XDR.
#[derive(Deserialize)]
struct BalanceChange {
    #[serde(rename = "type")]
    change_type: String,
    asset_type: String,
    #[serde(default, deserialize_with = "null_default")]
    from: String,
    #[serde(default, deserialize_with = "null_default")]
    to: String,
    amount: String,
}

/// "250.1234567" XLM -> stroops (1 XLM = 10^7 stroops), string math only.
fn parse_stroops(value: &str) -> Result<i64, &'static str> {
    let (whole, frac) = match value.split_once('.') {
        Some((w, f)) => (w, f),
        None => (value, ""),
    };
    if whole.is_empty() || whole.len() > 12 || !whole.chars().all(|c| c.is_ascii_digit()) {
        return Err("Invalid on-chain amount");
    }
    if frac.len() > 7 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return Err("Invalid on-chain amount");
    }
    let whole: i64 = whole.parse().map_err(|_| "Invalid on-chain amount")?;
    let mut frac_val: i64 = 0;
    if !frac.is_empty() {
        frac_val = frac.parse().map_err(|_| "Invalid on-chain amount")?;
        frac_val *= 10i64.pow(7 - frac.len() as u32);
    }
    Ok(whole * 10_000_000 + frac_val)
}

/// Fetches a transaction's operations, having first established that the
/// transaction exists and succeeded. Shared by every verification below so
/// there is one description of "what Horizon said happened".
async fn succeeded_operations(tx_hash: &str) -> Result<Vec<Operation>, &'static str> {
    if tx_hash.len() != 64 || !tx_hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid transaction hash");
    }
    let base = horizon_base();

    let tx = http()
        .get(format!("{base}/transactions/{tx_hash}"))
        .send()
        .await
        .map_err(|e| {
            tracing::error!("horizon tx fetch: {e}");
            "Blockchain network unreachable"
        })?;
    if tx.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("Transaction not found on the network yet — try again shortly");
    }
    if !tx.status().is_success() {
        tracing::error!("horizon tx status {}", tx.status());
        return Err("Blockchain network unreachable");
    }
    let tx: TxResponse = tx.json().await.map_err(|e| {
        tracing::error!("horizon tx body: {e}");
        "Blockchain network unreachable"
    })?;
    if !tx.successful {
        return Err("That transaction failed on-chain");
    }

    let ops = http()
        .get(format!("{base}/transactions/{tx_hash}/operations?limit=50"))
        .send()
        .await
        .map_err(|e| {
            tracing::error!("horizon ops fetch: {e}");
            "Blockchain network unreachable"
        })?;
    if !ops.status().is_success() {
        tracing::error!("horizon ops status {}", ops.status());
        return Err("Blockchain network unreachable");
    }
    let ops: OperationsResponse = ops.json().await.map_err(|e| {
        tracing::error!("horizon ops body: {e}");
        "Blockchain network unreachable"
    })?;
    Ok(ops.embedded.records)
}

/// Sums the native transfers in `ops` that match a direction, in stroops.
/// `to` of `None` means "anywhere" — used where the destination is the
/// treasury address the admin configured rather than one the engine pinned.
fn native_transfer(ops: &[Operation], from: &str, to: Option<&str>) -> Result<(i64, String), &'static str> {
    let mut total: i64 = 0;
    let mut destination = String::new();
    for op in ops {
        if op.op_type != "invoke_host_function" {
            continue;
        }
        for change in &op.asset_balance_changes {
            if change.change_type == "transfer"
                && change.asset_type == "native"
                && change.from == from
                && to.is_none_or(|expected| change.to == expected)
            {
                if !destination.is_empty() && destination != change.to {
                    return Err("Vault transfers have different destinations");
                }
                total = total
                    .checked_add(parse_stroops(&change.amount)?)
                    .ok_or("Invalid on-chain amount")?;
                destination = change.to.clone();
            }
        }
    }
    Ok((total, destination))
}

/// Verifies `tx_hash` locked native XLM from `expected_from` into
/// `expected_contract`, returning the stroops that actually moved.
pub async fn verify_collateral_lock(
    tx_hash: &str,
    expected_from: &str,
    expected_contract: &str,
) -> Result<i64, &'static str> {
    let ops = succeeded_operations(tx_hash).await?;
    // Sum every native transfer wallet -> vault in this tx (there is exactly
    // one in a normal lock; summing keeps a multi-op tx honest either way).
    let (total, _) = native_transfer(&ops, expected_from, Some(expected_contract))?;
    if total <= 0 {
        return Err("No collateral transfer from your wallet was found in that transaction");
    }
    Ok(total)
}

/// What a release or a seizure actually moved out of the vault.
pub struct VaultMovement {
    pub stroops: i64,
    /// Where the coins went — the depositor for a release (the contract picks
    /// it, the admin cannot redirect it), the treasury for a seizure.
    pub to: String,
}

/// Verifies `tx_hash` moved native XLM OUT of the vault, returning how much
/// and to whom. This is the direction that matters: the contract refuses to
/// release anywhere but the recorded depositor, so a transfer leaving the
/// vault in a successful transaction is a movement the contract itself
/// authorized.
pub async fn verify_vault_movement(
    tx_hash: &str,
    contract: &str,
) -> Result<VaultMovement, &'static str> {
    let ops = succeeded_operations(tx_hash).await?;
    let (stroops, to) = native_transfer(&ops, contract, None)?;
    if stroops <= 0 {
        return Err("That transaction moved no collateral out of the vault");
    }
    Ok(VaultMovement { stroops, to })
}

/// The contract function a `Sym` parameter names.
///
/// Horizon hands invocation arguments back as base64 XDR, and the entry point
/// is the `Sym` among them. Decoding one value is cheap enough to do by hand:
/// an `ScVal` is a 4-byte discriminant (15 = SCV_SYMBOL) followed by a 4-byte
/// length and the ASCII, padded to a 4-byte boundary. Pulling in an XDR
/// dependency to read eleven characters would cost more than it explains.
fn symbol_value(value: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(value).ok()?;
    if bytes.len() < 8 || u32::from_be_bytes(bytes[0..4].try_into().ok()?) != 15 {
        return None;
    }
    let len = u32::from_be_bytes(bytes[4..8].try_into().ok()?) as usize;
    let end = 8usize.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    String::from_utf8(bytes[8..end].to_vec()).ok()
}

/// Verifies `tx_hash` successfully invoked `expected_fn` on a contract.
///
/// Used for the two movements that record an outcome without moving coins.
/// There is no transfer to check, so the entry point IS the check — which
/// matters most where an operator pastes a hash by hand: a real transaction
/// aimed at the wrong movement is a plausible mistake, and this is what
/// catches it. The contract's own ordering (no `release` without a recorded
/// repayment, no `seize` without a recorded default) is still what makes a
/// fabricated mark useless, since the movement after it would be refused.
pub async fn verify_contract_call(
    tx_hash: &str,
    expected_fn: &str,
) -> Result<(), &'static str> {
    let ops = succeeded_operations(tx_hash).await?;
    let invocations: Vec<&Operation> = ops
        .iter()
        .filter(|op| op.op_type == "invoke_host_function")
        .collect();
    if invocations.is_empty() {
        return Err("That transaction didn't invoke the vault contract");
    }

    // A named function among the invocation's arguments settles it. Horizon
    // occasionally returns parameters it can't decode; rather than accept a
    // transaction we couldn't read, say so.
    let called: Vec<String> = invocations
        .iter()
        .flat_map(|op| op.parameters.iter())
        .filter(|p| p.param_type == "Sym")
        .filter_map(|p| symbol_value(&p.value))
        .collect();
    if called.is_empty() {
        return Err("That transaction's contract call couldn't be read back from the network");
    }
    if !called.iter().any(|name| name == expected_fn) {
        return Err("That transaction called a different contract function than this movement");
    }
    Ok(())
}

fn rpc_base() -> String {
    std::env::var("SOROBAN_RPC_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://soroban-testnet.stellar.org".to_string())
}

/// One event the vault published, reduced to what reconciliation compares.
pub struct VaultEvent {
    /// `locked`, `recorded`, `released`, `seized` or `configured`.
    pub name: String,
    /// The loan it concerns, as the 32 hex digits of its reference. Empty on an
    /// event about the vault itself.
    pub loan_hex: String,
    pub tx_hash: String,
    /// Stroops, on the events that carry an amount.
    pub amount: Option<i64>,
    pub closed_at: String,
}

/// Every event the vault published inside the RPC's retention window, and the
/// window itself. A public node keeps about a week, so the window is exactly
/// how far back "nothing moved on chain that the database missed" can be said.
pub struct VaultEvents {
    pub events: Vec<VaultEvent>,
    pub from_ledger: i64,
    pub to_ledger: i64,
    pub from_time: i64,
    pub to_time: i64,
}

#[derive(Deserialize)]
struct RpcReply<T> {
    result: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcHealth {
    oldest_ledger: i64,
    oldest_ledger_close_time: String,
    latest_ledger_close_time: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventsPage {
    #[serde(default, deserialize_with = "null_default")]
    events: Vec<RawEvent>,
    #[serde(default, deserialize_with = "null_default")]
    cursor: String,
    latest_ledger: i64,
}

/// An event as the RPC returns it with `xdrFormat: "json"` — decoded values
/// rather than base64 XDR, which is what lets this stay dependency-free.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEvent {
    tx_hash: String,
    #[serde(default, deserialize_with = "null_default")]
    ledger_closed_at: String,
    #[serde(default, deserialize_with = "null_default")]
    topic_json: Vec<serde_json::Value>,
    #[serde(default, deserialize_with = "null_default")]
    value_json: serde_json::Value,
}

async fn rpc<T: for<'de> Deserialize<'de>>(
    method: &str,
    params: Option<serde_json::Value>,
) -> Result<T, &'static str> {
    let mut body = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method });
    if let Some(params) = params {
        body["params"] = params;
    }
    let reply = http()
        .post(rpc_base())
        // The public node's filter turned away a client that identified as a
        // stock HTTP library, so this one names itself.
        .header(reqwest::header::USER_AGENT, "primelendrow-engine")
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            tracing::error!("rpc {method}: {e}");
            "Blockchain network unreachable"
        })?;
    if !reply.status().is_success() {
        tracing::error!("rpc {method} status {}", reply.status());
        return Err("Blockchain network unreachable");
    }
    let reply: RpcReply<T> = reply.json().await.map_err(|e| {
        tracing::error!("rpc {method} body: {e}");
        "Blockchain network unreachable"
    })?;
    reply.result.ok_or("Blockchain network unreachable")
}

/// The ledger an RPC events cursor stands at. The cursor is a TOID — the ledger
/// sequence in its high 32 bits — then a dash and an event index.
fn cursor_ledger(cursor: &str) -> Option<i64> {
    let toid: i64 = cursor.split('-').next()?.parse().ok()?;
    Some(toid >> 32)
}

fn vault_event(raw: RawEvent) -> VaultEvent {
    let symbol_at = |i: usize, kind: &str| {
        raw.topic_json.get(i).and_then(|t| t[kind].as_str()).unwrap_or_default().to_string()
    };
    let amount = raw.value_json["map"]
        .as_array()
        .and_then(|fields| fields.iter().find(|f| f["key"]["symbol"] == "amount"))
        .and_then(|f| f["val"]["i128"].as_str())
        .and_then(|a| a.parse().ok());
    VaultEvent {
        name: symbol_at(0, "symbol"),
        loan_hex: symbol_at(1, "bytes"),
        tx_hash: raw.tx_hash,
        amount,
        closed_at: raw.ledger_closed_at,
    }
}

/// Every event `contract` published that the RPC still holds.
///
/// One request scans a bounded run of ledgers — about 10,000, well under a day
/// of a week-long window — and hands back a cursor where it stopped, so this
/// follows the cursor until it reaches the node's latest ledger.
pub async fn vault_events(contract: &str) -> Result<VaultEvents, &'static str> {
    let health: RpcHealth = rpc("getHealth", None).await?;
    // A little inside the window: the oldest ledger moves on while we ask, and
    // a start that has just fallen out of retention is refused outright.
    let from_ledger = health.oldest_ledger + 20;
    let filters = serde_json::json!([{ "type": "contract", "contractIds": [contract] }]);
    let mut params = serde_json::json!({
        "startLedger": from_ledger,
        "filters": filters,
        "pagination": { "limit": 200 },
        "xdrFormat": "json",
    });

    let mut events = Vec::new();
    // A week of ledgers is a dozen or so pages; a hundred means the node is
    // not advancing the cursor, and following it would never end.
    for _ in 0..100 {
        let page: EventsPage = rpc("getEvents", Some(params)).await?;
        events.extend(page.events.into_iter().map(vault_event));
        if cursor_ledger(&page.cursor).is_none_or(|scanned| scanned >= page.latest_ledger) {
            return Ok(VaultEvents {
                events,
                from_ledger,
                to_ledger: page.latest_ledger,
                from_time: health.oldest_ledger_close_time.parse().unwrap_or(0),
                to_time: health.latest_ledger_close_time.parse().unwrap_or(0),
            });
        }
        params = serde_json::json!({
            "filters": filters,
            "pagination": { "cursor": page.cursor, "limit": 200 },
            "xdrFormat": "json",
        });
    }
    Err("The vault's event history kept paging without reaching the latest ledger")
}

/// The transaction that returned this loan's collateral, for a borrower whose
/// browser lost the hash. Only as far back as the RPC keeps events.
pub async fn released_in(
    contract: &str,
    loan_id: uuid::Uuid,
) -> Result<Option<String>, &'static str> {
    let loan_hex = loan_id.simple().to_string();
    let scan = vault_events(contract).await?;
    Ok(scan
        .events
        .into_iter()
        .rev()
        .find(|e| e.name == "released" && e.loan_hex == loan_hex)
        .map(|e| e.tx_hash))
}

#[cfg(test)]
mod tests {
    use super::{cursor_ledger, parse_stroops, symbol_value, vault_event};

    #[test]
    fn reads_a_vault_event_as_the_rpc_returns_it() {
        // Trimmed from a lock the testnet RPC returned, xdrFormat json.
        let raw = serde_json::from_value(serde_json::json!({
            "txHash": "18e42a957fc52686127b160eb5ca72026b54e57339daa4987ff4c044e7395ab1",
            "ledgerClosedAt": "2026-09-16T15:25:47Z",
            "topicJson": [{ "symbol": "locked" }, { "bytes": "958177f02f7e4b20a3c5892097349930" }],
            "valueJson": { "map": [
                { "key": { "symbol": "amount" }, "val": { "i128": "5489478500" } },
                { "key": { "symbol": "principal_centavos" }, "val": { "i128": "500000" } }
            ] }
        }))
        .unwrap();
        let event = vault_event(raw);
        assert_eq!(event.name, "locked");
        assert_eq!(event.loan_hex, "958177f02f7e4b20a3c5892097349930");
        assert_eq!(event.amount, Some(5_489_478_500));
    }

    #[test]
    fn reads_the_ledger_an_events_cursor_stands_at() {
        // A cursor the testnet RPC returned, 10,000 ledgers past its start.
        assert_eq!(cursor_ledger("0020240364094881791-4294967295"), Some(4_712_576));
        assert_eq!(cursor_ledger(""), None);
    }

    #[test]
    fn reads_the_invoked_function_name() {
        // Exactly what Horizon returned for a mark_repaid invocation.
        assert_eq!(
            symbol_value("AAAADwAAAAttYXJrX3JlcGFpZAA="),
            Some("mark_repaid".to_string()),
        );
        // An Address parameter is discriminant 18, not 15 — not a symbol.
        assert_eq!(
            symbol_value("AAAAEgAAAAEihEBchmJNhlcOmiDyjY2FNSIwotabZ02K/Ftl/GMPaQ=="),
            None,
        );
        assert_eq!(symbol_value("not base64 at all"), None);
        // A length running past the end of the buffer must not panic.
        assert_eq!(symbol_value("AAAADwAAAH9hYg=="), None);
    }

    #[test]
    fn parses_xlm_amounts_to_stroops() {
        assert_eq!(parse_stroops("250.1234567"), Ok(2_501_234_567));
        assert_eq!(parse_stroops("1"), Ok(10_000_000));
        assert_eq!(parse_stroops("0.0000001"), Ok(1));
        assert!(parse_stroops("1.12345678").is_err());
        assert!(parse_stroops("-1").is_err());
    }
}

pub mod identity;
pub mod note;
pub mod proof;
pub mod read;
#[cfg(test)]
pub(crate) mod stand_in;
