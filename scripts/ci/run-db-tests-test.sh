#!/usr/bin/env bash
# Tests for run-db-tests.sh with a stub cargo. Run: scripts/ci/run-db-tests-test.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
FAILED=0
D="$(mktemp -d "${TMPDIR:-/tmp}/run-db-tests.XXXXXX")"
trap 'rm -rf "$D"' EXIT
fail() { echo "FAIL: $*"; FAILED=1; }

# One cargo run for the whole workspace. $1: what the stub cargo prints; $2: its exit
# code. Test binaries are named after their target with '-' as '_' and a hash suffix.
stub() {
  printf '%b' "$1" > "$D/out"
  cat > "$D/cargo" <<STUB
#!/bin/bash
echo "\$*" >> "$D/calls"
cat "$D/out"
exit $2
STUB
  chmod +x "$D/cargo"; : > "$D/calls"
}
run() { CODE=0; OUT="$(PATH="$D:$PATH" DB_TEST_CRATES="${1:-a b-c}" "$HERE/run-db-tests.sh" 2>&1)" || CODE=$?; }

# The binaries of crates "a" and "b-c", as cargo prints them (absolute paths on CI).
bin() { printf '     Running unittests src/%s.rs (/w/target/debug/deps/%s-0123456789abcdef)\n' "$2" "$1"; }
A="$(bin a lib)\nrunning 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored\n"
A2="$(bin a main)\nrunning 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored\n"
BC="$(bin b_c main)\nrunning 2 tests\ntest result: ok. 2 passed; 0 failed; 0 ignored\n"
DOC="   Doc-tests a\nrunning 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored\n"

t_one_cargo_run_reuses_the_workspace_test_binaries() {
  stub "$A$BC" 0; run
  [ "$CODE" = 0 ] || fail "exit $CODE: $OUT"
  [ "$(wc -l < "$D/calls" | tr -d ' ')" = 1 ] || fail "cargo ran $(wc -l < "$D/calls") times"
  [ "$(cat "$D/calls")" = "test --workspace --lib --bins --no-fail-fast -- --ignored" ] \
    || fail "wrong call: $(cat "$D/calls")"
}
t_each_crate_is_counted_from_its_own_binaries() {
  stub "$A$A2$BC$DOC" 0; run
  [ "$CODE" = 0 ] || fail "exit $CODE: $OUT"
  case "$OUT" in *"a: 4 database tests passed"*) ;; *) fail "no count for a: $OUT";; esac
  case "$OUT" in *"b-c: 2 database tests passed"*) ;; *) fail "no count for b-c: $OUT";; esac
}
t_a_listed_crate_that_ran_none_is_red() {
  stub "$A$(bin b_c main)\nrunning 0 tests\ntest result: ok. 0 passed; 0 failed\n" 0; run
  [ "$CODE" = 1 ] || fail "exit $CODE"
  case "$OUT" in *"b-c ran no database tests"*) ;; *) fail "$OUT";; esac
}
t_another_crates_tests_do_not_count_for_a_listed_one() {
  # "ab" and "a_worker" are other targets; only binaries named exactly "a" count.
  stub "$(bin ab lib)\ntest result: ok. 5 passed; 0 failed\n$(bin a_worker main)\ntest result: ok. 5 passed; 0 failed\n$BC" 0; run
  [ "$CODE" = 1 ] || fail "exit $CODE: $OUT"
  case "$OUT" in *"a ran no database tests"*) ;; *) fail "$OUT";; esac
}
t_no_output_at_all_is_red() { stub '' 0; run; [ "$CODE" = 1 ] || fail "exit $CODE"; }
t_a_failing_or_uncompilable_run_is_red_with_its_code() {
  stub "$(bin a lib)\ntest result: FAILED. 1 passed; 1 failed\n$BC" 101; run
  [ "$CODE" = 101 ] || fail "exit $CODE"
}
t_an_empty_list_is_red() {
  stub "$A" 0; run " "
  [ "$CODE" = 1 ] || fail "exit $CODE"
  case "$OUT" in *"no crates listed"*) ;; *) fail "$OUT";; esac
  [ ! -s "$D/calls" ] || fail "cargo ran with no crates listed"
}

for t in $(declare -F | awk '{print $3}' | grep '^t_'); do
  before=$FAILED; FAILED=0
  "$t" || fail "$t stopped early"
  if [ "$FAILED" = 0 ]; then echo "ok   $t"; else echo "FAIL $t"; fi
  [ "$before" = 1 ] && FAILED=1
done
[ "$FAILED" = 0 ] && echo "all run-db-tests tests passed" || { echo "run-db-tests tests FAILED"; exit 1; }
