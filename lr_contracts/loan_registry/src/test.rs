#![cfg(test)]

//! These run against the real `credit_identity_registry` and
//! `collateral_vault`, not stand-ins. Only the vault's price feed is a mock.

extern crate std;

use super::*;
use collateral_vault::{Asset, CollateralVault, CollateralVaultClient, PriceData, Quote};
use credit_identity_registry::{
    CreditIdentityRegistry, CreditIdentityRegistryClient, Verification,
};
use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};
use soroban_sdk::{token::StellarAssetClient, vec, Event as _, Symbol};

const NOW: u64 = 1_700_000_000;
/// When a member verified by `World::verify` stops being verified.
const EXPIRES: u64 = NOW + 1_000;

/// 5,000.00 pesos, which at 120% and 20.00 pesos per XLM needs 300 XLM.
const PRINCIPAL: i128 = 500_000;
const COINS: i128 = 300 * collateral_vault::STROOPS_PER_XLM;

/// Always answers $0.40 per XLM, as of the moment it is asked.
#[contract]
pub struct Feed;

#[contractimpl]
impl Feed {
    pub fn decimals(_env: Env) -> u32 {
        14
    }

    pub fn lastprice(env: Env, _asset: Asset) -> Option<PriceData> {
        Some(PriceData {
            price: 40_000_000_000_000,
            timestamp: env.ledger().timestamp(),
        })
    }
}

fn quote() -> Quote {
    Quote {
        php_per_xlm_centavos: 2_000,
        usd_per_xlm_e8: 40_000_000,
        php_per_usd_centavos: 5_000,
    }
}

struct World<'a> {
    env: Env,
    reg: LoanRegistryClient<'a>,
    identities: CreditIdentityRegistryClient<'a>,
    vault: CollateralVaultClient<'a>,
    xlm: StellarAssetClient<'a>,
    admin: Address,
}

// Exercise the release binary in CI and the native contract by default.
fn register(env: &Env, admin: &Address, identities: &Address) -> Address {
    let args = (admin.clone(), identities.clone());
    match std::env::var_os("LR_CONTRACT_WASM") {
        Some(path) => {
            let wasm = std::fs::read(path).expect("read the contract WASM");
            env.register(wasm.as_slice(), args)
        }
        None => env.register(LoanRegistry, args),
    }
}

impl<'a> World<'a> {
    /// The registry as deployed: nothing copied in, closed to new loans.
    fn deployed() -> World<'a> {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().set_timestamp(NOW);

        let verifier = Address::generate(&env);
        let identities = env.register(CreditIdentityRegistry, (verifier,));
        let xlm = env.register_stellar_asset_contract_v2(Address::generate(&env));
        let vault = CollateralVaultClient::new(&env, &env.register(CollateralVault, ()));
        vault.initialize(
            &Address::generate(&env),
            &xlm.address(),
            &env.register(Feed, ()),
            &Asset::Other(Symbol::new(&env, "XLM")),
            &1,
            &12_000,
        );
        let admin = Address::generate(&env);
        World {
            reg: LoanRegistryClient::new(&env, &register(&env, &admin, &identities)),
            identities: CreditIdentityRegistryClient::new(&env, &identities),
            vault,
            xlm: StellarAssetClient::new(&env, &xlm.address()),
            admin,
            env,
        }
    }

    /// Open for new loans, with nothing copied in.
    fn new() -> World<'a> {
        let world = World::deployed();
        world.reg.open(&0);
        world
    }

    fn hash(&self, byte: u8) -> BytesN<32> {
        BytesN::from_array(&self.env, &[byte; 32])
    }

    fn id(&self, byte: u8) -> BytesN<16> {
        BytesN::from_array(&self.env, &[byte; 16])
    }

    /// A member verified until `EXPIRES`.
    fn member(&self, byte: u8) -> BytesN<32> {
        let member = self.hash(byte);
        self.identities.record_identity(
            &member,
            &Verification {
                session_hash: self.hash(byte + 100),
                verified_at: NOW,
                valid_until: NOW + 300,
                expires_at: EXPIRES,
            },
        );
        member
    }

    fn wallet(&self) -> Address {
        let wallet = Address::generate(&self.env);
        self.xlm.mint(&wallet, &(COINS * 4));
        wallet
    }

    fn from(&self, wallet: &Address) -> Collateral {
        Collateral::Xlm(XlmLock {
            vault: self.vault.address.clone(),
            wallet: wallet.clone(),
        })
    }

    fn try_reserve(
        &self,
        loan: u8,
        member: &BytesN<32>,
        product: Product,
        collateral: Collateral,
    ) -> Result<(), Error> {
        match self.reg.try_reserve(&self.id(loan), member, &terms(product), &collateral) {
            Ok(done) => {
                done.unwrap();
                Ok(())
            }
            Err(refused) => Err(refused.expect("refused by one of the registry's own rules")),
        }
    }

    /// A deposit-backed loan, the simplest kind.
    fn try_borrow(&self, loan: u8, member: &BytesN<32>) -> Result<(), Error> {
        self.try_reserve(loan, member, Product::DepositBacked, Collateral::None)
    }

    /// An XLM loan from `wallet`.
    fn try_borrow_xlm(&self, loan: u8, member: &BytesN<32>, wallet: &Address) -> Result<(), Error> {
        self.try_reserve(loan, member, Product::XlmCollateral, self.from(wallet))
    }

    fn lock(&self, loan: u8, wallet: &Address) {
        self.vault.lock(wallet, &self.id(loan), &COINS, &PRINCIPAL, &quote());
    }

    /// The vault sends the coins home.
    fn send_home(&self, loan: u8) {
        self.vault.mark_repaid(&self.id(loan));
        self.vault.release(&self.id(loan));
    }

    fn repay_and_close(&self, loan: u8) {
        let id = self.id(loan);
        let owed = self.reg.get_loan(&id).unwrap().principal_outstanding;
        self.reg.reduce_principal(&id, &owed, &owed);
        self.reg.close(&id, &(NOW + 500));
    }

    /// A loan as Postgres would hand it over: active, partly repaid.
    fn old_loan(&self, member: u8) -> Loan {
        Loan {
            member_hash: self.hash(member),
            terms: terms(Product::DepositBacked),
            collateral: Collateral::None,
            status: Status::Active,
            principal_outstanding: 300_000,
            unsettled: 0,
            created_at: NOW - 9_000,
            disbursed_at: Some(NOW - 8_000),
            defaulted_at: None,
            closed_at: None,
            imported_at: None,
            updated_at: NOW - 7_000,
        }
    }
}

