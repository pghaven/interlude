#!/usr/bin/env bash
# Tests for with-test-postgres.sh, using stub Postgres programs, so they run on
# a machine without Postgres. Run: scripts/ci/with-test-postgres-test.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
SCRIPT="$HERE/with-test-postgres.sh"
FAILED=0

# Short, so the socket path stays short too.
BASE="$(mktemp -d /tmp/wtp.XXXXXX)"
trap 'pkill -f "$BASE" 2>/dev/null || true; rm -rf "$BASE"' EXIT

fail() { echo "FAIL: $*"; FAILED=1; }
alive() { kill -0 "$1" 2>/dev/null; }

# A fresh root with stub programs: $R (root), $BIN, $LOG.
setup() {
  R="$(mktemp -d "$BASE/r.XXXXXX")" && [ -n "$R" ] || exit 1
  BIN="$R/bin"; LOG="$R/calls.log"
  mkdir -p "$BIN" "$R/root"
  : > "$LOG"
  cat > "$BIN/initdb" <<STUB
#!/bin/bash
echo "initdb \$*" >> "$LOG"
for a in "\$@"; do case "\$prev" in -D) mkdir -p "\$a";; esac; prev="\$a"; done
STUB
  cat > "$BIN/pg_ctl" <<STUB
#!/bin/bash
echo "pg_ctl \$*" >> "$LOG"
for a in "\$@"; do case "\$prev" in -D) data="\$a";; esac; prev="\$a"; done
case " \$* " in
  *" start "*)
    perl -e 'use POSIX; POSIX::setsid(); exec {"/bin/sleep"} "postgres -D \$ARGV[0]", "600"' "\$data" </dev/null >/dev/null 2>&1 &
    echo \$! > "\$data/postmaster.pid"
    echo \$! >> "$R/servers"
    ;;
  *" stop "*) kill "\$(head -1 "\$data/postmaster.pid")" ;;
