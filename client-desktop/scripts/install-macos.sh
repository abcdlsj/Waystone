#!/usr/bin/env bash
# Build Waystone.app from client-desktop, install it into /Applications, and sign
# it with the local codesigning identity when one is available (see
# github.com/abcdlsj/macos-codesign), so macOS TCC permissions survive rebuilds.
# Falls back to ad-hoc signing, so a fresh clone can still run it.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="Waystone"
TARGET="/Applications/${APP_NAME}.app"
KEYCHAIN="${HOME}/Library/Keychains/login.keychain-db"
BUILT_APP="${ROOT_DIR}/client-desktop/src-tauri/target/release/bundle/macos/${APP_NAME}.app"

[[ "$(uname -s)" == "Darwin" ]] || { echo "install-macos.sh only runs on macOS" >&2; exit 1; }

# Resolve a local code-signing identity without committing any identity name.
# Order: WAYSTONE_SIGN_IDENTITY -> MACOS_SIGN_IDENTITY -> APPLE_SIGNING_IDENTITY ->
# ~/.config/macos-codesign/identity (written by abcdlsj/macos-codesign install.sh)
# -> ad-hoc "-".
resolve_sign_identity() {
  local cand="${WAYSTONE_SIGN_IDENTITY:-${MACOS_SIGN_IDENTITY:-${APPLE_SIGNING_IDENTITY:-}}}"
  if [[ -z "$cand" && -f "${HOME}/.config/macos-codesign/identity" ]]; then
    cand="$(sed -n '1p' "${HOME}/.config/macos-codesign/identity" | sed 's/\r$//')"
  fi
  if [[ "$cand" == "-" ]]; then
    printf '%s\n' "-"
    return 0
  fi
  if [[ -n "$cand" ]] && security find-identity -v -p codesigning "${KEYCHAIN}" 2>/dev/null | grep -Fq "\"${cand}\""; then
    printf '%s\n' "$cand"
    return 0
  fi
  printf '%s\n' "-"
}

SIGN_ID="$(resolve_sign_identity)"

cd "${ROOT_DIR}/client-desktop"
pnpm install --frozen-lockfile
# Bundle ad-hoc first: the identity step below re-signs the installed copy, so the
# build never has to know about a certificate.
APPLE_SIGNING_IDENTITY="-" pnpm tauri build --bundles app

if [[ ! -d "$BUILT_APP" ]]; then
  echo "build did not produce $BUILT_APP" >&2
  exit 1
fi

osascript -e "quit app \"${APP_NAME}\"" >/dev/null 2>&1 || true
rm -rf "$TARGET"
ditto "$BUILT_APP" "$TARGET"

if [[ "$SIGN_ID" != "-" ]]; then
  echo "Signing ${TARGET} with identity: ${SIGN_ID}"
  codesign --force --deep --keychain "$KEYCHAIN" --sign "$SIGN_ID" "$TARGET"
else
  echo "No local codesigning identity found; falling back to ad-hoc signing."
  echo "Run install.sh from abcdlsj/macos-codesign to set up a stable identity."
  codesign --force --deep --sign - "$TARGET"
fi
codesign --verify --deep --strict "$TARGET"

if [[ "${WAYSTONE_NO_LAUNCH:-0}" != "1" ]]; then
  open "$TARGET"
fi
echo "Installed ${TARGET}"
