//! Match the successful transaction's vault event and the current persistent
//! Lock(UUID) entry. Horizon independently checks the native transfer.
use super::rpc;
use serde::Deserialize;
use serde_json::json;
use stellar_xdr::{
    ContractDataDurability, ContractEvent, ContractEventBody, ContractEventType, LedgerEntryData,
    LedgerKey, LedgerKeyContractData, Limits, ReadXdr, ScAddress, ScVal, TransactionMeta, WriteXdr,
};
use uuid::Uuid;

const INVALID: &str = "Vault evidence does not match this loan. Review custody before continuing.";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
struct Network {
    passphrase: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    status: String,
    result_meta_xdr: Option<String>,
    ledger: Option<u32>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entries {
    entries: Option<Vec<Entry>>,
    latest_ledger: u32,
}
#[derive(Deserialize)]
struct Entry {
    key: String,
    xdr: String,
}

pub(super) fn symbol(text: &str) -> ScVal {
    ScVal::Symbol(
        text.as_bytes()
            .to_vec()
            .try_into()
            .expect("short vault symbol"),
    )
}
fn field<'a>(map: &'a ScVal, name: &str) -> Result<&'a ScVal> {
    let ScVal::Map(Some(fields)) = map else {
        return Err(INVALID);
    };
    let key = symbol(name);
    fields
        .iter()
        .find(|f| f.key == key)
        .map(|f| &f.val)
        .ok_or(INVALID)
}
pub(super) fn number(value: i64) -> ScVal {
    ScVal::from(i128::from(value))
}

pub struct Position<'a> {
    pub wallet: &'a str,
    pub amount: i64,
    pub principal: i64,
    pub price: i64,
    pub usd_xlm: i64,
    pub php_usd: i64,
    pub ratio: i32,
}

pub enum Action<'a> {
    Lock(Position<'a>),
    Record {
        defaulted: bool,
        wallet: &'a str,
        amount: i64,
    },
    Exit {
        to: &'a str,
        amount: i64,
        seizure_price: Option<i64>,
    },
}

fn matches_evidence(
    action: &Action<'_>,
    name: &ScVal,
    event: &ScVal,
    live: Option<&ScVal>,
) -> Result<bool> {
    let address = |s: &str| {
        s.parse::<ScAddress>()
            .map(ScVal::Address)
            .map_err(|_| INVALID)
    };
    match action {
        Action::Lock(p) => {
            let lock = live.ok_or(INVALID)?;
            let quote = field(lock, "quote")?;
            Ok(*name == symbol("locked")
                && field(lock, "state")? == &ScVal::U32(0)
                && field(lock, "depositor")? == &address(p.wallet)?
                && field(lock, "amount")? == &number(p.amount)
                && field(lock, "principal_centavos")? == &number(p.principal)
                && field(lock, "ratio_bps")? == &number(p.ratio.into())
                && field(quote, "php_per_xlm_centavos")? == &number(p.price)
                && field(quote, "usd_per_xlm_e8")? == &number(p.usd_xlm)
                && field(quote, "php_per_usd_centavos")? == &number(p.php_usd)
                && field(event, "depositor")? == field(lock, "depositor")?
                && field(event, "amount")? == field(lock, "amount")?
                && field(event, "principal_centavos")? == field(lock, "principal_centavos")?
                && field(event, "php_per_xlm_centavos")? == &number(p.price))
        }
        Action::Record {
            defaulted,
            wallet,
            amount,
        } => {
            let lock = live.ok_or(INVALID)?;
            let state = ScVal::U32(if *defaulted { 2 } else { 1 });
            Ok(*name == symbol("recorded")
                && field(event, "state")? == &state
                && field(lock, "state")? == &state
                && field(lock, "depositor")? == &address(wallet)?
                && field(lock, "amount")? == &number(*amount))
        }
        Action::Exit {
            to,
            amount,
            seizure_price,
        } => {
            let valid = if let Some(price) = seizure_price {
                *name == symbol("seized")
                    && field(event, "php_per_xlm_centavos")? == &number(*price)
                    && field(event, "value_centavos")?
                        == &ScVal::from(i128::from(*amount) * i128::from(*price) / 10_000_000)
            } else {
                *name == symbol("released")
            };
            Ok(valid
                && live.is_none()
                && field(event, "amount")? == &number(*amount)
                && field(event, "to")? == &address(to)?)
        }
    }
}

