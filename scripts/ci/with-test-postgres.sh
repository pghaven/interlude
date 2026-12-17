#!/usr/bin/env bash
# Run one command against a throwaway Postgres that nothing else uses.
#
#   scripts/ci/with-test-postgres.sh COMMAND [ARGS...]
#
# Makes a private server in a new folder (a socket there, no TCP), runs COMMAND
# with an allow-listed environment that points every service at a closed port,
# and removes the server and the folder however it ends. COMMAND finds the folder
# in INTERLUDE_TEST_PG_DIR. See src/common/test_db.rs.
#
# The CI runner is the production machine and runs as its owner, so nothing here
# may reach the real server: PG* variables are dropped, and only processes and
# folders this script can prove are its own are ever stopped or removed.
#
# TEST_PG_BIN: the Postgres 16 programs. TEST_PG_ROOT: where folders go (tests only).
set -euo pipefail

BIN="${TEST_PG_BIN:-/opt/homebrew/opt/postgresql@16/bin}"
ROOT="${TEST_PG_ROOT:-/tmp}"
PREFIX="interlude-test-pg"
CLOSED="http://127.0.0.1:9"

for v in $(env | sed -n 's/^\(PG[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$v"; done
export LC_ALL=en_US.UTF-8

# True if $1 is a real folder directly under ROOT with the prefix, owned by this user
# and not a symlink.
plain() {
  local d="$1" root
  [ ! -L "$d" ] && [ -d "$d" ] && [ -O "$d" ] || return 1
  root="$(cd "$ROOT" && pwd -P)" || return 1
  case "$(cd "$d" && pwd -P)" in "$root/$PREFIX."*) ;; *) return 1 ;; esac
}

inode() { ls -di "$1" 2>/dev/null | awk '{ print $1 }'; }

# True if folder $1 is this script's: it carries the marker, or, for the folder this run
# made ($2 is its inode), it is still the same one.
ours() {
  plain "$1" || return 1
  [ "$(head -1 "$1/marker" 2>/dev/null || true)" = "$PREFIX" ] && return 0
  [ -n "${2:-}" ] && [ "$(inode "$1")" = "$2" ]
}

# The pid of the server running on folder $1, if that is proven: the pid file alone is
# not trusted, because its pid may belong to another process by now.
server_pid() {
  local pid
  pid="$(head -1 "$1/data/postmaster.pid" 2>/dev/null || true)"
  case "$pid" in "" | *[!0-9]*) return 1 ;; esac
  case "$(ps -ww -o command= -p "$pid" 2>/dev/null || true)" in
    *postgres*"-D $1/data"*) echo "$pid" ;;
    *) return 1 ;;
  esac
}

stop_server() {
  local pid
  server_pid "$1" >/dev/null || return 0
  "$BIN/pg_ctl" -D "$1/data" -m immediate -t 10 -w stop >/dev/null 2>&1 && return 0
  # Proven again right before the kill.
  if pid="$(server_pid "$1")"; then kill -9 "$pid" 2>/dev/null || true; fi
}

# Remove a folder already known to be ours. The marker goes last, so a removal that
# fails part-way can be retried by a later run.
remove() {
  local d="$1" n
  for n in 1 2 3; do
    find "$d" -mindepth 1 -maxdepth 1 ! -name marker -exec rm -rf {} + 2>/dev/null || true
    [ -z "$(find "$d" -mindepth 1 -maxdepth 1 ! -name marker 2>/dev/null)" ] && break
    chmod -R u+w "$d" 2>/dev/null || true
    sleep 0.2
  done
  if [ -n "$(find "$d" -mindepth 1 -maxdepth 1 ! -name marker 2>/dev/null)" ]; then
    [ -e "$d/marker" ] || printf '%s\n%s\n' "$PREFIX" "$$" > "$d/marker" 2>/dev/null || true
    return 1
  fi
  rm -rf "$d" 2>/dev/null
}

# Stop the server of folder $1 and remove the folder. Fails if it is still there.
reap() {
  ours "$1" "${2:-}" || return 0
  stop_server "$1"
  remove "$1"
}

# The descendants of process $1.
descendants() {
  local c
  for c in $(pgrep -P "$1" 2>/dev/null || true); do
    echo "$c"
    descendants "$c"
  done
}

# Internal: wait for process $2 to end, then reap folder $3 (inode $4). Outlives a
# killed script.
if [ "${1:-}" = "--watch" ]; then
  while kill -0 "$2" 2>/dev/null; do sleep 2; done
  reap "$3" "$4" || true
  exit 0
fi

