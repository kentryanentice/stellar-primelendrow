//! Ask a contract something without changing anything.
//!
//! The network runs the contract's own function in a simulation: nothing is
//! signed, sent or paid for.
use super::rpc;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use stellar_xdr::{
    HostFunction, InvokeContractArgs, InvokeHostFunctionOp, Limits, Memo, MuxedAccount, Operation,
    OperationBody, Preconditions, ReadXdr, ScSymbol, ScVal, SequenceNumber, Transaction,
    TransactionEnvelope, TransactionExt, TransactionV1Envelope, Uint256, VecM, WriteXdr,
};

/// Long enough for a slow node, short enough that a borrower isn't left waiting.
const PATIENCE: Duration = Duration::from_secs(8);
const INVALID: &str = "Contract gave no usable answer";
type Result<T> = std::result::Result<T, &'static str>;

/// A record the network archived is still answered for, and correctly: nothing
/// can change it while it is archived. Restoring it only matters to a
/// transaction that is really sent, so that part of the reply isn't read.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Simulation {
    latest_ledger: u32,
    error: Option<String>,
    results: Option<Vec<Returned>>,
}

#[derive(Deserialize)]
struct Returned {
    xdr: String,
}

pub(super) fn limits() -> Limits {
    Limits { depth: 100, len: 64 * 1024 }
}

/// `function(args)` as an unsigned transaction. Every argument these contracts
/// are asked about is an ID or a hash. A simulation needs a source account but
/// never looks at it, so it is the all-zero one nobody holds.
pub(super) fn question(contract: &str, function: &str, args: &[&[u8]]) -> Result<String> {
    let args: Vec<ScVal> = args
        .iter()
        .map(|arg| Ok(ScVal::Bytes(arg.to_vec().try_into().map_err(|_| INVALID)?)))
        .collect::<Result<_>>()?;
    let call = InvokeContractArgs {
        contract_address: contract.parse().map_err(|_| INVALID)?,
        function_name: ScSymbol(function.try_into().map_err(|_| INVALID)?),
        args: args.try_into().map_err(|_| INVALID)?,
    };
    let operation = Operation {
        source_account: None,
        body: OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function: HostFunction::InvokeContract(call),
            auth: VecM::default(),
        }),
    };
    TransactionEnvelope::Tx(TransactionV1Envelope {
        tx: Transaction {
            source_account: MuxedAccount::Ed25519(Uint256([0; 32])),
            fee: 100,
            seq_num: SequenceNumber(1),
            cond: Preconditions::None,
            memo: Memo::None,
            operations: vec![operation].try_into().map_err(|_| INVALID)?,
            ext: TransactionExt::V0,
        },
        signatures: VecM::default(),
    })
    .to_xdr_base64(limits())
    .map_err(|_| INVALID)
}

/// The one value the contract returned, and the ledger it answered at.
pub(super) fn returned(reply: Simulation) -> Result<(ScVal, u32)> {
    if let Some(error) = reply.error {
        tracing::error!("contract read: {error}");
        return Err(INVALID);
    }
    let results = reply.results.unwrap_or_default();
    let [returned] = results.as_slice() else {
        return Err(INVALID);
    };
    let value = ScVal::from_xdr_base64(&returned.xdr, limits()).map_err(|_| INVALID)?;
    Ok((value, reply.latest_ledger))
}

pub(super) async fn simulate(question: String) -> Result<Simulation> {
    let params = json!({ "transaction": question });
    tokio::time::timeout(PATIENCE, rpc("simulateTransaction", Some(params)))
        .await
        .map_err(|_| "Contract took too long to answer")?
}

/// What `function(args)` returns right now, as plain JSON: a struct is an
/// object, bytes are hex, an address is its text, and a variant is a list
/// starting with its name. The number is the ledger it answered at. Network
/// I/O: never call this with a database transaction open.
pub async fn view(contract: &str, function: &str, args: &[&[u8]]) -> Result<(Value, u32)> {
    let (value, ledger) = returned(simulate(question(contract, function, args)?).await?)?;
    Ok((plain(&value)?, ledger))
}

fn plain(value: &ScVal) -> Result<Value> {
    Ok(match value {
        ScVal::Void => Value::Null,
        ScVal::Bool(value) => json!(value),
        ScVal::U32(value) => json!(value),
        ScVal::U64(value) => json!(value),
        // Money here is in centavos, which the database holds as 64 bits.
        ScVal::I128(value) => json!(i64::try_from(i128::from(value)).map_err(|_| INVALID)?),
        ScVal::Bytes(value) => json!(hex::encode(value.as_slice())),
        ScVal::Symbol(value) => json!(value.0.to_utf8_string().map_err(|_| INVALID)?),
        ScVal::Address(value) => json!(value.to_string()),
        ScVal::Vec(Some(values)) => values.iter().map(plain).collect::<Result<_>>()?,
        ScVal::Map(Some(fields)) => Value::Object(
            fields
                .iter()
                .map(|field| match plain(&field.key)? {
                    Value::String(name) => Ok((name, plain(&field.val)?)),
                    _ => Err(INVALID),
                })
                .collect::<Result<_>>()?,
        ),
        _ => return Err(INVALID),
    })
}

/// A contract's answer from its XDR, for tests with real ones.
#[cfg(test)]
pub(crate) fn decoded(xdr: &str) -> Result<Value> {
    plain(&ScVal::from_xdr_base64(xdr, limits()).map_err(|_| INVALID)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_read_the_way_the_contract_wrote_it() {
        // `get_config` of the loan registry, as the contract itself encodes it.
        let config = "AAAAEQAAAAEAAAAEAAAADwAAAAVhZG1pbgAAAAAAABIAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAAPAAAAEWlkZW50aXR5X3JlZ2lzdHJ5AAAAAAAAEgAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAA8AAAAIaW1wb3J0ZWQAAAADAAAAAQAAAA8AAAAEb3BlbgAAAAAAAAAA";
        let id = |last: u8| {
            let mut id = [0; 32];
            id[31] = last;
            format!("{}", stellar_strkey::Contract(id))
        };
        assert_eq!(
            decoded(config),
            Ok(json!({"admin": id(8), "identity_registry": id(2), "imported": 1, "open": false}))
        );
        let read = |value: ScVal| decoded(&value.to_xdr_base64(limits()).unwrap());
        assert_eq!(read(ScVal::Void), Ok(Value::Null));
        assert_eq!(read(ScVal::from(i128::from(i64::MAX))), Ok(json!(i64::MAX)));
        // Never a wrong number, and never a guess at a kind nobody expects.
        assert!(read(ScVal::from(i128::from(i64::MAX) + 1)).is_err());
        assert!(read(ScVal::I32(1)).is_err());
        assert!(decoded("not xdr").is_err());
        assert!(question(&id(2), "get_config", &[]).is_ok());
        assert!(question("not a contract", "get_config", &[]).is_err());
    }
}