esac
STUB
  printf '#!/bin/bash\n' > "$BIN/postgres"
  chmod +x "$BIN"/*
}

run() { TEST_PG_BIN="$BIN" TEST_PG_ROOT="$R/root" "$SCRIPT" "$@"; }
folders() { ls -d "$R"/root/interlude-test-pg.* 2>/dev/null || true; }

# A pid recorded in file $1, or failure. Never 0: kill 0 signals the whole process
# group, which is this harness and the CI step that runs it.
recorded_pid() {
  local p; p="$(tail -1 "$1" 2>/dev/null || true)"
  case "$p" in "" | *[!0-9]* | 0) return 1 ;; esac
  echo "$p"
}
server_pid() { recorded_pid "$R/servers"; }
# The command a test runs under the script: records its pid, then sleeps.
cmd_pid() { recorded_pid "$R/cmd"; }
# Dead only if a pid was recorded: a process that never started proves nothing.
cmd_dead() { local p; p="$(cmd_pid)" && ! alive "$p"; }
server_dead() { local p; p="$(server_pid)" && ! alive "$p"; }
stop_cmd() { local p; if p="$(cmd_pid)"; then kill "$p" 2>/dev/null || true; fi; }

# Wait up to $1 seconds of wall-clock time for a command to succeed. Only a ceiling:
# it returns as soon as the command succeeds. CI runs share their machine with other jobs,
# so a start that takes a second when idle has taken more than eight.
SLOW=30
within() {
  local end=$(( SECONDS + $1 )); shift
  while :; do
    "$@" && return 0
    [ "$SECONDS" -lt "$end" ] || return 1
    sleep 0.2
  done
}
no_folders() { [ -z "$(folders)" ]; }

t_no_recorded_pid_is_never_pid_0() {
  setup
  # kill 0 signals this whole process group, the CI step included (runs 328, 333).
  local p
  if p="$(cmd_pid)"; then fail "cmd_pid gave '$p' with nothing recorded"; fi
  if p="$(server_pid)"; then fail "server_pid gave '$p' with nothing recorded"; fi
  ! cmd_dead || fail "a command never started counts as dead"
  ! server_dead || fail "a server never started counts as dead"
  stop_cmd || fail "stop_cmd failed"
}

t_missing_programs_fail() {
  setup; rm "$BIN/initdb"
  local out code=0
  out="$(run touch "$R/ran" 2>&1)" || code=$?
  [ "$code" != 0 ] || fail "exit was 0"
  case "$out" in *"$BIN"*) ;; *) fail "message does not name the folder: $out";; esac
  [ ! -e "$R/ran" ] || fail "the command ran"
  no_folders || fail "a folder was left"
}

t_a_command_is_required() {
  setup
  local out code=0
  out="$(run 2>&1)" || code=$?
  [ "$code" = 2 ] || fail "exit was $code"
  case "$out" in usage:*) ;; *) fail "no usage message: $out";; esac
}

t_initdb_and_start_arguments() {
  setup; run true || fail "exited $?"
  local i s; i="$(grep '^initdb' "$LOG")"; s="$(grep ' start' "$LOG")"
  for a in --encoding=UTF8 --locale=en_US.UTF-8 --locale-provider=libc --username=interlude_test; do
    case "$i" in *"$a"*) ;; *) fail "initdb lacks $a: $i";; esac
  done
  for a in "listen_addresses=''" "/sock" "fsync=off" "synchronous_commit=off" "full_page_writes=off"; do
    case "$s" in *"$a"*) ;; *) fail "start lacks $a: $s";; esac
  done
}

t_environment_is_scrubbed() {
  setup
  PGHOST=prod PGOPTIONS=x DATABASE_URL=prod POSTGRES_URL=prod LISTENBRAINZ_USER_TOKEN=secret \
    ANTHROPIC_API_KEY=secret SOME_UNKNOWN_SECRET=secret CARGO_HOME=/c RUSTUP_HOME=/r \
    CARGO_TARGET_DIR=/t run env > "$R/env" || fail "exited $?"
  ! grep -E '^(PG|DATABASE_URL|POSTGRES_URL)' "$R/env" || fail "a database variable got through"
  ! grep -E 'secret|prod' "$R/env" || fail "a secret got through"
  for v in NAVIDROME_BASE_URL TRANSCRIBER_BASE_URL; do
    grep -qx "$v=http://127.0.0.1:9" "$R/env" || fail "$v is not the closed port"
  done
  # Resonance's settings stayed behind in the split (#33); Interlude reads none of them.
  ! grep -E '^(LISTENBRAINZ|KOITO|QDRANT|EMBEDDER|ANTHROPIC)_' "$R/env" \
    || fail "a Resonance variable is still passed"
  grep -qx 'CARGO_HOME=/c' "$R/env" && grep -qx 'RUSTUP_HOME=/r' "$R/env" \
    && grep -qx 'CARGO_TARGET_DIR=/t' "$R/env" || fail "cargo folders were not kept"
  local d; d="$(sed -n 's/^INTERLUDE_TEST_PG_DIR=//p' "$R/env")"
  [ -n "$d" ] || fail "INTERLUDE_TEST_PG_DIR is not set"
  for v in HOME TMPDIR PODCAST_MEDIA_DIR PODCAST_STAGING_DIR; do
    grep -q "^$v=$d/" "$R/env" || fail "$v is not inside the folder"
  done
  grep -qx 'LC_ALL=en_US.UTF-8' "$R/env" || fail "LC_ALL is not set"
}

# The workflow's dev-profile setting must reach cargo here too, or the database step
# builds every crate again with other settings instead of reusing the test step's (#285).
t_the_dev_profile_settings_are_passed_on_only_when_set() {
  setup
  CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_STRIP=false run env > "$R/env" || fail "exited $?"
  grep -qx 'CARGO_PROFILE_DEV_DEBUG=0' "$R/env" || fail "CARGO_PROFILE_DEV_DEBUG was not passed on"
  grep -qx 'CARGO_PROFILE_DEV_STRIP=false' "$R/env" || fail "CARGO_PROFILE_DEV_STRIP was not passed on"
  # Unset in a subshell: the workflow sets both for every step, this one included.
  ( unset CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_DEV_STRIP; run env > "$R/env" ) || fail "exited $?"
  ! grep -q '^CARGO_PROFILE_DEV_' "$R/env" || fail "a dev profile setting is set although it was not"
}

t_no_qdrant_binary_is_passed_on() {
  setup
  TEST_QDRANT_BIN=/opt/q/qdrant run env > "$R/env" || fail "exited $?"
  ! grep -q '^TEST_QDRANT_BIN=' "$R/env" || fail "TEST_QDRANT_BIN got through; Interlude has no Qdrant"
}

t_pg_variables_do_not_reach_initdb() {
  setup
  printf '#!/bin/bash\nenv > "%s"\nexit 1\n' "$R/initenv" > "$BIN/initdb"
  PGDATA=/real/data PGHOST=prod run true >/dev/null 2>&1 || true
  [ -s "$R/initenv" ] || fail "initdb was not run"
  ! grep '^PG' "$R/initenv" || fail "a PG variable reached initdb"
  grep -qx 'LC_ALL=en_US.UTF-8' "$R/initenv" || fail "initdb did not get LC_ALL"
}

t_exit_code_is_passed_on() {
  setup
  local code=0; run bash -c 'exit 7' || code=$?
  [ "$code" = 7 ] || fail "exit was $code"
}

t_success_and_failure_leave_nothing() {
  local c
  for c in true false; do
    setup; run "$c" || true
    no_folders || fail "$c left a folder"
    server_pid >/dev/null || fail "$c: no server was started"
    within "$SLOW" server_dead || fail "$c left a server"
  done
}

t_a_server_that_does_not_start_is_an_error() {
  setup
  printf '#!/bin/bash\nexit 1\n' > "$BIN/pg_ctl"
  local code=0; run touch "$R/ran" >/dev/null 2>&1 || code=$?
  [ "$code" != 0 ] || fail "exit was 0"
  grep -q '^initdb' "$LOG" || fail "it did not get as far as starting"
  [ ! -e "$R/ran" ] || fail "the command ran"
  no_folders || fail "a folder was left"
}

t_a_terminated_script_cleans_up_at_once() {
  setup
  # Not through run: $! must be the script itself.
  TEST_PG_BIN="$BIN" TEST_PG_ROOT="$R/root" "$SCRIPT" \
    bash -c 'echo $$ > "$1"; exec sleep 300' _ "$R/cmd" & local pid=$!
  within "$SLOW" test -s "$R/cmd" || fail "the command did not start"
  kill -TERM "$pid"; wait "$pid" 2>/dev/null || true
  no_folders || fail "a folder was left"
  within "$SLOW" server_dead || fail "a server was left"
  within "$SLOW" cmd_dead || fail "the command was left running"
}

t_a_killed_script_is_cleaned_up() {
  setup
  TEST_PG_BIN="$BIN" TEST_PG_ROOT="$R/root" "$SCRIPT" \
    bash -c 'echo $$ > "$1"; exec sleep 300' _ "$R/cmd" & local pid=$!
  within "$SLOW" test -s "$R/cmd" || fail "the command did not start"
  kill -9 "$pid"; wait "$pid" 2>/dev/null || true
  within "$SLOW" server_dead || fail "the server outlived a killed script"
  within "$SLOW" no_folders || fail "the folder outlived a killed script"
  stop_cmd
}

t_a_killed_process_group_is_cleaned_up() {
  setup
  set -m
  TEST_PG_BIN="$BIN" TEST_PG_ROOT="$R/root" "$SCRIPT" \
    bash -c 'echo $$ > "$1"; exec sleep 300' _ "$R/cmd" & local pid=$!
  set +m
  within "$SLOW" test -s "$R/cmd" || fail "the command did not start"
  kill -9 -- "-$pid"; wait "$pid" 2>/dev/null || true
  within "$SLOW" cmd_dead || fail "the command was not in the script's process group"
  within "$SLOW" server_dead || fail "the server outlived a killed group"
  within "$SLOW" no_folders || fail "the folder outlived a killed group"
}

t_termination_reaches_grandchildren() {
  setup
  TEST_PG_BIN="$BIN" TEST_PG_ROOT="$R/root" "$SCRIPT" \
    bash -c 'sleep 300 & echo $! > "$1"; wait; true' _ "$R/cmd" & local pid=$!
  within "$SLOW" test -s "$R/cmd" || fail "the command did not start"
  kill -TERM "$pid"; wait "$pid" 2>/dev/null || true
  within "$SLOW" cmd_dead || { fail "a grandchild was left running"; stop_cmd; }
  no_folders || fail "a folder was left"
}

t_a_lost_marker_does_not_leave_a_server() {
  setup
  run bash -c 'rm "$INTERLUDE_TEST_PG_DIR/marker"' || fail "exited $?"
  within "$SLOW" server_dead || fail "the server was left running"
  no_folders || fail "the folder was left"
}

t_read_only_remains_are_removed() {
  setup
  run bash -c 'mkdir "$HOME/ro" && touch "$HOME/ro/f" && chmod 500 "$HOME/ro"' || fail "exited $?"
  no_folders || { fail "the folder was left"; chmod -R u+w "$R/root"; }
}

t_remains_that_cannot_be_removed_are_red_and_stay_sweepable() {
  setup
  local code=0
  run bash -c 'touch "$HOME/stuck" && chflags uchg "$HOME/stuck"' > "$R/out" 2>&1 || code=$?
  [ "$code" != 0 ] || fail "exit was 0"
  local d; d="$(folders)"
  grep -q "$d" "$R/out" || fail "the folder is not named: $(cat "$R/out")"
  [ -f "$d/marker" ] || fail "the marker is gone, so no sweep would find it"
  within "$SLOW" server_dead || fail "the server was left running"
  # A leftover that cannot be removed must not stop the next run.
  run touch "$R/ran" > /dev/null 2>&1 || fail "the next run exited $?"
  [ -e "$R/ran" ] || fail "the next run did not run its command"
  chflags -R nouchg "$R/root"
  run true > /dev/null 2>&1 || fail "the last run exited $?"
  no_folders || fail "the freed leftover was not swept"
}

t_a_server_that_ignores_pg_ctl_is_killed() {
  setup
  sed -i '' 's/^  \*" stop "\*).*/  *" stop "*) exit 1 ;;/' "$BIN/pg_ctl"
  run true || fail "exited $?"
  within "$SLOW" server_dead || fail "the server was left running"
}

