#!/usr/bin/env bash
# Cargo may resolve different dependencies when it assembles registry packages.
set -euo pipefail
shopt -s nullglob
registry="${CARGO_TARGET_DIR:-target}/package/tmp-registry"
work=$(mktemp -d)
trap 'rm -f -- "$work/Cargo.lock" && rmdir -- "$work"' EXIT
[[ $# -gt 0 ]]
while [[ $# -gt 0 ]]; do
  [[ $1 == -p && -n ${2:-} ]]
  archives=("$registry/$2"-[0-9]*.crate)
  if [[ ${#archives[@]} -ne 1 ]]; then
    echo "Expected exactly one package for $2 in $registry" >&2
    exit 1
  fi
  archive=${archives[0]}
  package=$(basename "$archive" .crate)
  echo "Auditing $package"
  tar -xzOf - "$package/Cargo.lock" < "$archive" > "$work/Cargo.lock"
  # The registry cannot report yank status for workspace versions that
  # have not been published yet. Keep all advisory and yank checks enabled.
  cargo audit --no-fetch --deny warnings --file "$work/Cargo.lock"
  shift 2
done
