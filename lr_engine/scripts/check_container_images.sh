#!/usr/bin/env bash
# Verify local Linux images against a disposable database. No host env files,
# published ports, live wallet keys, external RPC or production connections.
set -euo pipefail
cd "$(dirname "$0")/.."
api=${1:-primelendrow/api:kyc-check}
worker=${2:-primelendrow/identity-worker:kyc-check}
platform=${PLR_TEST_PLATFORM:-linux/amd64}
registry=CAPR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR6HY7D4PR77LP
test -f src/migrations/058_credit_identity.sql

for image in "$api" "$worker"; do
  test "$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$image")" = "$platform"
  docker run --platform "$platform" --rm --read-only --network none "$image" sh -ec '
    test "$(id -u)" != 0
    test -r certs/prod-ca-2021.crt
    test -z "${CREDIT_IDENTITY_SIGNER_SECRET:-}${LOAN_REGISTRY_SIGNER_SECRET:-}"
    for private in .env env.yaml worker/env.yaml evidence src scripts/identity_registry.fixture.mjs \
      scripts/loan_registry.fixture.mjs scripts/loan_registry.test.mjs; do
      test ! -e "$private"
    done'
done
test "$(docker image inspect --format '{{json .Config.Cmd}}' "$api")" = '["./lr_engine"]'
test "$(docker image inspect --format '{{json .Config.Cmd}}' "$worker")" = '["./lr_engine","identity-worker"]'

for secret in CREDIT_IDENTITY_SIGNER_SECRET LOAN_REGISTRY_SIGNER_SECRET; do
  if output=$(docker run --platform "$platform" --rm --read-only --network none \
    -e "$secret=misconfigured" "$api" 2>&1); then
    echo "API accepted the worker-only $secret" >&2
    exit 1
  fi
  if ! grep -q "$secret only to identity-worker" <<<"$output"; then
    echo "API did not reject $secret before database setup" >&2
    exit 1
  fi
done

# Share only this container's loopback interface. No connection is possible
# from the application containers to the host or the public network.
database=$(docker run --rm --detach --network none --tmpfs /var/lib/postgresql/data \
  -e POSTGRES_HOST_AUTH_METHOD=trust postgres:17-alpine)
cleanup() { docker stop --time 5 "$database" >/dev/null; }
trap cleanup EXIT
for i in {1..45}; do
  if docker exec "$database" pg_isready -q -h 127.0.0.1 -U postgres; then break; fi
  sleep 1
done
for file in src/migrations/[0-9][0-9][0-9]_*.sql; do
  docker exec -i -e PGOPTIONS="-c primelendrow.testnet_registry=$registry" "$database" \
    psql -U postgres -X -q -v ON_ERROR_STOP=1 < "$file"
done
common=(--platform "$platform" --rm --read-only --network "container:$database"
  -e DATABASE_URL=postgresql://postgres@127.0.0.1/postgres
  -e KYC_HASH_SECRET=disposable-identity-container-checks-only
  -e STELLAR_NETWORK=testnet -e KYC_TESTNET_ENROLLMENT=true
  -e CREDIT_IDENTITY_CONTRACT_ID="$registry")

docker run "${common[@]}" -e K_SERVICE=plrengine \
  -e CREDIT_IDENTITY_JOB=projects/primelendrow/locations/asia-southeast1/jobs/plr-identity \
  -e KYC_FACE_THRESHOLD=0.50 -e KYC_VERIFICATION_TTL_SECONDS=600 \
  -e KYC_ENC_KEY=0101010101010101010101010101010101010101010101010101010101010101 \
  "$api" sh -ec '
    test ! -e node_modules
    if command -v node >/dev/null; then exit 1; fi
    test ! -e scripts/identity_registry.mjs
    test ! -e scripts/loan_registry.mjs
    test "$(find "$KYC_MODEL_DIR" -type f | wc -l)" = 7
    test ! -w "$KYC_MODEL_DIR"
    exec ./lr_engine kyc-check'

docker run "${common[@]}" -e CLOUD_RUN_JOB=plr-identity "$worker" sh -ec '
  test ! -e target/kyc-models
  test ! -e scripts/identity_registry.test.mjs
  node --input-type=module -e "await import(\"./scripts/identity_registry.mjs\"); await import(\"./scripts/loan_registry.mjs\")"
  test "$(node -p "process.versions.node.split(\".\")[0]")" = 26
  CREDIT_IDENTITY_SIGNER_SECRET=$(node -p "require(\"@stellar/stellar-sdk\").Keypair.random().secret()")
  export CREDIT_IDENTITY_SIGNER_SECRET
  timeout 15 ./lr_engine identity-worker
  if timeout 4 ./lr_engine identity-worker --listen; then exit 1; else test "$?" = 1; fi'
echo "Container checks passed with a disposable database and isolated signer."