t_a_pid_is_proven_again_before_it_is_killed() {
  setup
  # The pid file names an unrelated process. A stub ps vouches for it once, as if its
  # pid had been reused between the proof and the kill; pg_ctl stop fails.
  sleep 600 & local p=$!
  local d="$R/root/interlude-test-pg.old"; mkdir -p "$d/data"
  printf 'interlude-test-pg\n%s\n' "$(dead_pid)" > "$d/marker"
  echo "$p" > "$d/data/postmaster.pid"
  cat > "$BIN/ps" <<STUB
#!/bin/bash
[ -e "$R/vouched" ] && exec /bin/ps "\$@"
touch "$R/vouched"; echo "postgres -D $d/data"
STUB
  chmod +x "$BIN/ps"
  sed -i '' 's/^  \*" stop "\*).*/  *" stop "*) exit 1 ;;/' "$BIN/pg_ctl"
  PATH="$BIN:$PATH" run true || fail "exited $?"
  [ -e "$R/vouched" ] || fail "the stub ps was not asked"
  alive "$p" || fail "an unproven process was killed"
  kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true
}

t_a_failed_start_shows_both_logs() {
  setup
  cat > "$BIN/pg_ctl" <<'STUB'
#!/bin/bash
for a in "$@"; do case "$prev" in -l) echo "from the server log" > "$a";; esac; prev="$a"; done
echo "from pg_ctl"; exit 1
STUB
  # GNU tail refuses the old -20 form with two files.
  printf '#!/bin/bash\n[ $# -le 3 ] && case "$1" in -n) exec /usr/bin/tail "$@";; esac\nexit 1\n' > "$BIN/tail"
  chmod +x "$BIN/tail"
  PATH="$BIN:$PATH" run true > "$R/out" 2>&1 || true
  grep -q "from pg_ctl" "$R/out" && grep -q "from the server log" "$R/out" || fail "missing: $(cat "$R/out")"
}

