//! The two contracts this registry asks before it writes anything.
//!
//! Both calls only read. If either contract doesn't answer, the whole
//! transaction fails, so nothing is ever recorded on a guess.

use soroban_sdk::{contractclient, contracttype, Address, BytesN, Env};

/// The question asked of `credit_identity_registry`.
#[contractclient(name = "IdentityRegistryClient")]
// The trait exists to generate the client; nothing implements it here.
#[allow(dead_code)]
pub trait IdentityRegistry {
    fn is_verified(env: Env, member_hash: BytesN<32>) -> bool;
}

/// The one field needed from the vault's own `Lock`. The others are ignored
/// when it is read, so this fits every vault version a loan may point at.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultLock {
    pub depositor: Address,
}

/// The question asked of `collateral_vault`. The vault deletes a lock when its
/// coins leave, so `None` means it holds nothing for that loan.
#[contractclient(name = "VaultClient")]
#[allow(dead_code)]
pub trait Vault {
    fn get_lock(env: Env, loan_id: BytesN<16>) -> Option<VaultLock>;
}
