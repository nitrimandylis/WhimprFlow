#!/usr/bin/env bash
# Run once by the repo owner. Creates the two keys a release needs, stores them
# as GitHub secrets and puts the public half in tauri.conf.json:
#
#   update key    signs each update. The app refuses updates without it.
#   certificate   gives every release the same identity, so macOS keeps the
#                 Accessibility and Microphone permissions after an update.
#
# Back up the key folder. If the update key is lost, installed apps can never
# update again and everyone has to download the new version by hand.
#
# DRY_RUN=1 creates the keys but changes neither GitHub nor tauri.conf.json.
set -euo pipefail
cd "$(dirname "$0")/.."

KEYS="${KEYS:-$HOME/.whimprflow-release}"
if [ -e "$KEYS" ]; then
  echo "$KEYS already exists. Not replacing the keys." >&2
  exit 1
fi
umask 077
mkdir -p "$KEYS"

cargo tauri signer generate --ci --password "" --write-keys "$KEYS/update.key" > /dev/null

/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 \
  -subj "/CN=WhimprFlow Release" \
  -addext "keyUsage=critical,digitalSignature" \
  -addext "extendedKeyUsage=critical,codeSigning" \
  -keyout "$KEYS/cert.key" -out "$KEYS/cert.pem" 2> /dev/null
/usr/bin/openssl rand -hex 24 > "$KEYS/cert.password"
/usr/bin/openssl pkcs12 -export -name "WhimprFlow Release" \
  -inkey "$KEYS/cert.key" -in "$KEYS/cert.pem" \
  -passout "file:$KEYS/cert.password" -out "$KEYS/cert.p12"
/usr/bin/base64 -i "$KEYS/cert.p12" -o "$KEYS/cert.p12.base64"

if [ "${DRY_RUN:-0}" = "1" ]; then
  echo "Dry run: keys are in $KEYS"
  exit 0
fi

gh secret set TAURI_SIGNING_PRIVATE_KEY < "$KEYS/update.key"
gh secret set MACOS_CERTIFICATE < "$KEYS/cert.p12.base64"
gh secret set MACOS_CERTIFICATE_PASSWORD < "$KEYS/cert.password"

PUBKEY="$(cat "$KEYS/update.key.pub")"
/usr/bin/sed -i '' "s|\"pubkey\": \".*\"|\"pubkey\": \"$PUBKEY\"|" src-tauri/tauri.conf.json

echo "Done. Back up $KEYS, then commit src-tauri/tauri.conf.json."