dead_pid() { bash -c 'echo $$'; }

t_sweep_removes_only_dead_marked_folders() {
  setup
  local root="$R/root" dead; dead="$(dead_pid)"
  mkdir "$root/interlude-test-pg.dead" "$root/interlude-test-pg.live" \
    "$root/interlude-test-pg.nomark" "$root/interlude-test-pg.other" "$root/elsewhere" "$R/outside"
  printf 'interlude-test-pg\n%s\n' "$dead" | tee "$root/interlude-test-pg.dead/marker" \
    "$root/elsewhere/marker" "$R/outside/marker" > /dev/null
  printf 'interlude-test-pg\n%s\n' "$$" > "$root/interlude-test-pg.live/marker"
  printf 'something-else\n%s\n' "$dead" > "$root/interlude-test-pg.other/marker"
  ln -s "$R/outside" "$root/interlude-test-pg.link"
  mkdir "$R/outside/data"
  bash -c 'exec -a "postgres -D $0" sleep 600' "$root/interlude-test-pg.link/data" </dev/null >/dev/null 2>&1 & local p=$!
  echo "$p" > "$R/outside/data/postmaster.pid"
  sleep 0.3
  run true || fail "exited $?"
  alive "$p" || fail "a server behind a symlink was stopped"
  kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true
  [ -L "$root/interlude-test-pg.link" ] || fail "a symlink was removed"
  [ ! -e "$root/interlude-test-pg.dead" ] || fail "the dead folder was kept"
  for d in interlude-test-pg.live interlude-test-pg.nomark interlude-test-pg.other elsewhere; do
    [ -d "$root/$d" ] || fail "$d was removed"
  done
  [ -f "$R/outside/marker" ] || fail "a symlink was followed"
}