fn terms(product: Product) -> Terms {
    Terms {
        product,
        principal: PRINCIPAL,
        rate_bps: 200,
        term_months: 3,
        policy_version: 1,
    }
}

// ---- a loan from start to finish --------------------------------------------

#[test]
fn a_verified_member_borrows_repays_and_can_borrow_again() {
    let w = World::new();
    let member = w.member(1);
    let id = w.id(1);

    assert_eq!(w.try_borrow(1, &member), Ok(()));
    let pending = w.reg.get_loan(&id).unwrap();
    assert_eq!(pending.member_hash, member);
    assert_eq!(pending.terms, terms(Product::DepositBacked));
    assert_eq!(pending.status, Status::Pending);
    assert_eq!(pending.principal_outstanding, 0);
    assert_eq!(pending.created_at, NOW);
    assert_eq!(w.reg.open_loan_of(&member), Some(id.clone()));

    w.reg.activate(&id, &(NOW + 5));
    let active = w.reg.get_loan(&id).unwrap();
    assert_eq!(active.status, Status::Active);
    assert_eq!(active.principal_outstanding, PRINCIPAL);
    assert_eq!(active.disbursed_at, Some(NOW + 5));

    w.reg.reduce_principal(&id, &PRINCIPAL, &200_000);
    assert_eq!(w.reg.try_close(&id, &(NOW + 9)), Err(Ok(Error::BalanceRemains)));
    w.reg.reduce_principal(&id, &300_000, &300_000);
    w.reg.close(&id, &(NOW + 9));

    let closed = w.reg.get_loan(&id).unwrap();
    assert_eq!(closed.status, Status::Closed);
    assert_eq!(closed.closed_at, Some(NOW + 9));
    // Everything set at the start is still what it was.
    assert_eq!(closed.terms, pending.terms);
    assert_eq!(closed.member_hash, member);

    assert_eq!(w.reg.open_loan_of(&member), None);
    assert_eq!(w.try_borrow(2, &member), Ok(()));
}

#[test]
fn a_reservation_is_public() {
    let w = World::new();
    let member = w.member(1);
    let wallet = w.wallet();
    assert_eq!(w.try_borrow_xlm(1, &member, &wallet), Ok(()));
    assert_eq!(
        w.env.events().all().filter_by_contract(&w.reg.address),
        [LoanReserved {
            loan_id: w.id(1),
            member_hash: member,
            terms: terms(Product::XlmCollateral),
            collateral: w.from(&wallet),
        }
        .to_xdr(&w.env, &w.reg.address)]
    );
}

// ---- the credit identity ----------------------------------------------------

#[test]
fn only_a_verified_member_can_reserve() {
    let w = World::new();
    let member = w.member(1);

    assert_eq!(w.try_borrow(1, &w.hash(9)), Err(Error::NotVerified));
    assert_eq!(w.try_borrow(1, &w.hash(0)), Err(Error::NotVerified));

    w.env.ledger().set_timestamp(EXPIRES);
    assert_eq!(w.try_borrow(1, &member), Err(Error::NotVerified));
    assert_eq!(w.reg.get_loan(&w.id(1)), None);
    assert_eq!(w.reg.open_loan_of(&member), None);

    w.env.ledger().set_timestamp(EXPIRES - 1);
    assert_eq!(w.try_borrow(1, &member), Ok(()));
}

