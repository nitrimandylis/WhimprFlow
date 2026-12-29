#!/usr/bin/env bash
# Put the release certificate in a temporary keychain so codesign can use it.
# Needs MACOS_CERTIFICATE (base64 .p12) and MACOS_CERTIFICATE_PASSWORD.
# Usage: scripts/import-certificate.sh <new keychain path>
set -euo pipefail

KEYCHAIN="$1"
KEYCHAIN_PASSWORD="$(/usr/bin/openssl rand -hex 24)"
P12="$(mktemp)"
trap 'rm -f "$P12"' EXIT
printf '%s' "$MACOS_CERTIFICATE" | /usr/bin/base64 -D > "$P12"

security create-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
security set-keychain-settings -lut 21600 "$KEYCHAIN"
security unlock-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
security import "$P12" -k "$KEYCHAIN" -f pkcs12 -P "$MACOS_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
# Lets codesign use the key without a password window.
security set-key-partition-list -S apple-tool:,apple: -s -k "$KEYCHAIN_PASSWORD" "$KEYCHAIN" > /dev/null
# Search this keychain as well as the existing ones.
security list-keychains -d user | tr -d '" ' | xargs security list-keychains -d user -s "$KEYCHAIN"