t_sweep_stops_a_leftover_server() {
  setup
  local d="$R/root/interlude-test-pg.old"; mkdir -p "$d/data"
  printf 'interlude-test-pg\n%s\n' "$(dead_pid)" > "$d/marker"
  bash -c 'exec -a "postgres -D $0" sleep 600' "$d/data" </dev/null >/dev/null 2>&1 & local p=$!
  echo "$p" > "$d/data/postmaster.pid"
  sleep 0.3; run true || fail "exited $?"
  ! alive "$p" || fail "the leftover server is still running"
  [ ! -e "$d" ] || fail "the folder was kept"
}

t_sweep_does_not_kill_a_reused_pid() {
  setup
  local d="$R/root/interlude-test-pg.old"; mkdir -p "$d/data"
  printf 'interlude-test-pg\n%s\n' "$(dead_pid)" > "$d/marker"
  sleep 600 & local p=$!
  echo "$p" > "$d/data/postmaster.pid"
  run true || fail "exited $?"
  alive "$p" || fail "an unrelated process was killed"
  [ ! -e "$d" ] || fail "the folder was kept"
  kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true
}

t_socket_path_is_short() {
  local p="/tmp/interlude-test-pg.XXXXXX/sock/.s.PGSQL.5432"
  grep -q 'TEST_PG_ROOT:-/tmp}' "$SCRIPT" || fail "the default root is not /tmp"
  grep -q 'interlude-test-pg.XXXXXX' "$SCRIPT" || fail "the folder template changed"
  [ "${#p}" -lt 90 ] || fail "socket path is ${#p} bytes"
}

t_folder_is_private() {
  setup
  run bash -c 'ls -ld "$INTERLUDE_TEST_PG_DIR" | cut -c1-10' > "$R/mode" || fail "exited $?"
  [ "$(cat "$R/mode")" = "drwx------" ] || fail "mode is $(cat "$R/mode")"
}

for t in $(declare -F | awk '{print $3}' | grep '^t_'); do
  before=$FAILED; FAILED=0
  # In an || list, so one failing step does not end the whole run.
  "$t" || fail "$t stopped early"
  if [ "$FAILED" = 0 ]; then echo "ok   $t"; else echo "FAIL $t"; fi
  [ "$before" = 1 ] && FAILED=1
done
[ "$FAILED" = 0 ] && echo "all with-test-postgres tests passed" || { echo "with-test-postgres tests FAILED"; exit 1; }
