#!/usr/bin/env bash
#
# Copies the open loans and unsettled defaults into the loan registry contract,
# and saves what each step prints. LOAN_REGISTRY.md says when to run what.
#
# Usage, from lr_engine/:
#
#   ./scripts/loan_import.sh            # what would be copied, and what can't be
#   ./scripts/loan_import.sh queue 3    # queue them, if there are still 3
#   ./scripts/loan_import.sh compare    # each loan before and after
#
# The first and the last only read. `queue` writes to the queue and to nothing
# else, and the private signer does the rest. All of them use the database in
# .env. `queue` and `compare` need LOAN_REGISTRY_CONTRACT_ID as well.
#
# Exits 0 when all is well, 1 if something has to be looked at first, 2 if it
# isn't finished or couldn't be done.

set -uo pipefail
cd "$(dirname "$0")/.."

OUT="evidence/loan-import-${1:-preview}-$(date +%Y%m%d-%H%M%S).txt"
mkdir -p evidence

# SQLX_OFFLINE: the queries compile against the offline cache. The command
# itself uses the database named in .env.
{
    echo "Taken:     $(date -u '+%Y-%m-%d %H:%M:%S') UTC"
    echo "Commit:    $(git rev-parse --short HEAD 2>/dev/null || echo 'not a git checkout')"
    echo
    SQLX_OFFLINE=true cargo run --quiet --locked --bin lr_engine -- loan-import "$@"
} 2>&1 | tee "$OUT"
status=${PIPESTATUS[0]}

echo
echo "Saved to $OUT"
exit "$status"
