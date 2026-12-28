#!/usr/bin/env bash
# Verify lookup and error propagation without consulting the advisory network.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
export CARGO_TARGET_DIR="$tmp/target"
export PATH="$tmp:$PATH"
mkdir -p "$tmp/demo-0.1.0"
echo "fixture" > "$tmp/demo-0.1.0/Cargo.lock"
cat > "$tmp/cargo" <<'STUB'
#!/usr/bin/env bash
set -eu
[[ "$*" == "audit --no-fetch --deny warnings --file "* ]]
grep -qx fixture "${!#}"
exit "${AUDIT_STATUS:-0}"
STUB
chmod +x "$tmp/cargo"
audit() { bash scripts/audit-packages.sh -p demo; }
for layout in tmp-crate tmp-registry; do
  dir="$CARGO_TARGET_DIR/package/$layout"
  mkdir -p "$dir"
  tar -czf "$dir/demo-0.1.0.crate" -C "$tmp" demo-0.1.0
  audit
  if AUDIT_STATUS=1 audit; then exit 1; fi
  mv "$dir/demo-0.1.0.crate" "$tmp/saved.crate"
done
if audit; then exit 1; fi
for layout in tmp-crate tmp-registry; do
  cp "$tmp/saved.crate" "$CARGO_TARGET_DIR/package/$layout/demo-0.1.0.crate"
done
# A paired publish dry run can stage an identical archive in both directories.
audit
printf 'altered' >> "$CARGO_TARGET_DIR/package/tmp-registry/demo-0.1.0.crate"
if audit; then exit 1; fi
echo 'Both Cargo layouts, identical copies, missing and ambiguous inputs, and audit failures covered.'
