#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DESKTOP_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
LOCAL_PROPS="$(cd "${DESKTOP_ROOT}/.." && pwd)/jellyx/local.properties"
DEFAULT_TELEMETRY_URL="https://telemetry.jellyxtv.duckdns.org"

read_prop() {
  local key="$1"
  local file="$2"
  [[ -f "$file" ]] || return 0
  awk -v k="$key" '
    BEGIN { FS="=" }
    /^[[:space:]]*#/ { next }
    /^[[:space:]]*$/ { next }
    {
      name=$1
      sub(/^[[:space:]]+/, "", name)
      sub(/[[:space:]]+$/, "", name)
      if (name == k) {
        val=substr($0, index($0, "=") + 1)
        sub(/\r$/, "", val)
        sub(/^[[:space:]]+/, "", val)
        sub(/[[:space:]]+$/, "", val)
        if ((val ~ /^".*"$/) || (val ~ /^\x27.*\x27$/)) {
          val=substr(val, 2, length(val) - 2)
        }
        print val
        exit
      }
    }
  ' "$file"
}

JELLYXTV_DEBUG_KEY_ID="${JELLYXTV_DEBUG_KEY_ID:-$(read_prop "JELLYXTV_DEBUG_KEY_ID" "$LOCAL_PROPS")}"
JELLYXTV_DEBUG_SECRET="${JELLYXTV_DEBUG_SECRET:-$(read_prop "JELLYXTV_DEBUG_SECRET" "$LOCAL_PROPS")}"
JELLYXTV_DEBUG_TELEMETRY_URL="${JELLYXTV_DEBUG_TELEMETRY_URL:-$(read_prop "JELLYXTV_DEBUG_TELEMETRY_URL" "$LOCAL_PROPS")}"
if [[ -z "${JELLYXTV_DEBUG_TELEMETRY_URL}" ]]; then
  JELLYXTV_DEBUG_TELEMETRY_URL="${DEFAULT_TELEMETRY_URL}"
fi

if [[ -z "${JELLYXTV_DEBUG_KEY_ID}" ]]; then
  echo "[build-debug-telemetry] ERROR: JELLYXTV_DEBUG_KEY_ID is not set in env or ${LOCAL_PROPS}" >&2
  exit 1
fi
if [[ -z "${JELLYXTV_DEBUG_SECRET}" ]]; then
  echo "[build-debug-telemetry] ERROR: JELLYXTV_DEBUG_SECRET is not set in env or ${LOCAL_PROPS}" >&2
  exit 1
fi

export JELLYXTV_DEBUG_TELEMETRY_ENABLED=1
export JELLYXTV_DEBUG_KEY_ID
export JELLYXTV_DEBUG_SECRET
export JELLYXTV_DEBUG_TELEMETRY_URL

echo "[build-debug-telemetry] Telemetry enabled (url=${JELLYXTV_DEBUG_TELEMETRY_URL}, keyId=set, secret=set)"

cd "${DESKTOP_ROOT}"

echo "[build-debug-telemetry] Building frontend..."
npm --prefix frontend run build

echo "[build-debug-telemetry] Building jellyxtv-escritorio..."
cargo build -p jellyxtv-escritorio

echo "[build-debug-telemetry] Done."
