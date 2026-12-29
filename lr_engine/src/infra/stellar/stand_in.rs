//! Stellar's side of a loan, played on this machine for the checks that
//! scripts/check_integration.sh runs. It answers what the engine asks the
//! network about a credit identity and about a collateral lock, over the same
//! HTTP the engine really uses. Nothing here reaches a real network.
use super::proof::{Position, number, symbol};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use stellar_xdr::{
    ContractDataDurability, ContractDataEntry, ContractEvent, ContractEventBody, ContractEventType,
    ContractEventV0, ExtensionPoint, HostFunction, LedgerEntryChanges, LedgerEntryData, LedgerKey,
    LedgerKeyContractData, Limits, OperationBody, OperationMetaV2, ReadXdr, ScAddress, ScMapEntry,
    ScVal, TransactionEnvelope, TransactionMeta, TransactionMetaV4, VecM, WriteXdr,
};
use uuid::Uuid;

#[derive(Default)]
struct Chain {
    /// What the credit identity contract says about each member. `None` is a
    /// network that doesn't answer; a member never mentioned is `Unknown`, as
    /// on the real contract.
    said: HashMap<Vec<u8>, Option<&'static str>>,
    ledger: u32,
    asked: usize,
    /// Database transactions seen open while the contract was being asked.
    held: i64,
    locks: HashMap<String, Lock>,
}

struct Lock {
    operations: Value,
    receipt: Value,
    key: String,
    entry: String,
}

#[derive(Clone)]
pub(crate) struct Network {
    pool: PgPool,
    chain: Arc<Mutex<Chain>>,
}

impl Network {
    /// Listens where `SOROBAN_RPC_URL` and `HORIZON_URL` point, which has to be
    /// this machine: without that the engine would be asking the real network.
    pub(crate) async fn start(pool: &PgPool) -> Self {
        let here = |url: String| -> SocketAddr {
            url.strip_prefix("http://").unwrap().parse().unwrap()
        };
        let address = here(super::rpc_base());
        assert!(address.ip().is_loopback());
        assert_eq!(here(super::horizon_base()), address);
        let network = Self {
            pool: pool.clone(),
            chain: Arc::new(Mutex::new(Chain { ledger: 100_000, ..Chain::default() })),
        };
        let app = Router::new()
            .route("/", post(rpc))
            .route("/transactions/{hash}", get(transaction))
            .route("/transactions/{hash}/operations", get(operations))
            .with_state(network.clone());
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        network
    }

    pub(crate) fn says(&self, member: &[u8], status: Option<&'static str>) {
        self.chain.lock().unwrap().said.insert(member.to_vec(), status);
    }

    pub(crate) fn at_ledger(&self, ledger: u32) {
        self.chain.lock().unwrap().ledger = ledger;
    }

    /// How many times the credit identity contract was asked.
    pub(crate) fn asked(&self) -> usize {
        self.chain.lock().unwrap().asked
    }

    pub(crate) fn held(&self) -> i64 {
        self.chain.lock().unwrap().held
    }

    /// The borrower's signed lock, as `hash`, in `vault`.
    pub(crate) fn lock(&self, hash: &str, vault: &str, loan: Uuid, p: &Position<'_>) {
        let limits = || Limits { depth: 100, len: 64 * 1024 };
        let vault_address: ScAddress = vault.parse().unwrap();
        let ScAddress::Contract(vault_id) = vault_address.clone() else {
            panic!("a vault is a contract");
        };
        let depositor = ScVal::Address(p.wallet.parse().unwrap());
        let loan = ScVal::Bytes(loan.as_bytes().to_vec().try_into().unwrap());
        let event = ContractEvent {
            ext: ExtensionPoint::V0,
            contract_id: Some(vault_id),
            type_: ContractEventType::Contract,
            body: ContractEventBody::V0(ContractEventV0 {
                topics: vec![symbol("locked"), loan.clone()].try_into().unwrap(),
                data: map(vec![
                    ("depositor", depositor.clone()),
                    ("amount", number(p.amount)),
                    ("principal_centavos", number(p.principal)),
                    ("php_per_xlm_centavos", number(p.price)),
                ]),
            }),
        };
        let nothing = || LedgerEntryChanges(VecM::default());
        let meta = TransactionMeta::V4(TransactionMetaV4 {
            ext: ExtensionPoint::V0,
            tx_changes_before: nothing(),
            operations: vec![OperationMetaV2 {
                ext: ExtensionPoint::V0,
                changes: nothing(),
                events: vec![event].try_into().unwrap(),
            }]
            .try_into()
            .unwrap(),
            tx_changes_after: nothing(),
            soroban_meta: None,
            events: VecM::default(),
            diagnostic_events: VecM::default(),
        });
        let key = ScVal::Vec(Some(vec![symbol("Lock"), loan].try_into().unwrap()));
        let entry = LedgerEntryData::ContractData(ContractDataEntry {
            ext: ExtensionPoint::V0,
            contract: vault_address.clone(),
            key: key.clone(),
            durability: ContractDataDurability::Persistent,
            val: map(vec![
                ("state", ScVal::U32(0)),
                ("depositor", depositor),
                ("amount", number(p.amount)),
                ("principal_centavos", number(p.principal)),
                ("ratio_bps", number(p.ratio.into())),
                (
                    "quote",
                    map(vec![
                        ("php_per_xlm_centavos", number(p.price)),
                        ("usd_per_xlm_e8", number(p.usd_xlm)),
                        ("php_per_usd_centavos", number(p.php_usd)),
                    ]),
                ),
            ]),
        });
        let key = LedgerKey::ContractData(LedgerKeyContractData {
            contract: vault_address,
            key,
            durability: ContractDataDurability::Persistent,
        });
        let coins = format!("{}.{:07}", p.amount / 10_000_000, p.amount % 10_000_000);
        let lock = Lock {
            operations: json!({"_embedded": {"records": [{
                "type": "invoke_host_function",
                "asset_balance_changes": [{"type": "transfer", "asset_type": "native",
                    "from": p.wallet, "to": vault, "amount": coins}],
            }]}}),
            receipt: json!({"status": "SUCCESS", "ledger": 1,
                "resultMetaXdr": meta.to_xdr_base64(limits()).unwrap()}),
            key: key.to_xdr_base64(limits()).unwrap(),
            entry: entry.to_xdr_base64(limits()).unwrap(),
        };
        self.chain.lock().unwrap().locks.insert(hash.to_owned(), lock);
    }

