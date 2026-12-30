#!/bin/bash
# Stops a signed Mac build (a release) when one of the repository's secrets
# it needs is missing or empty, saying which. Called by macos.yml.
set -euo pipefail
missing=()
for name in MAC_CERT_P12 MAC_NOTARY_KEY_P8 MAC_NOTARY_KEY_ID MAC_NOTARY_ISSUER; do
    value="${!name:-}"
    [[ -n "${value//[[:space:]]/}" ]] || missing+=("$name")
done
if [[ ${#missing[@]} -gt 0 ]]; then
    echo "::error::The Mac app can't be signed, so this stops here and nothing is published. Missing from the repository's secrets: ${missing[*]}. Add what's missing (Settings, Secrets and variables, Actions), then run this again (docs/DEVELOPING.md, Signing the Mac app)."
    exit 1
fi
echo "Everything signing needs is there."
