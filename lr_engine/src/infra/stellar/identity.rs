//! Ask the credit identity contract where a member's verification stands.
//!
//! The network runs the contract's own `status` in a simulation: nothing is
//! signed, sent or paid for, and the contract judges the expiry by the ledger's
//! clock, not by this server's.
use super::rpc;
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use stellar_xdr::{
    HostFunction, InvokeContractArgs, InvokeHostFunctionOp, Limits, Memo, MuxedAccount, Operation,
    OperationBody, Preconditions, ReadXdr, ScSymbol, ScVal, SequenceNumber, Transaction,
    TransactionEnvelope, TransactionExt, TransactionV1Envelope, Uint256, VecM, WriteXdr,
};

/// Long enough for a slow node, short enough that a borrower isn't left waiting.
const PATIENCE: Duration = Duration::from_secs(8);
const INVALID: &str = "Credit identity contract gave no usable answer";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Verified,
    Expired,
    Unknown,
}

pub struct Answer {
    pub status: Status,
    /// The ledger the contract answered at.
    pub ledger: u32,
}

/// A record the network archived is still answered for, and correctly: nothing
/// can change it while it is archived. Restoring it only matters to a
/// transaction that is really sent, so that part of the reply isn't read.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Simulation {
    latest_ledger: u32,
    error: Option<String>,
    results: Option<Vec<Returned>>,
}

#[derive(Deserialize)]
struct Returned {
    xdr: String,
}

fn limits() -> Limits {
    Limits { depth: 100, len: 64 * 1024 }
}

/// `status(member)` as an unsigned transaction. A simulation needs a source
/// account but never looks at it, so it is the all-zero one nobody holds.
fn question(contract: &str, member: &[u8]) -> Result<String> {
    let member = <[u8; 32]>::try_from(member).map_err(|_| INVALID)?;
    let call = InvokeContractArgs {
        contract_address: contract.parse().map_err(|_| INVALID)?,
        function_name: ScSymbol("status".try_into().map_err(|_| INVALID)?),
        args: vec![ScVal::Bytes(member.to_vec().try_into().map_err(|_| INVALID)?)]
            .try_into()
            .map_err(|_| INVALID)?,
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

/// The contract returns its `Status` as a list holding the variant's name.
/// Anything else is not an answer, and never counts as verified.
fn answer(reply: Simulation) -> Result<Answer> {
    if let Some(error) = reply.error {
        tracing::error!("credit identity contract: {error}");
        return Err(INVALID);
    }
    let results = reply.results.unwrap_or_default();
    let [returned] = results.as_slice() else {
        return Err(INVALID);
    };
    let ScVal::Vec(Some(variant)) =
        ScVal::from_xdr_base64(&returned.xdr, limits()).map_err(|_| INVALID)?
    else {
        return Err(INVALID);
    };
    let [ScVal::Symbol(name)] = variant.as_slice() else {
        return Err(INVALID);
    };
    let status = match name.0.as_slice() {
        b"Verified" => Status::Verified,
        b"Expired" => Status::Expired,
        b"Unknown" => Status::Unknown,
        _ => return Err(INVALID),
    };
    Ok(Answer { status, ledger: reply.latest_ledger })
}

/// What `contract` says about `member` right now. Network I/O: never call this
/// with a database transaction open.
pub async fn status(contract: &str, member: &[u8]) -> Result<Answer> {
    let params = json!({ "transaction": question(contract, member)? });
    let reply = tokio::time::timeout(PATIENCE, rpc("simulateTransaction", Some(params)))
        .await
        .map_err(|_| "Credit identity contract took too long to answer")??;
    answer(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = "CALROFYXC4LROFYXC4LROFYXC4LROFYXC4LROFYXC4LROFYXC4LROBL2";

    fn returned(name: &str) -> String {
        let name = ScVal::Symbol(ScSymbol(name.try_into().unwrap()));
        ScVal::Vec(Some(vec![name].try_into().unwrap())).to_xdr_base64(limits()).unwrap()
    }

    fn read(reply: serde_json::Value) -> Result<(Status, u32)> {
        answer(serde_json::from_value(reply).unwrap()).map(|a| (a.status, a.ledger))
    }

    #[test]
    fn asks_the_contract_for_one_members_status() {
        let sent = question(REGISTRY, &[7; 32]).unwrap();
        // What Stellar's own JavaScript SDK (16.2.0) builds for the same call.
        assert_eq!(
            sent,
            "AAAAAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAGQAAAAAAAAAAQAAAAAAAAAAAAAAAQAAAAAAAAAYAAAAAAAAAAEXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFxcXFwAAAAZzdGF0dXMAAAAAAAEAAAANAAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHAAAAAAAAAAAAAAAA"
        );
        let TransactionEnvelope::Tx(sent) = TransactionEnvelope::from_xdr_base64(sent, limits()).unwrap()
        else {
            panic!("expected an ordinary transaction");
        };
        assert!(sent.signatures.is_empty());
        let [Operation { body: OperationBody::InvokeHostFunction(call), .. }] = sent.tx.operations.as_slice()
        else {
            panic!("expected one contract call");
        };
        assert!(call.auth.is_empty());
        let HostFunction::InvokeContract(call) = &call.host_function else {
            panic!("expected a contract call");
        };
        assert_eq!(call.contract_address.to_string(), REGISTRY);
        assert_eq!(call.function_name.0.as_slice(), b"status");
        assert_eq!(call.args.as_slice(), [ScVal::Bytes(vec![7; 32].try_into().unwrap())]);
        assert!(question(REGISTRY, &[7; 31]).is_err());
        assert!(question("not a contract", &[7; 32]).is_err());
    }

    #[test]
    fn only_the_contracts_own_verified_counts() {
        // As the contract itself encodes them.
        for (xdr, status) in [
            ("AAAAEAAAAAEAAAABAAAADwAAAAhWZXJpZmllZA==", Status::Verified),
            ("AAAAEAAAAAEAAAABAAAADwAAAAdFeHBpcmVkAA==", Status::Expired),
            ("AAAAEAAAAAEAAAABAAAADwAAAAdVbmtub3duAA==", Status::Unknown),
        ] {
            let reply = json!({"latestLedger": 9, "results": [{"auth": [], "xdr": xdr}]});
            assert_eq!(read(reply), Ok((status, 9)));
        }
        let verified = returned("Verified");
        let archived = json!({"latestLedger": 9, "results": [{"xdr": verified}], "restorePreamble": {"minResourceFee": "1"}});
        assert_eq!(read(archived), Ok((Status::Verified, 9)));
        let yes = ScVal::Bool(true).to_xdr_base64(limits()).unwrap();
        for unusable in [
            json!({"latestLedger": 9, "error": "HostError"}),
            json!({"latestLedger": 9}),
            json!({"latestLedger": 9, "results": []}),
            json!({"latestLedger": 9, "results": [{"xdr": verified}, {"xdr": verified}]}),
            json!({"latestLedger": 9, "results": [{"xdr": verified}], "error": "HostError"}),
            json!({"latestLedger": 9, "results": [{"xdr": returned("Revoked")}]}),
            json!({"latestLedger": 9, "results": [{"xdr": yes}]}),
            json!({"latestLedger": 9, "results": [{"xdr": "not xdr"}]}),
        ] {
            assert!(read(unusable.clone()).is_err(), "{unusable}");
        }
    }
}
