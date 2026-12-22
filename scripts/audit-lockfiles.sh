#!/usr/bin/env bash
# Audit every tracked workspace against the same RustSec database snapshot.
set -euo pipefail

report=${1:-}
run_audit() {
  local lock=$1
  shift
  echo "Auditing $lock"
  if [[ $report == --report ]]; then
    mkdir -p audit-reports
    cargo audit --deny warnings --file "$lock" "$@" --json > "audit-reports/${lock//\//-}.json"
  else
    cargo audit --deny warnings --file "$lock" "$@"
  fi
}

run_audit Cargo.lock
git ls-files -z -- '*/Cargo.lock' | while IFS= read -r -d '' lock; do
  run_audit "$lock" --no-fetch
done
