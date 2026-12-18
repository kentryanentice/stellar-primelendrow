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
unset CREDIT_IDENTITY_CONTRACT_ID CREDIT_IDENTITY_SIGNER_SECRET KYC_TESTNET_ENROLLMENT
unset CREDIT_IDENTITY_JOB K_SERVICE CLOUD_RUN_JOB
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
if [[ -n "${KYC_MODEL_DIR:-}" || -d target/kyc-models ]]; then
  createdb -T "$PGDATABASE" plr_testnet
fi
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

    unset KYC_VERIFIER_URL KYC_VERIFIER_TOKEN STRIPE_SECRET_KEY
    export KYC_TESTNET_ENROLLMENT=true KYC_VERIFICATION_TTL_SECONDS=5
    export PGDATABASE=plr_testnet
    export DATABASE_URL="postgresql://$PGUSER@localhost:$PGPORT/$PGDATABASE?host=$PGHOST"
    export PLR_TEST_DATABASE_URL="$DATABASE_URL"
    # The opt-in must preserve existing test accounts and wallet history.
    psql -X -v ON_ERROR_STOP=1 -q <<'SQL'
WITH existing AS (
  INSERT INTO public.users(id,username,email,role,password_hash)
  VALUES(gen_random_uuid(),'existingtest','existing@example.invalid','Pending','fake') RETURNING id
)
INSERT INTO public.wallets(user_id,address,status)
SELECT id, 'G'||repeat('A',55), 'active' FROM existing;
SQL
    configure_testnet_registry() {
      PGOPTIONS="-c primelendrow.testnet_registry=$1" psql -X -v ON_ERROR_STOP=1 -q -f src/migrations/058_credit_identity.sql
    }
    configure_testnet_registry "$CREDIT_IDENTITY_CONTRACT_ID"
    configure_testnet_registry "$CREDIT_IDENTITY_CONTRACT_ID"
    if configure_testnet_registry "C${CREDIT_IDENTITY_CONTRACT_ID:1:54}A" 2>/dev/null; then
      echo 'Testnet registry change should have failed' >&2
      exit 1
    fi
    test "$(psql -XAt -c "SELECT count(*) FROM users u JOIN wallets w ON u.id=w.user_id
      WHERE u.username='existingtest' AND u.role='Pending' AND w.status='active'")" = 1
    echo 'Testnet opt-in preserved existing account and wallet, refused registry change'
    cargo test --locked --bin lr_engine reject_spoofed_browser_inputs -- --ignored --show-output
    psql -X -qAt -f scripts/kyc_testnet_report.sql | node scripts/check_kyc_report.mjs
  )
else
  echo "Skipping KYC browser-input simulation. Set KYC_MODEL_DIR to the installed model directory."
fi
cargo test --locked --bin lr_engine bulk_release_preserves -- --ignored
cd ../lr_frontend
npm run lint
npm run test:liveness
npm run build -- --outDir "$scratch/ui"
