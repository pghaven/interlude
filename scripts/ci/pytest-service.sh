#!/usr/bin/env bash
# Run one Python service's pytest suite in a cached CI virtualenv.
# The venv is keyed by a hash of requirements.txt *and* requirements-dev.txt and
# rebuilt only when either changes. Never touches production venvs.
set -euo pipefail

service_dir="$1"                                   # transcriber
name="$(basename "$service_dir")"
venv_root="${CI_VENV_ROOT:?CI_VENV_ROOT must be set by the runner}"

# Both files participate in the key: the dev pins are part of what gets
# installed, so bumping one has to invalidate the cached venv.
hash="$(cat "$service_dir/requirements.txt" "$service_dir/requirements-dev.txt" \
  | shasum -a 256 | cut -c1-16)"
venv="$venv_root/$name-$hash"

if [ ! -f "$venv/.ready" ]; then
  mkdir -p "$venv_root"
  rm -rf "$venv_root/$name-"*
  "${PYTHON:-python3}" -m venv "$venv"
  "$venv/bin/pip" install -q --upgrade pip
  "$venv/bin/pip" install -q \
    -r "$service_dir/requirements.txt" \
    -r "$service_dir/requirements-dev.txt"
  touch "$venv/.ready"
fi

cd "$service_dir"
"$venv/bin/python" -m pytest -q
