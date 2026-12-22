#!/usr/bin/env bash
# Private checkout only. Use an empty database on a private Unix socket.
set -euo pipefail
cd "$(dirname "$0")/.."
test -f src/migrations/055_row_level_security.sql
test -f src/migrations/058_credit_identity.sql
test -f src/migrations/059_wallet_identity_links.sql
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
# The lending regression writes the synthetic member the browser checks replay.
export PLR_TEST_SNAPSHOT="${PLR_TEST_SNAPSHOT:-$scratch/member.json}"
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
# W5-04: apply 059 twice to a copy holding legacy, active, disconnected and
# registering links and an unresolved XLM position. No existing row may
# change, and nothing may be published or linked to an unconfirmed member.
createdb plr_migration
for migration in src/migrations/[0-9][0-9][0-9]_*.sql; do
  [[ "$(basename "$migration")" < 059 ]] || continue
  PGDATABASE=plr_migration psql -X -v ON_ERROR_STOP=1 -q -f "$migration"
done
PGDATABASE=plr_migration psql -X -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO public.users(id,username,email,role,password_hash) VALUES
  ('5a9e0000-0000-4000-8000-000000000001','w504legacy','w504legacy@example.invalid','User','fake'),
  ('5a9e0000-0000-4000-8000-000000000002','w504borrower','w504borrower@example.invalid','User','fake'),
  ('5a9e0000-0000-4000-8000-000000000003','w504pending','w504pending@example.invalid','Pending','fake');
INSERT INTO public.wallets(user_id,address,source,status,disconnected_at) VALUES
  ('5a9e0000-0000-4000-8000-000000000001','G'||repeat('B',55),'kyc_verified','active',NULL),
  ('5a9e0000-0000-4000-8000-000000000001','G'||repeat('C',55),'user_added','active',NULL),
  ('5a9e0000-0000-4000-8000-000000000002','G'||repeat('D',55),'kyc_verified','disconnected',1700000000),
  ('5a9e0000-0000-4000-8000-000000000003','G'||repeat('E',55),'kyc_verified','registering',NULL);
WITH loan AS (
  INSERT INTO public.loans(borrower_id,product,principal,rate_bps,term_months,policy_version,
      status,principal_outstanding)
  SELECT '5a9e0000-0000-4000-8000-000000000002','xlm_collateral',60000,200,3,id,'active',60000
    FROM public.policy_versions WHERE active RETURNING id
)
INSERT INTO public.xlm_collateral(loan_id,user_id,wallet_address,required_stroops,locked_stroops,
    status,principal_centavos)
SELECT id,'5a9e0000-0000-4000-8000-000000000002','G'||repeat('D',55),1000000000,1000000000,'locked',60000
  FROM loan;
SQL
w504_snapshot="SELECT count(*)||' rows '||md5(string_agg(x,'|' ORDER BY x)) FROM (
  SELECT 'w:'||concat_ws(',',id,user_id,address,label,source,status,connected_at,disconnected_at,created_at,updated_at) x FROM public.wallets
  UNION ALL SELECT 'l:'||l::text FROM public.loans l
  UNION ALL SELECT 'c:'||c::text FROM public.xlm_collateral c
  UNION ALL SELECT 'u:'||u.id||','||u.role FROM public.users u) t"
w504_before=$(PGDATABASE=plr_migration psql -XAt -c "$w504_snapshot")
PGDATABASE=plr_migration psql -X -v ON_ERROR_STOP=1 -q -f src/migrations/059_wallet_identity_links.sql
PGDATABASE=plr_migration psql -X -v ON_ERROR_STOP=1 -q -f src/migrations/059_wallet_identity_links.sql
w504_after=$(PGDATABASE=plr_migration psql -XAt -c "$w504_snapshot")
w504_exposed=$(PGDATABASE=plr_migration psql -XAt -c "SELECT (SELECT count(*) FROM public.wallets
  WHERE public_since IS NOT NULL)||'/'||(SELECT count(*) FROM public.wallet_identity_links)")
test "$w504_before" = "$w504_after"
test "$w504_exposed" = 0/0
echo "wallet-check | W5-04 | 059 applied twice to legacy, active, disconnected and registering links with an unresolved position | ${w504_after%% *} rows unchanged | public/linked $w504_exposed"
if [[ -n "${KYC_MODEL_DIR:-}" || -d target/kyc-models ]]; then
  createdb -T "$PGDATABASE" plr_testnet
fi
node --test scripts/identity_registry.test.mjs
cargo test --locked --bin lr_engine regression -- --include-ignored --test-threads=1 --show-output
# The wallet report, on the members those checks leave behind: everyone's
# counts, then the member whose open loan is backed by a wallet they removed,
# before and after linking it again.
wallet_report() { psql -X -qAt "$@" -f scripts/wallet_link_report.sql; }
wallet_report > "$scratch/links.json"
member=$(psql -X -qAt -v ON_ERROR_STOP=1 -c "SELECT DISTINCT encode(i.member_hash,'hex') FROM public.credit_identities i
  JOIN public.xlm_collateral x ON x.user_id=i.user_id JOIN public.loan_payments p ON p.loan_id=x.loan_id")
wallet_report -v member="$member" > "$scratch/removed.json"
psql -X -v ON_ERROR_STOP=1 -q -c "UPDATE public.wallets SET status='active', disconnected_at=NULL WHERE status='disconnected'
  AND user_id=(SELECT user_id FROM public.credit_identities WHERE encode(member_hash,'hex')='$member')"
wallet_report -v member="$member" > "$scratch/linked.json"
node scripts/check_wallet_report.mjs "$scratch/links.json" "$scratch/removed.json" "$scratch/linked.json"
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
# Browser checks run against a separate test build that intercepts the API.
if node -e "require.resolve('playwright')" 2>/dev/null; then
  VITE_STELLAR_NETWORK=testnet VITE_API_URL=/__audit VITE_PAYLOAD_PUBLIC_KEY='' VITE_PAYLOAD_TUNNEL=false \
    npm run build -- --outDir "$scratch/audit-ui"
  node tests/lendingFlows.cjs "$scratch/audit-ui" "$PLR_TEST_SNAPSHOT"
  node tests/creditIdentity.cjs "$scratch/audit-ui"
  node tests/walletLinks.cjs "$scratch/audit-ui"
else
  echo "Skipping browser checks. Make Playwright and Chromium available to Node."
fi