/// The one vault event that settles `action`: its name and its data. Every event
/// the vault published in the transaction must be about this loan.
///
/// There is exactly one, except when the borrower signs for their own return.
/// `claim` records the repayment and returns the coins together, so a return may
/// have its own repayment record ahead of it, and nothing else.
fn event_for<'a>(
    events: &'a [ContractEvent],
    contract: &ScAddress,
    loan: &ScVal,
    action: &Action<'_>,
) -> Result<(&'a ScVal, &'a ScVal)> {
    let found = events
        .iter()
        .filter(|e| {
            e.type_ == ContractEventType::Contract
                && e.contract_id
                    .as_ref()
                    .is_some_and(|id| &ScAddress::Contract(id.clone()) == contract)
        })
        .map(|e| {
            let ContractEventBody::V0(event) = &e.body;
            if event.topics.len() != 2 || &event.topics[1] != loan {
                return Err(INVALID);
            }
            Ok((&event.topics[0], &event.data))
        })
        .collect::<Result<Vec<_>>>()?;
    match (action, found.as_slice()) {
        (_, [event]) => Ok(*event),
        (Action::Exit { seizure_price: None, .. }, [(name, outcome), returned])
            if **name == symbol("recorded") && field(outcome, "state")? == &ScVal::U32(1) =>
        {
            Ok(*returned)
        }
        _ => Err(INVALID),
    }
}