if [ $# -eq 0 ]; then
  echo "usage: with-test-postgres.sh COMMAND [ARGS...]" >&2
  exit 2
fi

for p in initdb pg_ctl postgres; do
  if [ ! -x "$BIN/$p" ]; then
    echo "with-test-postgres: no $p in $BIN (set TEST_PG_BIN to the Postgres 16 bin folder)" >&2
    exit 1
  fi
done

# Leftovers of runs whose script is gone. One that cannot be removed is only a warning.
for d in "$ROOT/$PREFIX".*; do
  ours "$d" || continue
  owner="$(sed -n 2p "$d/marker" 2>/dev/null || true)"
  case "$owner" in "" | *[!0-9]*) continue ;; esac
  kill -0 "$owner" 2>/dev/null && continue
  reap "$d" || echo "with-test-postgres: could not remove the leftover $d" >&2
done

DIR=""
INODE=""
CHILD=""
finish() {
  local code=$? kids n
  trap - EXIT INT TERM HUP
  if [ -n "$CHILD" ]; then
    # The whole tree: cargo and the test binaries are below the direct child.
    kids="$(descendants "$CHILD")"
    kill "$CHILD" $kids 2>/dev/null || true
    for n in 1 2 3 4 5 6 7 8 9 10; do
      kill -0 "$CHILD" 2>/dev/null || break
      sleep 0.2
    done
  fi
  if [ -n "$DIR" ] && ! reap "$DIR" "$INODE"; then
    echo "with-test-postgres: could not remove $DIR" >&2
    [ "$code" != 0 ] || code=1
  fi
  exit "${1:-$code}"
}
trap finish EXIT
trap 'finish 130' INT
trap 'finish 143' TERM HUP

DIR="$(mktemp -d "$ROOT/interlude-test-pg.XXXXXX")"
INODE="$(inode "$DIR")"
printf '%s\n%s\n' "$PREFIX" "$$" > "$DIR/marker"

# In its own process group, so a signal to this script's group misses it.
set -m
"$0" --watch "$$" "$DIR" "$INODE" </dev/null >/dev/null 2>&1 &
set +m
disown

mkdir "$DIR/sock" "$DIR/home" "$DIR/tmp" "$DIR/podcasts" "$DIR/staging"
"$BIN/initdb" -D "$DIR/data" --username=interlude_test --auth=trust --no-sync \
  --encoding=UTF8 --locale=en_US.UTF-8 --locale-provider=libc > "$DIR/initdb.log" 2>&1 || {
  echo "with-test-postgres: initdb failed:" >&2
  tail -n 20 "$DIR/initdb.log" >&2
  exit 1
}
"$BIN/pg_ctl" -D "$DIR/data" -l "$DIR/server.log" -w \
  -o "-k $DIR/sock -c listen_addresses='' -c fsync=off -c synchronous_commit=off -c full_page_writes=off" \
  start > "$DIR/start.log" 2>&1 || {
  echo "with-test-postgres: the server did not start:" >&2
  tail -n 20 "$DIR/start.log" >&2 || true
  tail -n 20 "$DIR/server.log" >&2 2>/dev/null || true
  exit 1
}

# An allow-list, so a secret nobody thought of cannot get through.
run=(env -i
  PATH="$PATH" TERM="${TERM:-dumb}" LC_ALL="$LC_ALL"
  CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
  HOME="$DIR/home" TMPDIR="$DIR/tmp" INTERLUDE_TEST_PG_DIR="$DIR"
  NAVIDROME_BASE_URL="$CLOSED" NAVIDROME_USERNAME=test NAVIDROME_PASSWORD=test
  TRANSCRIBER_BASE_URL="$CLOSED"
  PODCAST_MEDIA_DIR="$DIR/podcasts" PODCAST_STAGING_DIR="$DIR/staging")
if [ -n "${CARGO_TARGET_DIR:-}" ]; then run+=(CARGO_TARGET_DIR="$CARGO_TARGET_DIR"); fi
# The workflow's dev profile, so cargo reuses the "cargo test" step's binaries (#285).
if [ -n "${CARGO_PROFILE_DEV_DEBUG:-}" ]; then run+=(CARGO_PROFILE_DEV_DEBUG="$CARGO_PROFILE_DEV_DEBUG"); fi
if [ -n "${CARGO_PROFILE_DEV_STRIP:-}" ]; then run+=(CARGO_PROFILE_DEV_STRIP="$CARGO_PROFILE_DEV_STRIP"); fi

# In the background, so a signal is handled at once and not when COMMAND ends.
"${run[@]}" "$@" &
CHILD=$!
code=0
wait "$CHILD" || code=$?
CHILD=""
exit "$code"
