# shellcheck shell=bash
# Shared signing helper for Rain bundle scripts.
#
# RAIN_CODESIGN_IDENTITY defaults to "-" (ad-hoc) for local builds. Any other value is treated as a
# Developer ID identity: notarization rejects binaries without the hardened runtime and a secure
# timestamp, so both are added only in that mode.
RAIN_CODESIGN_IDENTITY="${RAIN_CODESIGN_IDENTITY:--}"

rain_is_adhoc_identity() {
  [[ "$RAIN_CODESIGN_IDENTITY" == "-" ]]
}

# rain_sign <path> [entitlements-plist]
rain_sign() {
  local target="$1"
  local entitlements="${2:-}"
  local args=(--force --sign "$RAIN_CODESIGN_IDENTITY")
  if ! rain_is_adhoc_identity; then
    args+=(--timestamp --options runtime)
    if [[ -n "$entitlements" ]]; then
      args+=(--entitlements "$entitlements")
    fi
  fi
  codesign "${args[@]}" "$target"
}
