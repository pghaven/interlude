#!/usr/bin/env bash
# Run the database tests (the ignored tests) of the whole workspace in one cargo run.
# Meant to be run by with-test-postgres.sh. The run uses the same flags as the
# "cargo test" step before it (--workspace, the dev profile), so it reuses that step's
# test binaries instead of compiling each crate again with its own features (#285).
# --lib --bins: database tests live in src/ (db_tests modules), and doc tests would
# be compiled again for nothing. --no-fail-fast: every crate reports, even after one
# fails.
#
# Each crate in DB_TEST_CRATES must have run at least one database test, counted from
# its own test binaries (named after the target, '-' as '_'), so a dropped module or
# a renamed mark cannot turn this green by running nothing.
set -euo pipefail

CRATES="${DB_TEST_CRATES:-interlude}"
if [ -z "${CRATES// /}" ]; then
  echo "run-db-tests: no crates listed" >&2
  exit 1
fi

out="$(mktemp "${TMPDIR:-/tmp}/db-tests.XXXXXX")"
trap 'rm -f "$out"' EXIT
code=0
cargo test --workspace --lib --bins --no-fail-fast -- --ignored 2>&1 | tee "$out" || code=$?

# "target count" per test binary: the binary is the last path component of each
# "Running" line, without its hash; doc tests are not counted.
counts="$(awk '
  /^ *Running / {
    bin = $NF; sub(/\)$/, "", bin); sub(/.*\//, "", bin); sub(/-[0-9a-f]+$/, "", bin)
    next
  }
  /^ *Doc-tests / { bin = ""; next }
  /^test result:/ { if (bin != "") n[bin] += $4 }
  END { for (b in n) print b, n[b] }
' "$out")"

missing=0
for crate in $CRATES; do
  target="${crate//-/_}"
  passed="$(printf '%s\n' "$counts" | awk -v t="$target" '$1 == t { print $2 }')"
  passed="${passed:-0}"
  if [ "$passed" = 0 ]; then
    echo "run-db-tests: $crate ran no database tests" >&2
    missing=1
  else
    echo "$crate: $passed database tests passed"
  fi
done

[ "$code" = 0 ] || exit "$code"
[ "$missing" = 0 ] || exit 1