#[test]
fn an_expired_member_can_still_finish_repaying() {
    let w = World::new();
    let member = w.member(1);
    w.try_borrow(1, &member).unwrap();
    w.reg.activate(&w.id(1), &NOW);

    w.env.ledger().set_timestamp(EXPIRES + 1);
    w.repay_and_close(1);
    assert_eq!(w.reg.get_loan(&w.id(1)).unwrap().status, Status::Closed);
    // The loan is over, but a new one needs a renewed verification.
    assert_eq!(w.try_borrow(2, &member), Err(Error::NotVerified));
}

#[test]
fn an_expired_member_can_still_settle_a_default() {
    let w = World::new();
    let member = w.member(1);
    w.try_borrow(1, &member).unwrap();
    w.reg.activate(&w.id(1), &NOW);

    w.env.ledger().set_timestamp(EXPIRES + 1);
    w.reg.mark_defaulted(&w.id(1), &EXPIRES);
    w.reg.reduce_principal(&w.id(1), &PRINCIPAL, &PRINCIPAL);
    w.reg.reopen(&w.id(1), &100_000);
    w.reg.settle(&w.id(1), &100_000, &100_000);
    w.reg.reconcile(&w.id(1), &(EXPIRES + 1));
    assert_eq!(w.reg.open_loan_of(&member), None);
}

#[test]
#[should_panic]
fn deploying_with_a_wrong_identity_registry_fails() {
    let env = Env::default();
    let admin = Address::generate(&env);
    register(&env, &admin, &Address::generate(&env));
}

// ---- one loan at a time -----------------------------------------------------

#[test]
fn a_second_loan_is_refused_until_the_first_is_over() {
    let w = World::new();
    let member = w.member(1);
    let wallet = w.wallet();
    let refused = |when: &str| {
        for (product, collateral) in [
            (Product::DepositBacked, Collateral::None),
            (Product::Guarantor, Collateral::None),
            (Product::Guarantor, w.from(&wallet)),
            (Product::XlmCollateral, w.from(&wallet)),
        ] {
            assert_eq!(
                w.try_reserve(2, &member, product, collateral),
                Err(Error::MemberHasOpenLoan),
                "{when}"
            );
        }
        assert_eq!(w.reg.open_loan_of(&member), Some(w.id(1)), "{when}");
        assert_eq!(w.reg.wallet_hold(&wallet), None, "{when}");
    };

    w.try_borrow(1, &member).unwrap();
    refused("pending");
    w.reg.activate(&w.id(1), &NOW);
    refused("active");
    w.reg.reduce_principal(&w.id(1), &PRINCIPAL, &499_999);
    refused("partly repaid");
    w.reg.reduce_principal(&w.id(1), &1, &1);
    refused("repaid but not closed");
    w.reg.close(&w.id(1), &NOW);
    assert_eq!(w.try_borrow_xlm(2, &member, &wallet), Ok(()));
}

#[test]
fn a_default_blocks_new_loans_until_it_is_settled() {
    let w = World::new();
    let member = w.member(1);
    let id = w.id(1);
    let refused = |when: &str| {
        assert_eq!(w.try_borrow(2, &member), Err(Error::MemberHasOpenLoan), "{when}");
    };
    w.try_borrow(1, &member).unwrap();
    assert_eq!(w.reg.try_mark_defaulted(&id, &NOW), Err(Ok(Error::NotActive)));
    w.reg.activate(&id, &NOW);
    w.reg.reduce_principal(&id, &PRINCIPAL, &100_000);

    w.reg.mark_defaulted(&id, &(NOW + 7));
    let defaulted = w.reg.get_loan(&id).unwrap();
    assert_eq!(defaulted.status, Status::Defaulted);
    assert_eq!(defaulted.defaulted_at, Some(NOW + 7));
    assert_eq!(defaulted.principal_outstanding, 400_000);
    refused("defaulted");

    // Settling starts only once recovery has covered the principal.
    assert_eq!(w.reg.try_reopen(&id, &250_000), Err(Ok(Error::BalanceRemains)));
    w.reg.reduce_principal(&id, &400_000, &400_000);
    refused("recovered");
    for impossible in [-1, PRINCIPAL + 1] {
        assert_eq!(w.reg.try_reopen(&id, &impossible), Err(Ok(Error::InvalidAmount)));
    }

    w.reg.reopen(&id, &250_000);
    refused("reopened");
    w.reg.settle(&id, &250_000, &249_999);
    assert_eq!(w.reg.try_reconcile(&id, &NOW), Err(Ok(Error::BalanceRemains)));
    refused("partly settled");
    w.reg.settle(&id, &1, &1);
    refused("settled but not accepted");

    w.reg.reconcile(&id, &(NOW + 9));
    let settled = w.reg.get_loan(&id).unwrap();
    assert_eq!(settled.status, Status::Reconciled);
    assert_eq!(settled.defaulted_at, Some(NOW + 7));
    assert_eq!(settled.closed_at, Some(NOW + 9));
    assert_eq!(w.try_borrow(2, &member), Ok(()));
}

