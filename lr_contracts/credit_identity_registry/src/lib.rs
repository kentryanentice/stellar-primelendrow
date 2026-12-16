//! PrimeLendRow credit identity registry for Stellar Testnet.
//!
//! The verification service authorizes successful decisions. Other contracts
//! can check current verification by the same public member digest across
//! renewals. Private KYC evidence and the member reference stay off-chain.

#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, Address, BytesN, Env,
};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    NotInitialized = 1,
    InvalidReference = 2,
    InvalidWindow = 3,
    ResultNotCurrent = 4,
    SessionUsed = 5,
    IdentityExists = 6,
    IdentityNotFound = 7,
    StaleRevision = 8,
    StaleVerification = 9,
    RevisionOverflow = 10,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Admin,
    Identity(BytesN<32>),
    UsedSession(BytesN<32>),
}

/// Public arguments to the service's signed invocation. All times are Unix
/// seconds. The session hash is a single-use opaque digest, never a cookie.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Verification {
    pub session_hash: BytesN<32>,
    pub verified_at: u64,
    pub valid_until: u64,
    pub expires_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Identity {
    pub registered_at: u64,
    pub verified_at: u64,
    pub expires_at: u64,
    pub revision: u32,
}

/// Derived at read time so no scheduled transaction is needed at expiry.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Unknown,
    Verified,
    Expired,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IdentityRecorded {
    #[topic]
    pub member_hash: BytesN<32>,
    pub expires_at: u64,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IdentityRenewed {
    #[topic]
    pub member_hash: BytesN<32>,
    pub revision: u32,
    pub expires_at: u64,
}

// Limit the time to submit a successful result independently of how long
// the member remains verified. Storage TTL is measured in ledgers.
const MAX_RESULT_AGE: u64 = 300;
const RECORD_TTL_THRESHOLD: u32 = 518_400;
const RECORD_TTL_EXTEND: u32 = 3_110_400;

#[contract]
pub struct CreditIdentityRegistry;

#[contractimpl]
impl CreditIdentityRegistry {
    /// Set the service account atomically when deploying the registry.
    pub fn __constructor(env: Env, admin: Address) {
        env.storage().instance().set(&DataKey::Admin, &admin);
        Self::extend_instance(&env);
    }

    /// Register the public digest once. A retry cannot overwrite this record.
    pub fn record_identity(
        env: Env,
        member_hash: BytesN<32>,
        result: Verification,
    ) -> Result<(), Error> {
        Self::authorize(&env, &member_hash, &result)?;
        let key = DataKey::Identity(member_hash.clone());
        if env.storage().persistent().has(&key) {
            return Err(Error::IdentityExists);
        }

        let identity = Identity {
            registered_at: env.ledger().timestamp(),
            verified_at: result.verified_at,
            expires_at: result.expires_at,
            revision: 1,
        };
        Self::store(&env, &key, &identity, result.session_hash);
        IdentityRecorded {
            member_hash,
            expires_at: identity.expires_at,
        }
        .publish(&env);
        Ok(())
    }

    /// Accept a fresh decision for an existing member, including after expiry.
    /// The signed revision prevents two outstanding renewals from racing.
    pub fn renew_identity(
        env: Env,
        member_hash: BytesN<32>,
        expected_revision: u32,
        result: Verification,
    ) -> Result<(), Error> {
        Self::authorize(&env, &member_hash, &result)?;
        let key = DataKey::Identity(member_hash.clone());
        let mut identity: Identity = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(Error::IdentityNotFound)?;
        if identity.revision != expected_revision {
            return Err(Error::StaleRevision);
        }
        if result.verified_at <= identity.verified_at || result.expires_at <= identity.expires_at {
            return Err(Error::StaleVerification);
        }

        identity.revision = identity
            .revision
            .checked_add(1)
            .ok_or(Error::RevisionOverflow)?;
        identity.verified_at = result.verified_at;
        identity.expires_at = result.expires_at;
        Self::store(&env, &key, &identity, result.session_hash);
        IdentityRenewed {
            member_hash,
            revision: identity.revision,
            expires_at: identity.expires_at,
        }
        .publish(&env);
        Ok(())
    }

    pub fn get_admin(env: Env) -> Result<Address, Error> {
        env.storage()
            .instance()
            .get(&DataKey::Admin)
            .ok_or(Error::NotInitialized)
    }

    /// Expired records remain available for reconciliation and repayment.
    pub fn get_identity(env: Env, member_hash: BytesN<32>) -> Option<Identity> {
        env.storage()
            .persistent()
            .get(&DataKey::Identity(member_hash))
    }

    pub fn status(env: Env, member_hash: BytesN<32>) -> Status {
        let now = env.ledger().timestamp();
        match Self::get_identity(env, member_hash) {
            None => Status::Unknown,
            Some(identity) if now >= identity.expires_at => Status::Expired,
            Some(_) => Status::Verified,
        }
    }

    /// Check this before a new reservation and again before disbursement.
    /// Debt and collateral checks remain the lending contracts' responsibility.
    pub fn is_verified(env: Env, member_hash: BytesN<32>) -> bool {
        Self::status(env, member_hash) == Status::Verified
    }
}

impl CreditIdentityRegistry {
    fn authorize(env: &Env, member_hash: &BytesN<32>, result: &Verification) -> Result<(), Error> {
        // Native Soroban authorization covers the network, contract, method
        // and every invocation argument, including the two public digests.
        Self::get_admin(env.clone())?.require_auth();
        let empty = BytesN::from_array(env, &[0; 32]);
        if *member_hash == empty
            || result.session_hash == empty
            || member_hash == &result.session_hash
        {
            return Err(Error::InvalidReference);
        }
        if result.valid_until <= result.verified_at
            || result.valid_until - result.verified_at > MAX_RESULT_AGE
            || result.valid_until > result.expires_at
        {
            return Err(Error::InvalidWindow);
        }
        let now = env.ledger().timestamp();
        if now < result.verified_at || now >= result.valid_until {
            return Err(Error::ResultNotCurrent);
        }
        if env
            .storage()
            .persistent()
            .has(&DataKey::UsedSession(result.session_hash.clone()))
        {
            return Err(Error::SessionUsed);
        }
        Ok(())
    }

    fn store(env: &Env, key: &DataKey, identity: &Identity, session_hash: BytesN<32>) {
        let session = DataKey::UsedSession(session_hash);
        let storage = env.storage().persistent();
        storage.set(key, identity);
        storage.set(&session, &true);
        for entry in [key, &session] {
            storage.extend_ttl(entry, RECORD_TTL_THRESHOLD, RECORD_TTL_EXTEND);
        }
        Self::extend_instance(env);
    }

    fn extend_instance(env: &Env) {
        env.storage()
            .instance()
            .extend_ttl(RECORD_TTL_THRESHOLD, RECORD_TTL_EXTEND);
    }
}

#[cfg(test)]
mod test;
