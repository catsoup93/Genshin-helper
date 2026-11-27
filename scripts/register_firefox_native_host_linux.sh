#!/usr/bin/env bash
# Register the Genshin Helper native messaging host for Firefox on Linux.
#
# Firefox reads native host manifests from ~/.mozilla/native-messaging-hosts/.
# This script points com.genshinhelper.host at the locally built
# GenshinHelperHost binary and authorizes the Firefox add-on ID declared in
# extension/manifest.json.
#
# Usage:
#   scripts/register_firefox_native_host_linux.sh            # register
#   scripts/register_firefox_native_host_linux.sh --uninstall
#
# Overrides:
#   GH_HOST_EXE                    GenshinHelperHost binary path
#   GH_FIREFOX_EXTENSION_ID        Firefox add-on ID (default below)
#   GH_FIREFOX_NATIVE_DIR          destination directory
set -euo pipefail

HOST_NAME="com.genshinhelper.host"
EXTENSION_ID="${GH_FIREFOX_EXTENSION_ID:-genshin-helper@tuannm26596.github.io}"
DEST_DIR="${GH_FIREFOX_NATIVE_DIR:-$HOME/.mozilla/native-messaging-hosts}"
MANIFEST_PATH="$DEST_DIR/$HOST_NAME.json"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ "${1:-}" == "--uninstall" ]]; then
  rm -f "$MANIFEST_PATH"
  echo "Removed $MANIFEST_PATH"
  exit 0
fi

if [[ -n "${GH_HOST_EXE:-}" ]]; then
  HOST_EXE="$GH_HOST_EXE"
else
  HOST_EXE=""
  for candidate in \
    "$ROOT_DIR/rust/target/release/GenshinHelperHost" \
    "$ROOT_DIR/rust/target/debug/GenshinHelperHost" \
    "${CARGO_TARGET_DIR:-}/release/GenshinHelperHost" \
    "${CARGO_TARGET_DIR:-}/debug/GenshinHelperHost"; do
    if [[ -n "$candidate" && -x "$candidate" ]]; then
      HOST_EXE="$candidate"
      break
    fi
  done
fi

if [[ -z "$HOST_EXE" || ! -x "$HOST_EXE" ]]; then
  echo "GenshinHelperHost not found. Build it first:" >&2
  echo "  cargo build --release --manifest-path $ROOT_DIR/rust/Cargo.toml -p gh-app -p gh-host" >&2
  exit 1
fi

HOST_EXE="$(cd "$(dirname "$HOST_EXE")" && pwd)/$(basename "$HOST_EXE")"
SERVER_EXE="$(dirname "$HOST_EXE")/GenshinHelper"

if [[ ! -x "$SERVER_EXE" ]]; then
  echo "warning: $SERVER_EXE is missing; Firefox wake will not work." >&2
  echo "         Build both -p gh-app and -p gh-host into the same target directory." >&2
fi

json_escape() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

mkdir -p "$DEST_DIR"
cat > "$MANIFEST_PATH" <<EOF
{
  "name": "$HOST_NAME",
  "description": "Genshin Helper Native Messaging Host",
  "path": "$(json_escape "$HOST_EXE")",
  "type": "stdio",
  "allowed_extensions": [
    "$(json_escape "$EXTENSION_ID")"
  ]
}
EOF

echo "Registered $HOST_NAME for Firefox:"
echo "  manifest:   $MANIFEST_PATH"
echo "  host:       $HOST_EXE"
echo "  extension:  $EXTENSION_ID"
echo "Reload the temporary add-on in about:debugging if it is already open."