#[test]
fn a_default_that_cost_no_one_else_can_be_settled_at_zero() {
    let w = World::new();
    let member = w.member(1);
    w.try_borrow(1, &member).unwrap();
    w.reg.activate(&w.id(1), &NOW);
    w.reg.mark_defaulted(&w.id(1), &NOW);
    w.reg.reduce_principal(&w.id(1), &PRINCIPAL, &PRINCIPAL);
    w.reg.reopen(&w.id(1), &0);
    w.reg.reconcile(&w.id(1), &NOW);
    assert_eq!(w.reg.open_loan_of(&member), None);
}

#[test]
fn a_cancelled_or_declined_request_frees_the_member() {
    let w = World::new();
    let member = w.member(1);
    w.try_borrow(1, &member).unwrap();
    w.reg.cancel(&w.id(1));
    assert_eq!(w.reg.get_loan(&w.id(1)).unwrap().status, Status::Cancelled);

    w.try_borrow(2, &member).unwrap();
    w.reg.decline(&w.id(2));
    assert_eq!(w.reg.get_loan(&w.id(2)).unwrap().status, Status::Declined);

    assert_eq!(w.try_borrow(3, &member), Ok(()));
}

// ---- the vault and the wallet -----------------------------------------------

#[test]
fn an_xlm_loan_is_paid_only_against_coins_from_its_own_wallet() {
    let w = World::new();
    let member = w.member(1);
    let (wallet, stranger) = (w.wallet(), w.wallet());

    w.try_borrow_xlm(1, &member, &wallet).unwrap();
    assert_eq!(w.reg.get_loan(&w.id(1)).unwrap().collateral, w.from(&wallet));
    assert_eq!(w.reg.try_activate(&w.id(1), &NOW), Err(Ok(Error::CollateralMissing)));

    // A stranger may lock against any loan ID. It pays for nothing here, and
    // once the request is cancelled it doesn't keep the member's wallet.
    w.lock(1, &stranger);
    assert_eq!(w.reg.try_activate(&w.id(1), &NOW), Err(Ok(Error::CollateralMissing)));
    w.reg.cancel(&w.id(1));
    assert_eq!(w.reg.wallet_hold(&wallet), None);

    // An ID the vault already knows can't be reserved.
    assert_eq!(w.try_borrow_xlm(1, &member, &wallet), Err(Error::LoanExists));
    w.lock(2, &stranger);
    assert_eq!(w.try_borrow_xlm(2, &member, &wallet), Err(Error::CollateralExists));

    w.try_borrow_xlm(3, &member, &wallet).unwrap();
    w.lock(3, &wallet);
    w.reg.activate(&w.id(3), &NOW);
    assert_eq!(w.reg.get_loan(&w.id(3)).unwrap().status, Status::Active);
}

#[test]
fn a_wallet_stays_with_its_member_until_the_coins_are_home() {
    let w = World::new();
    let (first, second) = (w.member(1), w.member(2));
    let wallet = w.wallet();
    let refused = |when: &str| {
        for product in [Product::XlmCollateral, Product::Guarantor] {
            assert_eq!(
                w.try_reserve(2, &second, product, w.from(&wallet)),
                Err(Error::WalletHeld),
                "{when}"
            );
        }
        assert_eq!(w.reg.open_loan_of(&second), None, "{when}");
        assert_eq!(w.reg.wallet_hold(&wallet).unwrap().member_hash, first, "{when}");
    };

    w.try_borrow_xlm(1, &first, &wallet).unwrap();
    refused("pending");
    w.lock(1, &wallet);
    refused("locked");
    w.reg.activate(&w.id(1), &NOW);
    refused("active");
    w.repay_and_close(1);
    refused("closed, coins still in the vault");
    w.vault.mark_repaid(&w.id(1));
    refused("coins about to go home");
    w.vault.release(&w.id(1));

    assert_eq!(w.reg.wallet_hold(&wallet), None);
    assert_eq!(w.try_borrow_xlm(2, &second, &wallet), Ok(()));
    assert_eq!(w.reg.wallet_hold(&wallet).unwrap().member_hash, second);
}

#[test]
fn seized_coins_do_not_free_the_wallet_before_the_default_is_settled() {
    let w = World::new();
    let (first, second) = (w.member(1), w.member(2));
    let wallet = w.wallet();
    let id = w.id(1);
    let refused = |when: &str| {
        assert_eq!(w.try_borrow_xlm(2, &second, &wallet), Err(Error::WalletHeld), "{when}");
        assert_eq!(w.try_borrow(3, &first), Err(Error::MemberHasOpenLoan), "{when}");
    };

    // A guarantor loan with an XLM share is held to the same rule.
    w.try_reserve(1, &first, Product::Guarantor, w.from(&wallet)).unwrap();
    w.lock(1, &wallet);
    w.reg.activate(&id, &NOW);
    w.reg.mark_defaulted(&id, &NOW);
    refused("defaulted");
    w.vault.mark_defaulted(&id);
    w.vault.seize(&id, &Address::generate(&w.env), &quote());
    assert_eq!(w.vault.get_lock(&id), None);
    refused("seized");
    w.reg.reduce_principal(&id, &PRINCIPAL, &PRINCIPAL);
    w.reg.reopen(&id, &50_000);
    refused("reopened");
    w.reg.settle(&id, &50_000, &50_000);
    refused("settled but not accepted");

    w.reg.reconcile(&id, &NOW);
    assert_eq!(w.try_borrow_xlm(2, &second, &wallet), Ok(()));
}

