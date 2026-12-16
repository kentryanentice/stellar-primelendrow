#![cfg(test)]

extern crate std;

use super::*;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use soroban_sdk::{
    events::Event,
    testutils::{Address as _, Events, Ledger, MockAuthInvoke},
    xdr::{self, WriteXdr},
    IntoVal, TryFromVal,
};

const NOW: u64 = 1_800_000_000;

fn id(env: &Env, byte: u8) -> BytesN<32> {
    BytesN::from_array(env, &[byte; 32])
}

fn result(env: &Env, session: u8, at: u64) -> Verification {
    Verification {
        session_hash: id(env, session),
        verified_at: at,
        valid_until: at + 300,
        expires_at: at + 86_400,
    }
}

// Run the same suite against the release artifact when requested.
fn register(env: &Env, admin: &Address) -> Address {
    let args = (admin.clone(),);
    let wasm = std::env::var_os("LR_CONTRACT_WASM")
        .or_else(|| std::env::var_os("CREDIT_IDENTITY_REGISTRY_WASM"));
    match wasm {
        Some(path) => {
            let wasm = std::fs::read(path).expect("read the credit identity registry WASM");
            env.register(wasm.as_slice(), args)
        }
        None => env.register(CreditIdentityRegistry, args),
    }
}

fn setup(env: &Env) -> CreditIdentityRegistryClient<'_> {
    env.ledger().set_timestamp(NOW);
    let admin = Address::generate(env);
    let address = register(env, &admin);
    let reg = CreditIdentityRegistryClient::new(env, &address);
    assert_eq!(reg.get_admin(), admin);
    env.mock_all_auths();
    reg
}

#[test]
fn unknown_member_has_no_borrowing_verification() {
    let env = Env::default();
    let reg = setup(&env);
    let member = id(&env, 1);
    assert_eq!(reg.status(&member), Status::Unknown);
    assert!(!reg.is_verified(&member));
    assert!(reg.get_identity(&member).is_none());
    assert_eq!(
        reg.try_renew_identity(&member, &1, &result(&env, 2, NOW)),
        Err(Ok(Error::IdentityNotFound))
    );
}

#[test]
fn records_once_and_expires_at_the_exact_ledger_second() {
    let env = Env::default();
    let reg = setup(&env);
    let member = id(&env, 1);
    let first = result(&env, 2, NOW);
    reg.record_identity(&member, &first);
    let expected = IdentityRecorded {
        member_hash: member.clone(),
        expires_at: first.expires_at,
    };
    assert_eq!(
        env.events().all().events(),
        &[expected.to_xdr(&env, &reg.address)]
    );
    let identity = reg.get_identity(&member).unwrap();
    assert_eq!(identity.revision, 1);
    assert_eq!(identity.registered_at, NOW);
    assert_eq!(identity.verified_at, NOW);
    assert_eq!(identity.expires_at, first.expires_at);
    assert_eq!(
        reg.try_record_identity(&member, &result(&env, 3, NOW)),
        Err(Ok(Error::IdentityExists))
    );
    env.set_auths(&[]);
    env.ledger().set_timestamp(first.expires_at - 1);
    assert_eq!(reg.status(&member), Status::Verified);
    assert!(reg.is_verified(&member));
    env.ledger().set_timestamp(first.expires_at);
    assert_eq!(reg.status(&member), Status::Expired);
    assert!(!reg.is_verified(&member));
    assert_eq!(reg.get_identity(&member), Some(identity));
}

#[test]
fn fresh_renewal_after_expiry_preserves_the_original_member() {
    let env = Env::default();
    let reg = setup(&env);
    let member = id(&env, 1);
    let first = result(&env, 2, NOW);
    reg.record_identity(&member, &first);
    env.ledger().set_timestamp(first.expires_at + 10);
    assert!(!reg.is_verified(&member));
    let renewal = result(&env, 3, first.expires_at + 10);
    reg.renew_identity(&member, &1, &renewal);
    let expected = IdentityRenewed {
        member_hash: member.clone(),
        revision: 2,
        expires_at: renewal.expires_at,
    };
    assert_eq!(
        env.events().all().events(),
        &[expected.to_xdr(&env, &reg.address)]
    );
    assert_eq!(
        reg.get_identity(&member),
        Some(Identity {
            registered_at: NOW,
            verified_at: renewal.verified_at,
            expires_at: renewal.expires_at,
            revision: 2,
        })
    );
    assert!(reg.is_verified(&member));
}