pub async fn verify(hash: &str, contract: &str, loan_id: Uuid, action: Action<'_>) -> Result<()> {
    let network: Network = rpc("getNetwork", None).await?;
    if network.passphrase != super::network_passphrase()? {
        return Err("Vault RPC network mismatch");
    }
    let receipt: Receipt = rpc("getTransaction", Some(json!({"hash":hash}))).await?;
    if receipt.status != "SUCCESS" {
        return Err("Waiting for a successful vault transaction");
    }
    let limits = || Limits {
        depth: 100,
        len: 4 * 1024 * 1024,
    };
    let meta = TransactionMeta::from_xdr_base64(receipt.result_meta_xdr.ok_or(INVALID)?, limits())
        .map_err(|_| INVALID)?;
    let events: &[ContractEvent] = match &meta {
        TransactionMeta::V4(v) if v.operations.len() == 1 => &v.operations[0].events,
        TransactionMeta::V3(v) if v.operations.len() == 1 => {
            &v.soroban_meta.as_ref().ok_or(INVALID)?.events
        }
        _ => return Err(INVALID),
    };
    let contract = contract.parse::<ScAddress>().map_err(|_| INVALID)?;
    let loan = ScVal::Bytes(
        loan_id
            .as_bytes()
            .to_vec()
            .try_into()
            .map_err(|_| INVALID)?,
    );
    let (name, data) = event_for(events, &contract, &loan, &action)?;
    let key = LedgerKeyContractData {
        contract,
        durability: ContractDataDurability::Persistent,
        key: ScVal::Vec(Some(
            vec![symbol("Lock"), loan].try_into().map_err(|_| INVALID)?,
        )),
    };
    let encoded = LedgerKey::ContractData(key.clone())
        .to_xdr_base64(limits())
        .map_err(|_| INVALID)?;
    let entries: Entries = rpc("getLedgerEntries", Some(json!({"keys":[encoded]}))).await?;
    if entries.latest_ledger < receipt.ledger.ok_or(INVALID)? {
        return Err(INVALID);
    }
    let entries = entries.entries.unwrap_or_default();
    let lock = match entries.as_slice() {
        [] => None,
        [entry] if entry.key == encoded => {
            let LedgerEntryData::ContractData(record) =
                LedgerEntryData::from_xdr_base64(&entry.xdr, limits()).map_err(|_| INVALID)?
            else {
                return Err(INVALID);
            };
            if record.contract != key.contract
                || record.key != key.key
                || record.durability != key.durability
            {
                return Err(INVALID);
            }
            Some(record.val)
        }
        _ => return Err(INVALID),
    };
    if !matches_evidence(&action, name, data, lock.as_ref())? {
        return Err(INVALID);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stellar_xdr::{ContractEventV0, ContractId, ExtensionPoint, Hash, ScMapEntry};
    fn map(values: Vec<(&str, ScVal)>) -> ScVal {
        let fields: Vec<_> = values
            .into_iter()
            .map(|(k, val)| ScMapEntry {
                key: symbol(k),
                val,
            })
            .collect();
        ScVal::Map(Some(fields.try_into().unwrap()))
    }
    fn contract(b: u8) -> ContractId {
        ContractId(Hash([b; 32]))
    }

    fn published(by: u8, name: &str, loan: &ScVal, data: ScVal) -> ContractEvent {
        ContractEvent {
            ext: ExtensionPoint::V0,
            contract_id: Some(contract(by)),
            type_: ContractEventType::Contract,
            body: ContractEventBody::V0(ContractEventV0 {
                topics: vec![symbol(name), loan.clone()].try_into().unwrap(),
                data,
            }),
        }
    }
    const RETURN: Action<'static> = Action::Exit {
        to: "",
        amount: 1,
        seizure_price: None,
    };

    #[test]
    fn event_requires_exact_vault_loan_and_one_outcome() {
        let vault = ScAddress::Contract(contract(1));
        let loan = ScVal::Bytes(vec![1; 16].try_into().unwrap());
        let other = ScVal::Bytes(vec![2; 16].try_into().unwrap());
        let events = vec![published(1, "locked", &loan, ScVal::Void)];
        assert!(event_for(&events, &vault, &loan, &RETURN).is_ok());
        assert!(event_for(&events, &vault, &other, &RETURN).is_err());
        assert!(event_for(&events, &ScAddress::Contract(contract(2)), &loan, &RETURN).is_err());
        assert!(event_for(&[events[0].clone(), events[0].clone()], &vault, &loan, &RETURN).is_err());
    }

    /// What `claim` publishes: the repayment, the coin contract's own transfer,
    /// then the return.
    #[test]
    fn a_return_may_carry_its_own_repayment_record_and_nothing_else() {
        let vault = ScAddress::Contract(contract(1));
        let loan = ScVal::Bytes(vec![1; 16].try_into().unwrap());
        let other = ScVal::Bytes(vec![2; 16].try_into().unwrap());
        let recorded = |state, loan| published(1, "recorded", loan, map(vec![("state", ScVal::U32(state))]));
        let transfer = published(9, "transfer", &loan, ScVal::Void);
        let released = |loan| published(1, "released", loan, number(7));
        let read = |events: &[ContractEvent], action: &Action<'_>| {
            event_for(events, &vault, &loan, action).map(|(name, data)| (name.clone(), data.clone()))
        };

        let claim = [recorded(1, &loan), transfer.clone(), released(&loan)];
        assert_eq!(read(&claim, &RETURN), Ok((symbol("released"), number(7))));
        // A default is not a repayment, the order matters, and neither half may
        // belong to another loan.
        assert!(read(&[recorded(2, &loan), released(&loan)], &RETURN).is_err());
        assert!(read(&[released(&loan), recorded(1, &loan)], &RETURN).is_err());
        assert!(read(&[recorded(1, &other), released(&loan)], &RETURN).is_err());
        assert!(read(&[recorded(1, &loan), released(&other)], &RETURN).is_err());
        assert!(read(&[recorded(1, &loan), released(&loan), released(&loan)], &RETURN).is_err());
        // Only a return can be two events: the admin's own steps are one each.
        let mark = Action::Record { defaulted: false, wallet: "", amount: 1 };
        let seizure = Action::Exit { to: "", amount: 1, seizure_price: Some(1) };
        assert!(read(&claim, &mark).is_err());
        assert!(read(&claim, &seizure).is_err());
    }

    #[test]
    fn custody_requires_pinned_terms_and_compatible_state() {
        let address = ScAddress::Contract(contract(3));
        let wallet = address.to_string();
        let lock = map(vec![
            ("state", ScVal::U32(0)),
            ("depositor", ScVal::Address(address.clone())),
            ("amount", number(10_000_000)),
            ("principal_centavos", number(1000)),
            ("ratio_bps", number(12000)),
            (
                "quote",
                map(vec![
                    ("php_per_xlm_centavos", number(1200)),
                    ("usd_per_xlm_e8", number(20000000)),
                    ("php_per_usd_centavos", number(6000)),
                ]),
            ),
        ]);
        let event = map(vec![
            ("depositor", ScVal::Address(address.clone())),
            ("amount", number(10_000_000)),
            ("principal_centavos", number(1000)),
            ("php_per_xlm_centavos", number(1200)),
        ]);
        let position = |principal| {
            Action::Lock(Position {
                wallet: &wallet,
                amount: 10_000_000,
                principal,
                price: 1200,
                usd_xlm: 20000000,
                php_usd: 6000,
                ratio: 12000,
            })
        };
        assert!(matches_evidence(&position(1000), &symbol("locked"), &event, Some(&lock)).unwrap());
        assert!(!matches_evidence(&position(999), &symbol("locked"), &event, Some(&lock)).unwrap());
        assert!(matches_evidence(&position(1000), &symbol("locked"), &event, None).is_err());
        let release = Action::Exit {
            to: &wallet,
            amount: 10_000_000,
            seizure_price: None,
        };
        let event = map(vec![
            ("to", ScVal::Address(address)),
            ("amount", number(10_000_000)),
        ]);
        assert!(matches_evidence(&release, &symbol("released"), &event, None).unwrap());
        assert!(!matches_evidence(&release, &symbol("seized"), &event, None).unwrap());
        assert!(!matches_evidence(&release, &symbol("released"), &event, Some(&lock)).unwrap());
    }
}