#[test]
fn a_cancelled_request_keeps_the_wallet_while_its_coins_are_in_the_vault() {
    let w = World::new();
    let (first, second) = (w.member(1), w.member(2));
    let wallet = w.wallet();
    w.try_borrow_xlm(1, &first, &wallet).unwrap();
    w.lock(1, &wallet);
    w.reg.cancel(&w.id(1));
    assert_eq!(w.try_borrow_xlm(2, &second, &wallet), Err(Error::WalletHeld));
    w.send_home(1);
    assert_eq!(w.try_borrow_xlm(2, &second, &wallet), Ok(()));
}

#[test]
fn a_member_can_reuse_their_own_wallet_but_every_loan_must_let_go() {
    let w = World::new();
    let (first, second) = (w.member(1), w.member(2));
    let wallet = w.wallet();
    for loan in [1, 2] {
        // The second loan starts while the first one's coins are still locked.
        assert_eq!(w.try_borrow_xlm(loan, &first, &wallet), Ok(()));
        w.lock(loan, &wallet);
        w.reg.activate(&w.id(loan), &NOW);
        w.repay_and_close(loan);
    }
    assert_eq!(
        w.reg.wallet_hold(&wallet).unwrap().loans,
        vec![&w.env, w.id(1), w.id(2)]
    );

    // The newer loan's coins come home first; the older one still counts.
    w.send_home(2);
    assert_eq!(w.reg.wallet_hold(&wallet).unwrap().loans, vec![&w.env, w.id(1)]);
    assert_eq!(w.try_borrow_xlm(3, &second, &wallet), Err(Error::WalletHeld));
    w.send_home(1);
    assert_eq!(w.try_borrow_xlm(3, &second, &wallet), Ok(()));
}

// ---- copying in the old loans -----------------------------------------------

#[test]
fn new_loans_wait_until_the_old_ones_are_copied_in() {
    let w = World::deployed();
    let member = w.member(1);
    assert_eq!(w.try_borrow(1, &member), Err(Error::NotOpen));

    w.reg.import_loan(&w.id(8), &w.old_loan(8));
    assert_eq!(w.try_borrow(1, &member), Err(Error::NotOpen));

    // Opening needs the right count, both ways.
    for wrong in [0, 2] {
        assert_eq!(w.reg.try_open(&wrong), Err(Ok(Error::ImportMismatch)));
    }
    assert_eq!(w.try_borrow(1, &member), Err(Error::NotOpen));

    w.reg.open(&1);
    assert_eq!(
        w.reg.get_config(),
        Config {
            admin: w.admin.clone(),
            identity_registry: w.identities.address.clone(),
            open: true,
            imported: 1,
        }
    );
    assert_eq!(w.try_borrow(1, &member), Ok(()));

    // It can't go back to copying.
    assert_eq!(
        w.reg.try_import_loan(&w.id(9), &w.old_loan(9)),
        Err(Ok(Error::ImportClosed))
    );
    assert_eq!(w.reg.try_open(&1), Err(Ok(Error::ImportClosed)));
}

#[test]
fn an_old_loan_keeps_its_balance_and_its_restrictions() {
    let w = World::deployed();
    let wallet = w.wallet();
    let (first, second) = (w.member(1), w.member(2));
    w.lock(1, &wallet);
    let old = Loan {
        terms: terms(Product::XlmCollateral),
        collateral: w.from(&wallet),
        ..w.old_loan(1)
    };
    w.reg.import_loan(&w.id(1), &old);

    let copied = w.reg.get_loan(&w.id(1)).unwrap();
    assert_eq!(
        copied,
        Loan {
            imported_at: Some(NOW),
            updated_at: NOW,
            ..old
        }
    );

    // It can still be repaid while the rest are being copied.
    w.reg.reduce_principal(&w.id(1), &300_000, &100_000);
    w.reg.open(&1);
    assert_eq!(w.try_borrow(2, &first), Err(Error::MemberHasOpenLoan));
    assert_eq!(w.try_borrow_xlm(2, &second, &wallet), Err(Error::WalletHeld));

    w.repay_and_close(1);
    assert_eq!(w.try_borrow(2, &first), Ok(()));
    assert_eq!(w.try_borrow_xlm(3, &second, &wallet), Err(Error::WalletHeld));
    w.send_home(1);
    assert_eq!(w.try_borrow_xlm(3, &second, &wallet), Ok(()));
}