#[test]
fn used_session_cannot_create_or_extend_any_identity() {
    let env = Env::default();
    let reg = setup(&env);
    let member = id(&env, 1);
    let other = id(&env, 2);
    let first = result(&env, 3, NOW);
    reg.record_identity(&member, &first);
    assert_eq!(
        reg.try_record_identity(&member, &first),
        Err(Ok(Error::SessionUsed))
    );
    assert_eq!(
        reg.try_record_identity(&other, &first),
        Err(Ok(Error::SessionUsed))
    );
    env.ledger().set_timestamp(NOW + 1);
    let replay = result(&env, 3, NOW + 1);
    assert_eq!(
        reg.try_renew_identity(&member, &1, &replay),
        Err(Ok(Error::SessionUsed))
    );
    assert_eq!(
        reg.get_identity(&member).unwrap().expires_at,
        first.expires_at
    );
    assert!(reg.get_identity(&other).is_none());
    let fresh = result(&env, 4, NOW + 1);
    reg.renew_identity(&member, &1, &fresh);
    assert_eq!(
        reg.try_renew_identity(&member, &2, &fresh),
        Err(Ok(Error::SessionUsed))
    );
    assert_eq!(reg.get_identity(&member).unwrap().revision, 2);
}

#[test]
fn failed_renewal_and_concurrent_stale_decisions_preserve_existing_expiry() {
    let env = Env::default();
    let reg = setup(&env);
    let member = id(&env, 1);
    let first = result(&env, 2, NOW);
    reg.record_identity(&member, &first);
    let before = reg.get_identity(&member);
    env.ledger().set_timestamp(NOW + 400);
    let expired = result(&env, 3, NOW + 100);
    assert_eq!(
        reg.try_renew_identity(&member, &1, &expired),
        Err(Ok(Error::ResultNotCurrent))
    );
    let mut fresh = result(&env, 4, NOW + 400);
    fresh.expires_at = first.expires_at;
    assert_eq!(
        reg.try_renew_identity(&member, &1, &fresh),
        Err(Ok(Error::StaleVerification))
    );
    assert_eq!(reg.get_identity(&member), before);
    assert!(reg.is_verified(&member));

    // A refused update leaves its session unused. Only one writer can win revision 1.
    fresh.expires_at += 400;
    reg.renew_identity(&member, &1, &fresh);
    env.ledger().set_timestamp(NOW + 401);
    let raced = result(&env, 5, NOW + 401);
    assert_eq!(
        reg.try_renew_identity(&member, &1, &raced),
        Err(Ok(Error::StaleRevision))
    );
    let mut old = result(&env, 6, NOW + 399);
    old.expires_at = fresh.expires_at + 100;
    assert_eq!(
        reg.try_renew_identity(&member, &2, &old),
        Err(Ok(Error::StaleVerification))
    );
    assert_eq!(
        reg.get_identity(&member).unwrap().expires_at,
        fresh.expires_at
    );
}

#[test]
fn malformed_digests_and_invalid_submission_windows_are_rejected() {
    let env = Env::default();
    let reg = setup(&env);
    let member = id(&env, 1);
    for (m, s) in [(0, 2), (1, 0), (1, 1)] {
        assert_eq!(
            reg.try_record_identity(&id(&env, m), &result(&env, s, NOW)),
            Err(Ok(Error::InvalidReference))
        );
    }
    for (start, end, expiry) in [
        (NOW, NOW, NOW + 300),
        (NOW, NOW - 1, NOW + 300),
        (NOW, NOW + 301, NOW + 600),
        (NOW, NOW + 90, NOW + 89),
        (0, u64::MAX, u64::MAX),
    ] {
        let invalid = Verification {
            session_hash: id(&env, 2),
            verified_at: start,
            valid_until: end,
            expires_at: expiry,
        };
        assert_eq!(
            reg.try_record_identity(&member, &invalid),
            Err(Ok(Error::InvalidWindow))
        );
    }
    for start in [NOW + 1, NOW - 300] {
        assert_eq!(
            reg.try_record_identity(&member, &result(&env, 2, start)),
            Err(Ok(Error::ResultNotCurrent))
        );
    }
    assert!(!reg.is_verified(&member));
    reg.record_identity(&member, &result(&env, 2, NOW - 299));
    assert!(reg.is_verified(&member));
}

#[test]
fn both_writes_require_service_authorization() {
    let env = Env::default();
    let reg = setup(&env);
    let member = id(&env, 1);
    let first = result(&env, 2, NOW);
    env.set_auths(&[]);
    assert!(reg.try_record_identity(&member, &first).is_err());
    assert!(reg.get_identity(&member).is_none());
    env.mock_all_auths();
    reg.record_identity(&member, &first);
    env.set_auths(&[]);
    env.ledger().set_timestamp(NOW + 1);
    assert!(reg
        .try_renew_identity(&member, &1, &result(&env, 3, NOW + 1))
        .is_err());
    assert_eq!(reg.get_identity(&member).unwrap().revision, 1);
}

// Exercise the host's account signature verification with a synthetic G account.
// Only the invocation builder is shared with MockAuth. These tests use set_auths
// with real signed XDR and do not enable mock authorization.
#[contracttype]
struct AccountSignature {
    public_key: BytesN<32>,
    signature: BytesN<64>,
}

