#!/bin/sh
set -e

# Runs as root so it can fix the owner of Docker named volumes: the staging
# folder, and TMPDIR when it is set (the folder the transcriber reads copies from).
mkdir -p /tmp/podcast-staging
chown interlude:interlude /tmp/podcast-staging
if [ -n "${TMPDIR:-}" ]; then
  mkdir -p "$TMPDIR"
  chown interlude:interlude "$TMPDIR"
fi

# Drop privileges to interlude user and exec the command
exec gosu interlude "$@"