#[test]
fn an_old_default_still_blocks_and_can_be_settled() {
    let w = World::deployed();
    let (first, second) = (w.member(1), w.member(2));
    let defaulted = Loan {
        status: Status::Defaulted,
        principal_outstanding: 0,
        defaulted_at: Some(NOW - 5_000),
        ..w.old_loan(1)
    };
    let settling = Loan {
        member_hash: second.clone(),
        status: Status::Reconciling,
        unsettled: 70_000,
        ..defaulted.clone()
    };
    w.reg.import_loan(&w.id(1), &defaulted);
    w.reg.import_loan(&w.id(2), &settling);
    w.reg.open(&2);
    for member in [&first, &second] {
        assert_eq!(w.try_borrow(3, member), Err(Error::MemberHasOpenLoan));
    }

    w.reg.reopen(&w.id(1), &0);
    w.reg.reconcile(&w.id(1), &NOW);
    w.reg.settle(&w.id(2), &70_000, &70_000);
    w.reg.reconcile(&w.id(2), &NOW);
    assert_eq!(w.try_borrow(3, &first), Ok(()));
    assert_eq!(w.try_borrow(4, &second), Ok(()));
}

#[test]
fn a_finished_old_loan_holds_its_wallet_only_while_its_coins_are_there() {
    let w = World::deployed();
    let (waiting, gone) = (w.wallet(), w.wallet());
    let closed = |wallet: &Address| Loan {
        terms: terms(Product::XlmCollateral),
        collateral: w.from(wallet),
        status: Status::Closed,
        principal_outstanding: 0,
        closed_at: Some(NOW - 100),
        ..w.old_loan(1)
    };
    w.lock(1, &waiting);
    w.reg.import_loan(&w.id(1), &closed(&waiting));

    // Another member's newer loan already uses the second wallet, and the
    // finished one must not take it back, whichever is copied first.
    let newer = Loan {
        member_hash: w.hash(2),
        status: Status::Active,
        principal_outstanding: PRINCIPAL,
        closed_at: None,
        ..closed(&gone)
    };
    w.lock(3, &gone);
    w.reg.import_loan(&w.id(2), &closed(&gone));
    w.reg.import_loan(&w.id(3), &newer);
    w.reg.import_loan(&w.id(4), &closed(&gone));
    assert_eq!(w.reg.wallet_hold(&gone).unwrap().loans, vec![&w.env, w.id(3)]);

    w.reg.open(&4);
    let (first, third) = (w.member(1), w.member(3));
    assert_eq!(w.reg.open_loan_of(&first), None);
    assert_eq!(w.try_borrow_xlm(5, &third, &waiting), Err(Error::WalletHeld));
    assert_eq!(w.try_borrow_xlm(5, &first, &waiting), Ok(()));
}

#[test]
fn copying_refuses_duplicates_and_conflicts() {
    let w = World::deployed();
    let wallet = w.wallet();
    let xlm = |member| Loan {
        terms: terms(Product::XlmCollateral),
        collateral: w.from(&wallet),
        ..w.old_loan(member)
    };
    w.reg.import_loan(&w.id(1), &xlm(1));

    let refused = |loan: u8, old: Loan| w.reg.try_import_loan(&w.id(loan), &old);
    assert_eq!(refused(1, xlm(1)), Err(Ok(Error::LoanExists)));
    assert_eq!(refused(2, w.old_loan(1)), Err(Ok(Error::MemberHasOpenLoan)));
    assert_eq!(refused(2, xlm(2)), Err(Ok(Error::WalletHeld)));

    // Nothing refused was counted or kept.
    assert_eq!(w.reg.get_config().imported, 1);
    assert_eq!(w.reg.get_loan(&w.id(2)), None);
    assert_eq!(w.reg.open_loan_of(&w.hash(2)), None);
}

#[test]
fn copying_refuses_incomplete_loans() {
    let w = World::deployed();
    let old = || w.old_loan(1);
    let closed = || Loan {
        status: Status::Closed,
        principal_outstanding: 0,
        closed_at: Some(NOW),
        ..old()
    };
    let settling = || Loan {
        status: Status::Reconciling,
        principal_outstanding: 0,
        unsettled: 70_000,
        defaulted_at: Some(NOW),
        ..old()
    };
    for (what, incomplete) in [
        ("no member", Loan { member_hash: w.hash(0), ..old() }),
        ("no application date", Loan { created_at: 0, ..old() }),
        ("active, never paid out", Loan { disbursed_at: None, ..old() }),
        ("active, but closed", Loan { closed_at: Some(NOW), ..old() }),
        ("active, but defaulted", Loan { defaulted_at: Some(NOW), ..old() }),
        ("active, with a settlement", Loan { unsettled: 1, ..old() }),
        ("owes more than it borrowed", Loan { principal_outstanding: PRINCIPAL + 1, ..old() }),
        ("owes less than nothing", Loan { principal_outstanding: -1, ..old() }),
        ("pending, but paid out", Loan { status: Status::Pending, principal_outstanding: 0, ..old() }),
        ("defaulted, no date", Loan { status: Status::Defaulted, ..old() }),
        ("closed, no date", Loan { closed_at: None, ..closed() }),
        ("closed, still owing", Loan { principal_outstanding: 1, ..closed() }),
        ("settling, recovery unfinished", Loan { principal_outstanding: 1, ..settling() }),
        ("settling more than it borrowed", Loan { unsettled: PRINCIPAL + 1, ..settling() }),
        ("settled, still owing", Loan { status: Status::Reconciled, closed_at: Some(NOW), ..settling() }),
    ] {
        assert_eq!(
            w.reg.try_import_loan(&w.id(1), &incomplete),
            Err(Ok(Error::IncompleteLoan)),
            "{what}"
        );
    }
    let no_vault = Loan { terms: terms(Product::XlmCollateral), ..old() };
    assert_eq!(
        w.reg.try_import_loan(&w.id(1), &no_vault),
        Err(Ok(Error::InvalidCollateral))
    );

    // Each of the shapes above is accepted when it is complete.
    let pending = Loan {
        status: Status::Pending,
        principal_outstanding: 0,
        disbursed_at: None,
        ..old()
    };
    let shapes = [
        old(),
        closed(),
        settling(),
        pending.clone(),
        Loan { status: Status::Cancelled, ..pending.clone() },
        Loan { status: Status::Declined, ..pending },
        Loan { status: Status::Defaulted, defaulted_at: Some(NOW), ..old() },
        Loan { status: Status::Reconciled, unsettled: 0, closed_at: Some(NOW), ..settling() },
    ];
    for (n, shape) in (1u8..).zip(shapes) {
        w.reg.import_loan(&w.id(n), &Loan { member_hash: w.hash(n), ..shape });
    }
    assert_eq!(w.reg.get_config().imported, 8);
}

