#!/usr/bin/env bash
# Signs an Arka update manifest payload with an Ed25519 private key.
#
# Usage: sign-update-manifest.sh <manifest.json> <private-key.pem>
#
# The signature covers the canonical payload produced by
#   jq -c '{version,notes,artifacts}' manifest.json
# and is printed as base64 for the "signature" field.
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "uso: $0 <manifest.json> <private-key.pem>" >&2
    exit 2
fi
manifest=$1
key=$2
for tool in jq openssl base64; do
    command -v "$tool" >/dev/null || { echo "falta $tool" >&2; exit 1; }
done

payload=$(mktemp)
signature=$(mktemp)
trap 'rm -f "$payload" "$signature"' EXIT

jq -c '{version,notes,artifacts}' "$manifest" > "$payload"
openssl pkeyutl -sign -rawin -inkey "$key" -in "$payload" -out "$signature"
echo "payload:"
cat "$payload"; echo
echo "signature (base64):"
base64 -w0 "$signature"; echo