fn service_account(env: &Env, key: &SigningKey) -> Address {
    let id = xdr::AccountId(xdr::PublicKey::PublicKeyTypeEd25519(xdr::Uint256(
        key.verifying_key().to_bytes(),
    )));
    let account = xdr::AccountEntry {
        account_id: id.clone(),
        balance: 100_000_000,
        thresholds: xdr::Thresholds([1; 4]),
        ..Default::default()
    };
    let entry = xdr::LedgerEntry {
        data: xdr::LedgerEntryData::Account(account),
        ..Default::default()
    };
    let ledger_key = xdr::LedgerKey::Account(xdr::LedgerKeyAccount {
        account_id: id.clone(),
    });
    env.host()
        .add_ledger_entry(&ledger_key.into(), &entry.into(), None)
        .unwrap();
    Address::try_from_val(env, &xdr::ScVal::Address(xdr::ScAddress::Account(id))).unwrap()
}

fn sign(
    env: &Env,
    admin: &Address,
    key: &SigningKey,
    invocation: &MockAuthInvoke<'_>,
    nonce: i64,
) -> xdr::SorobanAuthorizationEntry {
    let invocation: xdr::SorobanAuthorizedInvocation = invocation.into();
    let address: xdr::ScAddress = admin.into();
    let signature_expiration_ledger = 100;
    let payload = xdr::HashIdPreimage::SorobanAuthorizationWithAddress(
        xdr::HashIdPreimageSorobanAuthorizationWithAddress {
            address: address.clone(),
            network_id: xdr::Hash(env.ledger().network_id().to_array()),
            invocation: invocation.clone(),
            nonce,
            signature_expiration_ledger,
        },
    );
    let digest = Sha256::digest(payload.to_xdr(xdr::Limits::none()).unwrap());
    let sig = AccountSignature {
        public_key: BytesN::from_array(env, &key.verifying_key().to_bytes()),
        signature: BytesN::from_array(env, &key.sign(&digest).to_bytes()),
    };
    let signatures = soroban_sdk::vec![env, sig];
    xdr::SorobanAuthorizationEntry {
        root_invocation: invocation,
        credentials: xdr::SorobanCredentials::AddressV2(xdr::SorobanAddressCredentials {
            address,
            nonce,
            signature_expiration_ledger,
            signature: signatures.into(),
        }),
    }
}

#[test]
fn signed_invocation_is_bound_to_service_network_registry_member_session_and_expiry() {
    let env = Env::default();
    let network = Sha256::digest(b"Test SDF Network ; September 2015").into();
    env.ledger().set_network_id(network);
    env.ledger().set_timestamp(NOW);
    let service = SigningKey::from_bytes(&[7; 32]);
    let admin = service_account(&env, &service);
    let deploy = || {
        let addr = register(&env, &admin);
        CreditIdentityRegistryClient::new(&env, &addr)
    };
    let reg = deploy();
    let other = deploy();
    let member = id(&env, 1);
    let first = result(&env, 2, NOW);
    let call = MockAuthInvoke {
        contract: &reg.address,
        fn_name: "record_identity",
        args: (&member, &first).into_val(&env),
        sub_invokes: &[],
    };
    let signed = sign(&env, &admin, &service, &call, 1);
    let authorize = || env.set_auths(core::slice::from_ref(&signed));
    let outsider = SigningKey::from_bytes(&[8; 32]);
    env.set_auths(&[sign(&env, &admin, &outsider, &call, 2)]);
    assert!(reg.try_record_identity(&member, &first).is_err());
    authorize();
    assert!(other.try_record_identity(&member, &first).is_err());
    authorize();
    assert!(reg.try_record_identity(&id(&env, 4), &first).is_err());
    authorize();
    assert!(reg
        .try_record_identity(&member, &result(&env, 3, NOW))
        .is_err());
    let mut changed = first.clone();
    changed.expires_at += 1;
    authorize();
    assert!(reg.try_record_identity(&member, &changed).is_err());
    env.ledger().set_network_id([1; 32]);
    authorize();
    assert!(reg.try_record_identity(&member, &first).is_err());
    env.ledger().set_network_id(network);
    assert!(reg.get_identity(&member).is_none());
    assert!(other.get_identity(&member).is_none());
    authorize();
    reg.record_identity(&member, &first);
    assert!(reg.is_verified(&member));

    env.ledger().set_timestamp(NOW + 1);
    let next = result(&env, 4, NOW + 1);
    let renewal = MockAuthInvoke {
        contract: &reg.address,
        fn_name: "renew_identity",
        args: (&member, 1u32, &next).into_val(&env),
        sub_invokes: &[],
    };
    env.set_auths(&[sign(&env, &admin, &service, &renewal, 3)]);
    reg.renew_identity(&member, &1, &next);
    assert_eq!(reg.get_identity(&member).unwrap().revision, 2);
}