// ---- repeats, bad input and the wrong moment --------------------------------

#[test]
fn a_repeated_request_changes_nothing() {
    let w = World::new();
    let (member, other) = (w.member(1), w.member(2));
    let id = w.id(1);
    w.try_borrow(1, &member).unwrap();

    // The same loan ID is one loan, whoever asks again.
    assert_eq!(w.try_borrow(1, &member), Err(Error::LoanExists));
    assert_eq!(w.try_borrow(1, &other), Err(Error::LoanExists));
    assert_eq!(w.reg.get_loan(&id).unwrap().member_hash, member);
    assert_eq!(w.reg.open_loan_of(&other), None);

    w.reg.activate(&id, &NOW);
    assert_eq!(w.reg.try_activate(&id, &NOW), Err(Ok(Error::NotPending)));

    // Two equal payments in a row are fine; the same one twice is not.
    w.reg.reduce_principal(&id, &PRINCIPAL, &100_000);
    let repeat = w.reg.try_reduce_principal(&id, &PRINCIPAL, &100_000);
    assert_eq!(repeat, Err(Ok(Error::StaleBalance)));
    w.reg.reduce_principal(&id, &400_000, &100_000);
    assert_eq!(w.reg.get_loan(&id).unwrap().principal_outstanding, 300_000);

    w.reg.mark_defaulted(&id, &NOW);
    w.reg.reduce_principal(&id, &300_000, &300_000);
    w.reg.reopen(&id, &80_000);
    w.reg.settle(&id, &80_000, &30_000);
    let repeat = w.reg.try_settle(&id, &80_000, &30_000);
    assert_eq!(repeat, Err(Ok(Error::StaleBalance)));
    assert_eq!(w.reg.get_loan(&id).unwrap().unsettled, 50_000);
}

#[test]
fn bad_terms_and_amounts_are_refused() {
    let w = World::new();
    let member = w.member(1);
    let good = || terms(Product::DepositBacked);
    for (bad, error) in [
        (Terms { principal: 0, ..good() }, Error::InvalidAmount),
        (Terms { principal: -1, ..good() }, Error::InvalidAmount),
        (Terms { rate_bps: 0, ..good() }, Error::InvalidRate),
        (Terms { rate_bps: 2_001, ..good() }, Error::InvalidRate),
        (Terms { term_months: 2, ..good() }, Error::InvalidTerm),
        (Terms { term_months: 13, ..good() }, Error::InvalidTerm),
    ] {
        assert_eq!(
            w.reg.try_reserve(&w.id(1), &member, &bad, &Collateral::None),
            Err(Ok(error))
        );
    }

    // Collateral has to match the product.
    let wallet = w.wallet();
    assert_eq!(
        w.try_reserve(1, &member, Product::XlmCollateral, Collateral::None),
        Err(Error::InvalidCollateral)
    );
    assert_eq!(
        w.try_reserve(1, &member, Product::DepositBacked, w.from(&wallet)),
        Err(Error::InvalidCollateral)
    );

    w.try_borrow(1, &member).unwrap();
    w.reg.activate(&w.id(1), &NOW);
    for (amount, error) in [
        (0, Error::InvalidAmount),
        (-1, Error::InvalidAmount),
        (PRINCIPAL + 1, Error::ExceedsBalance),
    ] {
        assert_eq!(
            w.reg.try_reduce_principal(&w.id(1), &PRINCIPAL, &amount),
            Err(Ok(error))
        );
    }
}

