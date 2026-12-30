//! On-chain loan registry for PrimeLendRow.
//!
//! A public record of each loan, tied to the borrower's credit identity (the
//! 32-byte member hash in `credit_identity_registry`) and, when XLM is locked,
//! to the vault that holds it. It does **not** move money. Loans are keyed by
//! the same UUID (16 bytes) that Postgres and the vault use.
//!
//! **Only the admin (the engine's Stellar account) can write.** Reads are
//! open. The admin still can't record a loan that breaks these rules:
//!
//!   * the member must be verified in the credit identity registry when the
//!     loan is reserved. Nothing after that asks again, so a member whose
//!     verification has expired can always finish repaying;
//!   * a member has **one** loan at a time, from the reservation until the
//!     loan is over. A default doesn't end it; settling the default does;
//!   * a wallet that locked XLM stays with its member until the loan is over
//!     **and** the coins have left the vault;
//!   * a loan's terms are set once and never rewritten (D8).
//!
//! ```text
//!   reserve ──▶ Pending ──activate──▶ Active ──close──▶ Closed
//!                  ├──decline──▶ Declined  └──mark_defaulted──▶ Defaulted
//!                  └──cancel───▶ Cancelled                          │ reopen
//!                                      Reconciled ◀──reconcile── Reconciling
//! ```
//!
//! **It starts closed.** Loans made before this contract existed are copied in
//! with `import_loan`, and `reserve` is refused until `open` says how many
//! were copied and that number is right. An unfinished copy therefore blocks
//! new loans; it can't hide an old debt.
//!
//! Amounts are whole centavos, mirroring the engine's `BIGINT`.

#![no_std]

mod external;

pub use external::{IdentityRegistryClient, VaultClient, VaultLock};

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, Address, BytesN, Env, Vec,
};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    InvalidAmount = 1,
    InvalidRate = 2, // rate_bps outside 1..=2000 (monthly)
    InvalidTerm = 3, // term outside 3..=12 months
    /// An XLM loan without a vault and wallet, or a deposit loan with them.
    InvalidCollateral = 4,
    LoanExists = 5,
    LoanNotFound = 6,
    /// The member's earlier loan isn't over.
    MemberHasOpenLoan = 7,
    /// Unknown to the credit identity registry, or expired there.
    NotVerified = 8,
    /// The wallet still belongs to another member's loan.
    WalletHeld = 9,
    /// The vault already holds coins under this loan ID.
    CollateralExists = 10,
    /// The vault holds nothing from the wallet this loan was reserved with.
    CollateralMissing = 11,
    /// New loans are refused until the old ones are copied in.
    NotOpen = 12,
    /// The registry is open, so old loans can no longer be copied in.
    ImportClosed = 13,
    /// A copied loan with missing dates or balances that don't fit its status.
    IncompleteLoan = 14,
    /// The number of loans copied in isn't the number expected.
    ImportMismatch = 15,
    NotPending = 16,
    NotActive = 17,
    NotDefaulted = 18,
    NotReconciling = 19,
    /// Something is still owed.
    BalanceRemains = 20,
    /// The balance has moved since the caller read it, usually because this is
    /// a repeat of a payment already recorded.
    StaleBalance = 21,
    ExceedsBalance = 22,
}

/// The three products, mirroring the `loans.product` CHECK.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Product {
    DepositBacked,
    XlmCollateral,
    /// May also have an XLM share, and then it has [`Collateral`] too.
    Guarantor,
}

/// The loan lifecycle, mirroring the `loans.status` CHECK.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Pending,
    Active,
    Closed,
    Defaulted,
    /// Defaulted, and the borrower has been allowed to settle it.
    Reconciling,
    /// Defaulted, then settled.
    Reconciled,
    Declined,
    Cancelled,
}

impl Status {
    /// Over means the member may borrow again. `Defaulted` and `Reconciling`
    /// are not over.
    fn is_over(self) -> bool {
        matches!(
            self,
            Status::Closed | Status::Reconciled | Status::Declined | Status::Cancelled
        )
    }
}

/// Set when the loan is reserved and never rewritten.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Terms {
    pub product: Product,
    pub principal: i128,
    pub rate_bps: u32,
    pub term_months: u32,
    pub policy_version: u64,
}

/// Where the XLM behind a loan is locked, and the wallet that locks it. The
/// vault keeps its record under the same loan ID.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct XlmLock {
    pub vault: Address,
    pub wallet: Address,
}

