#!/usr/bin/env bash
# Read-only inventory for the optional Developer ID distribution workflow.
# No signing, credential validation, notary requests or uploads.
set -euo pipefail
if [[ $(uname -s) != Darwin || $# -lt 1 || $# -gt 2 ]]; then
  echo "Usage on macOS: bash scripts/check_macos_signing.sh <executable> [--pkg]" >&2
  exit 2
fi
if [[ $# == 2 && $2 != --pkg ]]; then
  echo "Unknown distribution format" >&2
  exit 2
fi

binary=$1
[[ -f $binary && -x $binary ]] || { echo "Missing executable" >&2; exit 2; }
codesign --verify --strict "$binary"
details=$(codesign --display --verbose=4 "$binary" 2>&1)
if grep -q '^Signature=adhoc' <<< "$details"; then
  echo "Current signature: ad hoc"
elif grep -q '^Authority=Developer ID Application:' <<< "$details"; then
  echo "Current signature: Developer ID Application"
else
  echo "Current signature: other"
fi

tools=(codesign notarytool stapler)
if [[ ${2:-} == --pkg ]]; then
  tools+=(pkgbuild)
fi
for tool in "${tools[@]}"; do
  xcrun --find "$tool" >/dev/null
done
echo "Tools located: ${tools[*]}"

# Only show counts. Do not print identity names, team IDs or keychain paths.
app=$(security find-identity -v -p codesigning | awk '/"Developer ID Application:/{n++} END {print n+0}')
printf 'Developer ID Application identities: %s\n' "$app"
if [[ ${2:-} == --pkg ]]; then
  installer=$(security find-identity -v | awk '/"Developer ID Installer:/{n++} END {print n+0}')
  printf 'Developer ID Installer identities: %s\n' "$installer"
  [[ $installer -gt 0 ]] || exit 1
fi
[[ $app -gt 0 ]] || exit 1