#[test]
fn each_step_needs_the_step_before_it() {
    let w = World::new();
    let id = w.id(1);
    assert_eq!(w.reg.try_activate(&id, &NOW), Err(Ok(Error::LoanNotFound)));

    // What each status allows; every other step is refused.
    type Step<'a> = (&'a str, &'a dyn Fn() -> Result<(), Error>);
    let steps: [Step; 8] = [
        ("activate", &|| step(w.reg.try_activate(&id, &NOW))),
        ("cancel", &|| step(w.reg.try_cancel(&id))),
        ("decline", &|| step(w.reg.try_decline(&id))),
        ("reduce", &|| step(w.reg.try_reduce_principal(&id, &0, &1))),
        ("default", &|| step(w.reg.try_mark_defaulted(&id, &NOW))),
        ("reopen", &|| step(w.reg.try_reopen(&id, &0))),
        ("settle", &|| step(w.reg.try_settle(&id, &0, &1))),
        ("reconcile", &|| step(w.reg.try_reconcile(&id, &NOW))),
    ];
    let wrong_moment = [
        Error::NotPending,
        Error::NotActive,
        Error::NotDefaulted,
        Error::NotReconciling,
    ];
    let refused_except = |allowed: &[&str]| {
        let before = w.reg.get_loan(&id);
        for (name, run) in &steps {
            if !allowed.contains(name) {
                let refused = run().expect_err(name);
                assert!(wrong_moment.contains(&refused), "{name}: {refused:?}");
            }
        }
        assert_eq!(w.reg.get_loan(&id), before);
    };

    w.try_borrow(1, &w.member(1)).unwrap();
    refused_except(&["activate", "cancel", "decline"]);
    assert_eq!(w.reg.try_close(&id, &NOW), Err(Ok(Error::NotActive)));
    w.reg.activate(&id, &NOW);
    refused_except(&["reduce", "default"]);
    w.reg.mark_defaulted(&id, &NOW);
    refused_except(&["reduce", "reopen"]);
    assert_eq!(w.reg.try_close(&id, &NOW), Err(Ok(Error::NotActive)));
    w.reg.reduce_principal(&id, &PRINCIPAL, &PRINCIPAL);
    w.reg.reopen(&id, &1);
    refused_except(&["settle", "reconcile"]);
    w.reg.settle(&id, &1, &1);
    w.reg.reconcile(&id, &NOW);
    refused_except(&[]);
    assert_eq!(w.reg.try_close(&id, &NOW), Err(Ok(Error::NotActive)));
}

type Refused = Result<Error, soroban_sdk::InvokeError>;

/// A step's outcome without the client's extra layers.
fn step<T: std::fmt::Debug>(result: Result<Result<(), T>, Refused>) -> Result<(), Error> {
    match result {
        Ok(done) => {
            done.unwrap();
            Ok(())
        }
        Err(refused) => Err(refused.unwrap()),
    }
}

#[test]
fn every_write_needs_the_admins_signature() {
    let w = World::deployed();
    let (first, second) = (w.member(1), w.member(2));
    let (one, two, three) = (w.id(1), w.id(2), w.id(3));
    let (plain, none) = (terms(Product::DepositBacked), Collateral::None);
    let old = w.old_loan(5);

    // Each write is tried unsigned first, when it would otherwise succeed.
    let writes: [(&str, &dyn Fn() -> bool); 13] = [
        ("import_loan", &|| w.reg.try_import_loan(&w.id(9), &old).is_ok()),
        ("open", &|| w.reg.try_open(&1).is_ok()),
        ("reserve", &|| w.reg.try_reserve(&one, &first, &plain, &none).is_ok()),
        ("cancel", &|| w.reg.try_cancel(&one).is_ok()),
        ("reserve", &|| w.reg.try_reserve(&two, &first, &plain, &none).is_ok()),
        ("decline", &|| w.reg.try_decline(&two).is_ok()),
        ("reserve", &|| w.reg.try_reserve(&three, &second, &plain, &none).is_ok()),
        ("activate", &|| w.reg.try_activate(&three, &NOW).is_ok()),
        ("mark_defaulted", &|| w.reg.try_mark_defaulted(&three, &NOW).is_ok()),
        ("reduce_principal", &|| {
            w.reg.try_reduce_principal(&three, &PRINCIPAL, &PRINCIPAL).is_ok()
        }),
        ("reopen", &|| w.reg.try_reopen(&three, &5).is_ok()),
        ("settle", &|| w.reg.try_settle(&three, &5, &5).is_ok()),
        ("reconcile", &|| w.reg.try_reconcile(&three, &NOW).is_ok()),
    ];
    for (name, write) in writes {
        w.env.set_auths(&[]);
        assert!(!write(), "{name} went through unsigned");
        w.env.mock_all_auths();
        assert!(write(), "{name} was refused with a signature");
        let signers: std::vec::Vec<Address> =
            w.env.auths().into_iter().map(|(signer, _)| signer).collect();
        assert_eq!(signers.as_slice(), std::slice::from_ref(&w.admin), "{name}");
    }

    let last = w.id(4);
    w.reg.reserve(&last, &first, &plain, &none);
    w.reg.activate(&last, &NOW);
    w.reg.reduce_principal(&last, &PRINCIPAL, &PRINCIPAL);
    w.env.set_auths(&[]);
    assert!(w.reg.try_close(&last, &NOW).is_err());
    w.env.mock_all_auths();
    w.reg.close(&last, &NOW);
}