/// Whether XLM stands behind a loan.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Collateral {
    None,
    Xlm(XlmLock),
}

impl Collateral {
    fn xlm(&self) -> Option<&XlmLock> {
        match self {
            Collateral::None => None,
            Collateral::Xlm(at) => Some(at),
        }
    }
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Loan {
    pub member_hash: BytesN<32>,
    pub terms: Terms,
    pub collateral: Collateral,
    pub status: Status,
    pub principal_outstanding: i128,
    /// What the borrower must still pay to settle a default. Zero until the
    /// loan is reopened for settling.
    pub unsettled: i128,
    pub created_at: u64,
    pub disbursed_at: Option<u64>,
    pub defaulted_at: Option<u64>,
    pub closed_at: Option<u64>,
    /// When a loan older than this contract was copied in.
    pub imported_at: Option<u64>,
    pub updated_at: u64,
}

/// The member a wallet belongs to, and the loans that keep it there.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WalletHold {
    pub member_hash: BytesN<32>,
    pub loans: Vec<BytesN<16>>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    /// The engine's Stellar account, the only writer.
    pub admin: Address,
    pub identity_registry: Address,
    /// False until the old loans have been copied in.
    pub open: bool,
    pub imported: u32,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Config,
    /// One record per loan; key is the loan UUID's 16 bytes.
    Loan(BytesN<16>),
    /// member hash -> the loan that isn't over yet. Absent = free to borrow.
    OpenLoan(BytesN<32>),
    /// wallet -> [`WalletHold`]. May name loans that have since let go; read
    /// it through `current_hold`.
    Wallet(Address),
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoanReserved {
    #[topic]
    pub loan_id: BytesN<16>,
    #[topic]
    pub member_hash: BytesN<32>,
    pub terms: Terms,
    pub collateral: Collateral,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoanImported {
    #[topic]
    pub loan_id: BytesN<16>,
    #[topic]
    pub member_hash: BytesN<32>,
    pub status: Status,
    pub principal_outstanding: i128,
    pub unsettled: i128,
}

/// The old loans are in and new ones are accepted from here on.
#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Opened {
    pub imported: u32,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusChanged {
    #[topic]
    pub loan_id: BytesN<16>,
    pub status: Status,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrincipalReduced {
    #[topic]
    pub loan_id: BytesN<16>,
    pub amount: i128,
    pub outstanding: i128,
}

#[contractevent]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettlementPaid {
    #[topic]
    pub loan_id: BytesN<16>,
    pub amount: i128,
    pub unsettled: i128,
}

const RECORD_TTL_THRESHOLD: u32 = 518_400; // ~30 days of ledgers
const RECORD_TTL_EXTEND: u32 = 3_110_400; // ~180 days

#[contract]
pub struct LoanRegistry;

#[contractimpl]
impl LoanRegistry {
    /// Set the writer and the identity registry atomically at deployment. The
    /// registry is asked one question straight away, so a wrong address fails
    /// the deployment instead of every loan after it.
    pub fn __constructor(env: Env, admin: Address, identity_registry: Address) {
        IdentityRegistryClient::new(&env, &identity_registry)
            .is_verified(&BytesN::from_array(&env, &[0; 32]));
        Self::set_config(
            &env,
            &Config {
                admin,
                identity_registry,
                open: false,
                imported: 0,
            },
        );
    }

    // ----- loans made before this contract -----

    /// Copy in a loan that already exists, exactly as it stands. Admin-only,
    /// and only before `open`. `imported_at` and `updated_at` are set here.
    ///
    /// The same one-loan and wallet rules apply. Verification isn't asked for,
    /// because an old debt still counts when its borrower has expired.
    pub fn import_loan(env: Env, loan_id: BytesN<16>, loan: Loan) -> Result<(), Error> {
        let mut config = Self::authorize(&env);
        if config.open {
            return Err(Error::ImportClosed);
        }
        Self::check_terms(&loan.terms, &loan.collateral)?;
        Self::check_complete(&loan)?;
        Self::check_new(&env, &loan_id, &loan)?;

        let mut loan = loan;
        loan.imported_at = Some(env.ledger().timestamp());
        // A finished loan whose coins are gone has no claim on its wallet,
        // which may be in use by a newer loan.
        if Self::keeps_wallet(&env, &loan_id, &loan) {
            Self::hold_wallet(&env, &loan_id, &loan)?;
        }
        if !loan.status.is_over() {
            Self::take_slot(&env, &loan_id, &loan);
        }
        Self::store(&env, &loan_id, &mut loan);

        config.imported += 1;
        Self::set_config(&env, &config);

        LoanImported {
            loan_id,
            member_hash: loan.member_hash,
            status: loan.status,
            principal_outstanding: loan.principal_outstanding,
            unsettled: loan.unsettled,
        }
        .publish(&env);
        Ok(())
    }

    /// Accept new loans from here on, for good. Admin-only. `imported` is how
    /// many loans should have been copied in; a different count is refused.
    pub fn open(env: Env, imported: u32) -> Result<(), Error> {
        let mut config = Self::authorize(&env);
        if config.open {
            return Err(Error::ImportClosed);
        }
        if config.imported != imported {
            return Err(Error::ImportMismatch);
        }
        config.open = true;
        Self::set_config(&env, &config);
        Opened { imported }.publish(&env);
        Ok(())
    }

    // ----- a new loan -----

    /// Reserve the member's one loan, before any coins are locked or money is
    /// paid. Admin-only. Refused unless the member is verified, has no other
    /// loan and, with XLM, locks it from a wallet no other member's loan holds.
    pub fn reserve(
        env: Env,
        loan_id: BytesN<16>,
        member_hash: BytesN<32>,
        terms: Terms,
        collateral: Collateral,
    ) -> Result<(), Error> {
        let config = Self::authorize(&env);
        if !config.open {
            return Err(Error::NotOpen);
        }
        Self::check_terms(&terms, &collateral)?;
        let mut loan = Loan {
            member_hash,
            terms,
            collateral,
            status: Status::Pending,
            principal_outstanding: 0,
            unsettled: 0,
            created_at: env.ledger().timestamp(),
            disbursed_at: None,
            defaulted_at: None,
            closed_at: None,
            imported_at: None,
            updated_at: 0,
        };
        Self::check_new(&env, &loan_id, &loan)?;
        if !IdentityRegistryClient::new(&env, &config.identity_registry)
            .is_verified(&loan.member_hash)
        {
            return Err(Error::NotVerified);
        }
        if let Some(at) = loan.collateral.xlm() {
            if VaultClient::new(&env, &at.vault).get_lock(&loan_id).is_some() {
                return Err(Error::CollateralExists);
            }
            Self::hold_wallet(&env, &loan_id, &loan)?;
        }
        Self::take_slot(&env, &loan_id, &loan);
        Self::store(&env, &loan_id, &mut loan);

        LoanReserved {
            loan_id,
            member_hash: loan.member_hash,
            terms: loan.terms,
            collateral: loan.collateral,
        }
        .publish(&env);
        Ok(())
    }

    /// The loan was paid out: `pending` -> `active`. Admin-only. With XLM, the
    /// vault must be holding coins from the wallet named in the reservation.
    pub fn activate(env: Env, loan_id: BytesN<16>, disbursed_at: u64) -> Result<(), Error> {
        let mut loan = Self::authorized_loan(&env, &loan_id)?;
        if loan.status != Status::Pending {
            return Err(Error::NotPending);
        }
        if loan.collateral != Collateral::None && !Self::coins_in_vault(&env, &loan_id, &loan) {
            return Err(Error::CollateralMissing);
        }
        loan.principal_outstanding = loan.terms.principal;
        loan.disbursed_at = Some(disbursed_at);
        Self::move_to(&env, loan_id, loan, Status::Active);
        Ok(())
    }

    /// Reject a `pending` loan (failed validation, collateral never locked).
    /// Admin-only. The member may borrow again.
    pub fn decline(env: Env, loan_id: BytesN<16>) -> Result<(), Error> {
        Self::end_pending(env, loan_id, Status::Declined)
    }

    /// The borrower withdrew a `pending` request. Admin-only. The member may
    /// borrow again.
    pub fn cancel(env: Env, loan_id: BytesN<16>) -> Result<(), Error> {
        Self::end_pending(env, loan_id, Status::Cancelled)
    }

    /// Take a payment off the principal: a repayment while `active`, or what
    /// recovery collected after a default. Admin-only.
    ///
    /// `outstanding` is the balance before this payment. A repeat no longer
    /// matches it, so the same payment can't be counted twice.
    pub fn reduce_principal(
        env: Env,
        loan_id: BytesN<16>,
        outstanding: i128,
        amount: i128,
    ) -> Result<(), Error> {
        let mut loan = Self::authorized_loan(&env, &loan_id)?;
        if !matches!(loan.status, Status::Active | Status::Defaulted) {
            return Err(Error::NotActive);
        }
        loan.principal_outstanding = pay_down(loan.principal_outstanding, outstanding, amount)?;
        Self::store(&env, &loan_id, &mut loan);

        PrincipalReduced {
            loan_id,
            amount,
            outstanding: loan.principal_outstanding,
        }
        .publish(&env);
        Ok(())
    }

    /// Close a fully repaid `active` loan. Admin-only. The member may borrow
    /// again; a wallet that locked XLM is free once the coins are home.
    pub fn close(env: Env, loan_id: BytesN<16>, closed_at: u64) -> Result<(), Error> {
        let mut loan = Self::authorized_loan(&env, &loan_id)?;
        if loan.status != Status::Active {
            return Err(Error::NotActive);
        }
        if loan.principal_outstanding != 0 {
            return Err(Error::BalanceRemains);
        }
        loan.closed_at = Some(closed_at);
        Self::move_to(&env, loan_id, loan, Status::Closed);
        Ok(())
    }

    // ----- a default, and settling it -----

    /// Record a default on an `active` loan. Admin-only. The member can't
    /// borrow again until it is settled.
    pub fn mark_defaulted(env: Env, loan_id: BytesN<16>, defaulted_at: u64) -> Result<(), Error> {
        let mut loan = Self::authorized_loan(&env, &loan_id)?;
        if loan.status != Status::Active {
            return Err(Error::NotActive);
        }
        loan.defaulted_at = Some(defaulted_at);
        Self::move_to(&env, loan_id, loan, Status::Defaulted);
        Ok(())
    }

    /// Let the borrower settle a default. Admin-only, and only once recovery
    /// has covered the whole principal. `unsettled` is what others lost on
    /// this loan, which the borrower must now pay back; it can be zero.
    pub fn reopen(env: Env, loan_id: BytesN<16>, unsettled: i128) -> Result<(), Error> {
        let mut loan = Self::authorized_loan(&env, &loan_id)?;
        if loan.status != Status::Defaulted {
            return Err(Error::NotDefaulted);
        }
        if loan.principal_outstanding != 0 {
            return Err(Error::BalanceRemains);
        }
        if !(0..=loan.terms.principal).contains(&unsettled) {
            return Err(Error::InvalidAmount);
        }
        loan.unsettled = unsettled;
        Self::move_to(&env, loan_id, loan, Status::Reconciling);
        Ok(())
    }

    /// Take a payment off what is left to settle. Admin-only. `unsettled` is
    /// the balance before this payment, as in `reduce_principal`.
    pub fn settle(
        env: Env,
        loan_id: BytesN<16>,
        unsettled: i128,
        amount: i128,
    ) -> Result<(), Error> {
        let mut loan = Self::authorized_loan(&env, &loan_id)?;
        if loan.status != Status::Reconciling {
            return Err(Error::NotReconciling);
        }
        loan.unsettled = pay_down(loan.unsettled, unsettled, amount)?;
        Self::store(&env, &loan_id, &mut loan);

        SettlementPaid {
            loan_id,
            amount,
            unsettled: loan.unsettled,
        }
        .publish(&env);
        Ok(())
    }

    /// Accept a default as settled. Admin-only, refused while anything is left
    /// to pay. The member may borrow again.
    pub fn reconcile(env: Env, loan_id: BytesN<16>, closed_at: u64) -> Result<(), Error> {
        let mut loan = Self::authorized_loan(&env, &loan_id)?;
        if loan.status != Status::Reconciling {
            return Err(Error::NotReconciling);
        }
        if loan.unsettled != 0 {
            return Err(Error::BalanceRemains);
        }
        loan.closed_at = Some(closed_at);
        Self::move_to(&env, loan_id, loan, Status::Reconciled);
        Ok(())
    }

    // ----- reads -----

    pub fn get_config(env: Env) -> Config {
        Self::config(&env)
    }

    /// Read a loan, for reconciliation with the engine's own record.
    pub fn get_loan(env: Env, loan_id: BytesN<16>) -> Option<Loan> {
        env.storage().persistent().get(&DataKey::Loan(loan_id))
    }

    /// The loan that keeps this member from borrowing, if any.
    pub fn open_loan_of(env: Env, member_hash: BytesN<32>) -> Option<BytesN<16>> {
        env.storage()
            .persistent()
            .get(&DataKey::OpenLoan(member_hash))
    }

    /// The member this wallet belongs to right now, and the loans that keep it
    /// there. `None` means any verified member may lock XLM from it.
    pub fn wallet_hold(env: Env, wallet: Address) -> Option<WalletHold> {
        Self::current_hold(&env, &wallet)
    }
}

impl LoanRegistry {
    /// The admin signs every write. Returns the configuration it is judged by.
    fn authorize(env: &Env) -> Config {
        let config = Self::config(env);
        config.admin.require_auth();
        config
    }

    fn authorized_loan(env: &Env, loan_id: &BytesN<16>) -> Result<Loan, Error> {
        Self::authorize(env);
        Self::get_loan(env.clone(), loan_id.clone()).ok_or(Error::LoanNotFound)
    }

    fn end_pending(env: Env, loan_id: BytesN<16>, to: Status) -> Result<(), Error> {
        let loan = Self::authorized_loan(&env, &loan_id)?;
        if loan.status != Status::Pending {
            return Err(Error::NotPending);
        }
        Self::move_to(&env, loan_id, loan, to);
        Ok(())
    }

    /// Store the new status. Only a status that ends the loan frees the
    /// member's slot.
    fn move_to(env: &Env, loan_id: BytesN<16>, mut loan: Loan, status: Status) {
        loan.status = status;
        Self::store(env, &loan_id, &mut loan);
        if status.is_over() {
            env.storage()
                .persistent()
                .remove(&DataKey::OpenLoan(loan.member_hash));
        }
        StatusChanged { loan_id, status }.publish(env);
    }

    // ----- what a loan must look like -----

    fn check_terms(terms: &Terms, collateral: &Collateral) -> Result<(), Error> {
        if terms.principal <= 0 {
            return Err(Error::InvalidAmount);
        }
        if !(1..=2000).contains(&terms.rate_bps) {
            return Err(Error::InvalidRate);
        }
        if !(3..=12).contains(&terms.term_months) {
            return Err(Error::InvalidTerm);
        }
        match (terms.product, collateral) {
            (Product::DepositBacked, Collateral::Xlm(_))
            | (Product::XlmCollateral, Collateral::None) => Err(Error::InvalidCollateral),
            _ => Ok(()),
        }
    }

    /// The loan ID is new, and so is the member's need for a slot.
    fn check_new(env: &Env, loan_id: &BytesN<16>, loan: &Loan) -> Result<(), Error> {
        let storage = env.storage().persistent();
        if storage.has(&DataKey::Loan(loan_id.clone())) {
            return Err(Error::LoanExists);
        }
        if !loan.status.is_over() && storage.has(&DataKey::OpenLoan(loan.member_hash.clone())) {
            return Err(Error::MemberHasOpenLoan);
        }
        Ok(())
    }

    /// A copied loan has the dates and balances its status implies, as it
    /// would had it been recorded here from the start.
    fn check_complete(loan: &Loan) -> Result<(), Error> {
        let (paid_out, defaulted, closed) = match loan.status {
            Status::Pending | Status::Declined | Status::Cancelled => (false, false, false),
            Status::Active => (true, false, false),
            Status::Closed => (true, false, true),
            Status::Defaulted | Status::Reconciling => (true, true, false),
            Status::Reconciled => (true, true, true),
        };
        let most_outstanding = match loan.status {
            Status::Active | Status::Defaulted => loan.terms.principal,
            _ => 0,
        };
        let most_unsettled = match loan.status {
            Status::Reconciling => loan.terms.principal,
            _ => 0,
        };
        let complete = loan.member_hash.to_array() != [0; 32]
            && loan.created_at != 0
            && loan.disbursed_at.is_some() == paid_out
            && loan.defaulted_at.is_some() == defaulted
            && loan.closed_at.is_some() == closed
            && (0..=most_outstanding).contains(&loan.principal_outstanding)
            && (0..=most_unsettled).contains(&loan.unsettled);
        if complete {
            Ok(())
        } else {
            Err(Error::IncompleteLoan)
        }
    }

    // ----- the wallet behind the collateral -----

    /// Only coins from the loan's own wallet count. The vault lets anyone lock
    /// against any loan ID, and a stranger's coins must not hold a wallet that
    /// isn't theirs.
    fn coins_in_vault(env: &Env, loan_id: &BytesN<16>, loan: &Loan) -> bool {
        loan.collateral.xlm().is_some_and(|at| {
            VaultClient::new(env, &at.vault)
                .get_lock(loan_id)
                .is_some_and(|lock| lock.depositor == at.wallet)
        })
    }

    /// True until the loan is over and its coins have left the vault. The
    /// vault is asked every time, so no one has to report the coins' return.
    fn keeps_wallet(env: &Env, loan_id: &BytesN<16>, loan: &Loan) -> bool {
        loan.collateral != Collateral::None
            && (!loan.status.is_over() || Self::coins_in_vault(env, loan_id, loan))
    }

    fn current_hold(env: &Env, wallet: &Address) -> Option<WalletHold> {
        let hold: WalletHold = env
            .storage()
            .persistent()
            .get(&DataKey::Wallet(wallet.clone()))?;
        let mut loans = Vec::new(env);
        for loan_id in hold.loans {
            let loan = Self::get_loan(env.clone(), loan_id.clone());
            if loan.is_some_and(|loan| Self::keeps_wallet(env, &loan_id, &loan)) {
                loans.push_back(loan_id);
            }
        }
        (!loans.is_empty()).then_some(WalletHold {
            member_hash: hold.member_hash,
            loans,
        })
    }

    /// Tie the wallet to this loan's member. Their own earlier loans never
    /// stand in the way; they stay on the list until their coins are home.
    fn hold_wallet(env: &Env, loan_id: &BytesN<16>, loan: &Loan) -> Result<(), Error> {
        let Some(at) = loan.collateral.xlm() else {
            return Ok(());
        };
        let mut hold = Self::current_hold(env, &at.wallet).unwrap_or(WalletHold {
            member_hash: loan.member_hash.clone(),
            loans: Vec::new(env),
        });
        if hold.member_hash != loan.member_hash {
            return Err(Error::WalletHeld);
        }
        hold.loans.push_back(loan_id.clone());
        env.storage()
            .persistent()
            .set(&DataKey::Wallet(at.wallet.clone()), &hold);
        Ok(())
    }

    // ----- storage -----

    fn config(env: &Env) -> Config {
        // Always there: the constructor writes it as the contract is created.
        env.storage().instance().get(&DataKey::Config).unwrap()
    }

    fn set_config(env: &Env, config: &Config) {
        env.storage().instance().set(&DataKey::Config, config);
        Self::extend_instance(env);
    }

    fn take_slot(env: &Env, loan_id: &BytesN<16>, loan: &Loan) {
        env.storage()
            .persistent()
            .set(&DataKey::OpenLoan(loan.member_hash.clone()), loan_id);
    }

    /// Every write goes through here, so a loan that is still being paid keeps
    /// its own record, its member's slot and its wallet's hold alive together.
    fn store(env: &Env, loan_id: &BytesN<16>, loan: &mut Loan) {
        loan.updated_at = env.ledger().timestamp();
        let storage = env.storage().persistent();
        let key = DataKey::Loan(loan_id.clone());
        storage.set(&key, loan);

        let slot = DataKey::OpenLoan(loan.member_hash.clone());
        let wallet = loan.collateral.xlm().map(|at| DataKey::Wallet(at.wallet.clone()));
        for entry in [Some(key), Some(slot), wallet].into_iter().flatten() {
            if storage.has(&entry) {
                storage.extend_ttl(&entry, RECORD_TTL_THRESHOLD, RECORD_TTL_EXTEND);
            }
        }
        Self::extend_instance(env);
    }

    fn extend_instance(env: &Env) {
        env.storage()
            .instance()
            .extend_ttl(RECORD_TTL_THRESHOLD, RECORD_TTL_EXTEND);
    }
}

/// `balance` less `amount`, provided `expected` is still the balance.
fn pay_down(balance: i128, expected: i128, amount: i128) -> Result<i128, Error> {
    if amount <= 0 {
        return Err(Error::InvalidAmount);
    }
    if expected != balance {
        return Err(Error::StaleBalance);
    }
    if amount > balance {
        return Err(Error::ExceedsBalance);
    }
    Ok(balance - amount)
}

#[cfg(test)]
mod test;
