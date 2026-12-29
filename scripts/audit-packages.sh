#!/usr/bin/env bash
# Cargo may resolve different dependencies when it assembles registry packages.
set -euo pipefail
shopt -s nullglob
packages="${CARGO_TARGET_DIR:-target}/package"
work=$(mktemp -d)
trap 'rm -f -- "$work/Cargo.lock" && rmdir -- "$work"' EXIT
mode=publish
if [[ ${1:-} == --packaged ]]; then mode=package; shift; fi
[[ $# -gt 0 ]]
while [[ $# -gt 0 ]]; do
  [[ $1 == -p && -n ${2:-} ]]
  # Cargo uses tmp-crate for independent crates, tmp-registry for dependent sets.
  # An ambiguous result must never choose a stale archive.
  if [[ $mode == package ]]; then
    archives=("$packages/$2"-[0-9]*.crate)
  else
    archives=("$packages"/{tmp-crate,tmp-registry}/"$2"-[0-9]*.crate)
  fi
  # A paired publish may stage the same archive twice. Never select between
  # different versions or different bytes.
  if [[ ${#archives[@]} -eq 2 && ${archives[0]##*/} == "${archives[1]##*/}" ]] &&
      cmp -s "${archives[0]}" "${archives[1]}"; then
    archives=("${archives[0]}")
  fi
  if [[ ${#archives[@]} -ne 1 ]]; then
    echo "Expected exactly one package for $2 under $packages" >&2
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
