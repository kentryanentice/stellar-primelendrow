#!/usr/bin/env bash
# Private checkout only. Use an empty database on a private Unix socket.
set -euo pipefail
cd "$(dirname "$0")/.."
test -f src/migrations/055_row_level_security.sql
test -f src/migrations/058_credit_identity.sql
test -f ../lr_frontend/src/functions/KYC/KYCFunctions.tsx
for executable in initdb pg_ctl createdb psql; do
  command -v "$executable" >/dev/null || { echo "Missing PostgreSQL tool $executable" >&2; exit 1; }
done
scratch=$(mktemp -d /tmp/plr-check.XXXXXXXX)
cleanup() {
  if [[ -f "$scratch/pg/postmaster.pid" ]]; then
    pg_ctl -D "$scratch/pg" -m fast -w stop || return 1
  fi
  if [[ "$scratch" == /tmp/plr-check.* ]]; then
    rm -rf -- "$scratch"
  fi
}
trap cleanup EXIT
unset PGSERVICE PGHOSTADDR PGOPTIONS
export PGHOST="$scratch" PGPORT=54819 PGUSER=plr_test PGDATABASE=plr_integration
export SQLX_OFFLINE=true PAYPAL_ENV=sandbox
unset CREDIT_IDENTITY_CONTRACT_ID CREDIT_IDENTITY_SIGNER_SECRET
export DATABASE_URL="postgresql://$PGUSER@localhost:$PGPORT/$PGDATABASE?host=$PGHOST"
export PLR_TEST_DATABASE_URL="$DATABASE_URL"
# Disposable keys keep the regression suite independent of application secrets.
export KYC_HASH_SECRET=plr-integration-tests-only-disposable-secret
export KYC_ENC_KEY=0101010101010101010101010101010101010101010101010101010101010101
initdb -D "$scratch/pg" -A trust -U "$PGUSER" >/dev/null
pg_ctl -D "$scratch/pg" -o "-k $scratch -h '' -p $PGPORT -c shared_preload_libraries=pg_stat_statements" -l "$scratch/server.log" -w start
createdb "$PGDATABASE"
for migration in src/migrations/[0-9][0-9][0-9]_*.sql; do
  psql -X -v ON_ERROR_STOP=1 -q -f "$migration"
done
psql -X -v ON_ERROR_STOP=1 -q -c 'CREATE EXTENSION pg_stat_statements'
node --test scripts/identity_registry.test.mjs
cargo test --locked --bin lr_engine regression -- --include-ignored --test-threads=1 --show-output
# Model-backed API checks need their own process since KYC initializes once.
if [[ -n "${KYC_MODEL_DIR:-}" || -d target/kyc-models ]]; then
  (
    unset KYC_ATTESTATION_PUBLIC_KEY KYC_EPHILID_PUBLIC_KEY
    export KYC_MODEL_DIR="${KYC_MODEL_DIR:-$PWD/target/kyc-models}"
    export STELLAR_NETWORK=testnet KYC_FACE_THRESHOLD=0.50 KYC_VERIFICATION_TTL_SECONDS=86400
    export CREDIT_IDENTITY_CONTRACT_ID=CAPR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR77LP
    export KYC_VERIFIER_URL=https://verifier.invalid KYC_VERIFIER_TOKEN=disposable-test-only-never-sent-to-a-verifier
    cargo test --locked --bin lr_engine reject_spoofed_browser_inputs -- --ignored --show-output
  )
else
  echo "Skipping KYC browser-input simulation. Set KYC_MODEL_DIR to the installed model directory."
fi
cargo test --locked --bin lr_engine bulk_release_preserves -- --ignored
cd ../lr_frontend
npm run lint
npm run test:liveness
npm run build -- --outDir "$scratch/ui"
