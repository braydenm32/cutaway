#!/bin/bash
# Stops a signed Mac build when one of the repository's secrets it needs is
# missing or empty, saying which. A release (RELEASE=true) also stops without
# the provisioning profile: its Mac app would have no virtual camera. Called
# by macos.yml.
set -euo pipefail
there() {
    local value="${!1:-}"
    [[ -n "${value//[[:space:]]/}" ]]
}
fix="Add what's missing (Settings, Secrets and variables, Actions), then run this again (docs/DEVELOPING.md, Signing the Mac app)."
missing=()
for name in MAC_CERT_P12 MAC_NOTARY_KEY_P8 MAC_NOTARY_KEY_ID MAC_NOTARY_ISSUER; do
    there "$name" || missing+=("$name")
done
stop=0
if [[ ${#missing[@]} -gt 0 ]]; then
    echo "::error::The Mac app can't be signed, so this stops here and nothing is published. Missing from the repository's secrets: ${missing[*]}. $fix"
    stop=1
fi
if ! there MAC_PROVISION_PROFILE; then
    if [[ "${RELEASE:-}" == true ]]; then
        echo "::error::The Mac app would have no virtual camera, so this stops here and nothing is published. Missing from the repository's secrets: MAC_PROVISION_PROFILE. $fix"
        stop=1
    else
        echo "::warning::MAC_PROVISION_PROFILE is missing: this Mac app won't have the virtual camera. (A release stops without it.)"
    fi
fi
[[ $stop == 0 ]] || exit 1
# (A certificate can have an empty password, so this doesn't stop it.)
there MAC_CERT_PASSWORD || echo "::warning::MAC_CERT_PASSWORD is missing or empty: if the certificate has a password, signing it will fail after the build."
echo "Everything signing needs is there."
