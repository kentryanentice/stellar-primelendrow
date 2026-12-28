//! The engine's signed word that a loan owes nothing.
//!
//! The vault cannot see pesos, so when a borrower asks for their XLM back it
//! needs someone it trusts to say the loan is settled. This is that: an ed25519
//! signature over the network, the vault and the loan id, checked by the vault's
//! `claim` against the public key its admin set.
//!
//! The key moves no coins. With it alone nothing can leave the vault: `claim`
//! also needs the signature of the wallet that locked, and only ever pays that
//! wallet. So it can live here, where the admin key must not.
//!
//! Env: COLLATERAL_REPAYMENT_KEY (64 hex characters). Unset = borrowers cannot
//! sign for their own return, and the admin's two signatures remain the way.

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use stellar_xdr::{Limits, ScAddress, ScVal, WriteXdr};
use uuid::Uuid;

/// `REPAYMENT_NOTE` in lr_contracts/collateral_vault.
const LABEL: &[u8] = b"primelendrow:repaid:v1";

fn key() -> Option<SigningKey> {
    let bytes = hex::decode(std::env::var("COLLATERAL_REPAYMENT_KEY").ok()?.trim()).ok()?;
    Some(SigningKey::from_bytes(&bytes.try_into().ok()?))
}

/// The public half in hex, as `set_repayment_key` takes it. `None` = not
/// configured, or not 64 hex characters.
pub fn public_key() -> Option<String> {
    key().map(|k| hex::encode(k.verifying_key().to_bytes()))
}

/// The signature `claim` needs for this loan in this vault, in hex. The caller
/// has already established that the loan owes nothing.
pub fn sign(vault: &str, loan_id: Uuid) -> Result<String, &'static str> {
    let key = key().ok_or("Signing for your own XLM is not switched on yet")?;
    sign_with(&key, super::network_passphrase()?, vault, loan_id)
}

/// `repayment_note` in the contract builds these same bytes.
fn sign_with(
    key: &SigningKey,
    passphrase: &str,
    vault: &str,
    loan_id: Uuid,
) -> Result<String, &'static str> {
    const BAD_VAULT: &str = "The vault address on this loan is not valid";
    let vault = vault.parse::<ScAddress>().map_err(|_| BAD_VAULT)?;
    let mut note = LABEL.to_vec();
    note.extend(Sha256::digest(passphrase.as_bytes()));
    note.extend(
        ScVal::Address(vault)
            .to_xdr(Limits::none())
            .map_err(|_| BAD_VAULT)?,
    );
    note.extend(loan_id.as_bytes());
    Ok(hex::encode(key.sign(&note).to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TESTNET: &str = "Test SDF Network ; September 2015";
    const VAULT: &str = "CAEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQTD2L";

    /// The same example as `accepts_the_note_the_engine_signs` in the vault's
    /// tests, where the contract takes this exact signature and pays out.
    #[test]
    fn signs_the_note_the_vault_accepts() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let loan = Uuid::from_bytes([7; 16]);
        assert_eq!(
            sign_with(&key, TESTNET, VAULT, loan).unwrap(),
            "32180887ab0f6b268ea8a7c09e4239d1cfec7174abb7d73a593ccc4228f68049\
             562333b4fdb2cd8d48f5d13c72c9793a2578f80b250e79d9f49da79fbfc41b0b"
        );
    }

    #[test]
    fn a_note_names_one_loan_in_one_vault_on_one_network() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let loan = Uuid::from_bytes([7; 16]);
        let public = "Public Global Stellar Network ; September 2015";
        let other_vault = "CARIIQC4QZRE3BSXB2NCB4UNRWCTKIRQULLJWZ2NRL6FWZP4MMHWS2SI";
        let notes = [
            sign_with(&key, TESTNET, VAULT, loan),
            sign_with(&key, TESTNET, VAULT, Uuid::from_bytes([8; 16])),
            sign_with(&key, TESTNET, other_vault, loan),
            sign_with(&key, public, VAULT, loan),
        ]
        .map(Result::unwrap);
        let distinct: std::collections::HashSet<_> = notes.iter().collect();
        assert_eq!(distinct.len(), notes.len());
        assert!(sign_with(&key, TESTNET, "not a vault", loan).is_err());
    }
}
