#!/usr/bin/env bash
# Source with public_key set. The caller can use key and key_dir until it exits.
key_dir=$(mktemp -d)
trap 'rm -rf "$key_dir"' EXIT
key="$key_dir/minisign.key"
(umask 077 && printf '%s\n' "${KITCHEN_MINISIGN_SECRET_KEY:?}" > "$key")
minisign -R -s "$key" -p "$key_dir/minisign.pub"
# public_key is set by the workflow before sourcing this script.
# shellcheck disable=SC2154
if [[ "$(tail -n 1 "$key_dir/minisign.pub")" != "$public_key" ]]; then
  echo 'The 1Password signing key does not match RELEASE_KEY in src/update.rs.' >&2
  exit 1
fi