    /// The contract's `status`, for whoever the engine's own envelope names.
    async fn status(&self, envelope: &str) -> Option<Value> {
        let limits = || Limits { depth: 100, len: 64 * 1024 };
        let TransactionEnvelope::Tx(sent) =
            TransactionEnvelope::from_xdr_base64(envelope, limits()).unwrap()
        else {
            panic!("expected an ordinary transaction");
        };
        let OperationBody::InvokeHostFunction(call) = &sent.tx.operations[0].body else {
            panic!("expected a contract call");
        };
        let HostFunction::InvokeContract(call) = &call.host_function else {
            panic!("expected a contract call");
        };
        let registry = std::env::var("CREDIT_IDENTITY_CONTRACT_ID").unwrap();
        assert_eq!(call.contract_address.to_string(), registry);
        assert_eq!(call.function_name.0.as_slice(), b"status");
        let [ScVal::Bytes(member)] = call.args.as_slice() else {
            panic!("expected one member");
        };
        let open: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
              WHERE datname = current_database() AND state LIKE 'idle in transaction%'",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap();
        let mut chain = self.chain.lock().unwrap();
        chain.asked += 1;
        chain.held += open;
        let status = chain.said.get(member.as_slice()).copied().unwrap_or(Some("Unknown"))?;
        let answer = ScVal::Vec(Some(vec![symbol(status)].try_into().unwrap()));
        Some(json!({"latestLedger": chain.ledger,
            "results": [{"auth": [], "xdr": answer.to_xdr_base64(limits()).unwrap()}]}))
    }
}

fn map(values: Vec<(&str, ScVal)>) -> ScVal {
    let fields: Vec<_> =
        values.into_iter().map(|(key, val)| ScMapEntry { key: symbol(key), val }).collect();
    ScVal::Map(Some(fields.try_into().unwrap()))
}

async fn rpc(
    State(network): State<Network>,
    Json(ask): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    let result = match ask["method"].as_str().unwrap() {
        "simulateTransaction" => network
            .status(ask["params"]["transaction"].as_str().unwrap())
            .await
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        "getNetwork" => json!({"passphrase": super::network_passphrase().unwrap()}),
        "getTransaction" => {
            let chain = network.chain.lock().unwrap();
            let lock = chain.locks.get(ask["params"]["hash"].as_str().unwrap());
            lock.ok_or(StatusCode::NOT_FOUND)?.receipt.clone()
        }
        "getLedgerEntries" => {
            let chain = network.chain.lock().unwrap();
            let found = chain.locks.values().find(|l| ask["params"]["keys"][0] == l.key.as_str());
            let entries: Vec<_> =
                found.iter().map(|l| json!({"key": l.key, "xdr": l.entry})).collect();
            json!({"entries": entries, "latestLedger": chain.ledger})
        }
        other => panic!("no check here asks for {other}"),
    };
    Ok(Json(json!({"jsonrpc": "2.0", "id": 1, "result": result})))
}

async fn transaction(
    State(network): State<Network>,
    Path(hash): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let known = network.chain.lock().unwrap().locks.contains_key(&hash);
    known.then(|| Json(json!({"successful": true}))).ok_or(StatusCode::NOT_FOUND)
}

async fn operations(
    State(network): State<Network>,
    Path(hash): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let chain = network.chain.lock().unwrap();
    chain.locks.get(&hash).map(|l| Json(l.operations.clone())).ok_or(StatusCode::NOT_FOUND)
}
