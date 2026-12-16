# Soroban contracts

The [vault](collateral_vault/) and the [credit identity](credit_identity_registry/),
[deposit](deposit_registry/), [loan](loan_registry/) and [payment](payment_registry/)
registries are independent Rust crates. Each has a committed `Cargo.lock`.

## Build and test

Use stable Rust with rustup. [Soroban SDK 30](https://github.com/stellar/rs-soroban-sdk/blob/v30.0.0/soroban-sdk/build.rs)
requires Stellar CLI 30 or newer to finish the contract specification. The
installer verifies the SHA-256 checksum of [CLI 30.1.0](https://github.com/stellar/stellar-cli/releases/tag/v30.1.0)
and extracts it under `lr_contracts/target` on macOS or Linux. Your system
installation stays unchanged.

From the repository root, set `contract` to the directory name you want to test.

```sh
cd lr_contracts
rustup target add wasm32v1-none
bash install-stellar-cli.sh
export PATH="$PWD/target/stellar-cli/bin:$PATH"

contract=collateral_vault
cd "$contract"
cargo test --locked
stellar contract build --locked
LR_CONTRACT_WASM="target/wasm32v1-none/release/$contract.wasm" cargo test --locked
```

The first test run exercises native Rust. The second loads the release WASM
into the local Soroban host. Both run without a funded account. CI repeats
these checks for all five crates.

## SDK 30 upgrade notes

- SDK 30.0.0 describes contract errors by type in the generated interface.
  It also omits internal types such as `DataKey` and the vault's oracle
  `PriceData`. Check any external clients that generate bindings from WASM
  and import these types. The contract error codes are unchanged.
- The credit registry tests use `ed25519-dalek` 3 and `sha2` 0.11. The SDK
  also pulls in older compatible versions for its own dependencies.
- The [SDK migration guide](https://docs.rs/soroban-sdk/30.0.0/soroban_sdk/_migrating/index.html)
  describes two serialization changes. Extra keys in struct inputs are
  ignored, and empty optional fields in events are omitted by default.
  The deposit registry explicitly keeps `backing_loan` in `BadgeChanged`
  when a loan is cleared. A regression test checks the published event.
- A `vault-v*` tag runs the [vault release workflow](../.github/workflows/release.yml).
  It builds with repository and domain metadata, tests the release file,
  attests it, publishes it to GitHub and requests StellarExpert source
  matching. Matching depends on explorer validation. Use the published
  artifact to preserve its hash. This workflow does not deploy to a network.
