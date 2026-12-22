#!/bin/bash
# Builds the menu bar app and wraps it as a macOS application bundle in
# target/bundle. The bundle is not signed: it opens on the Mac that built
# it, and other Macs will warn about it.
set -euo pipefail

APP_TITLE="Label Print Bridge"
PACKAGE="label-print-bridge-app"
BUNDLE_ID="local.label-print-bridge"
ICON_NAME="AppIcon"
MIN_MACOS="11.0"

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "${HERE}/../.." && pwd)"
ICON_SOURCE="${REPO}/crates/app/assets/icon-1024.png"
OUT="${REPO}/target/bundle"
APP="${OUT}/${APP_TITLE}.app"

fail() {
    echo "bundle: $*" >&2
    exit 1
}

[ "$(uname -s)" = "Darwin" ] || fail "this script is for macOS only"
[ -f "${ICON_SOURCE}" ] || fail "missing ${ICON_SOURCE}"

echo "Building ${PACKAGE}..."
(cd "${REPO}" && cargo build --release --locked -p "${PACKAGE}")
BUILT="${REPO}/target/release/${PACKAGE}"
[ -x "${BUILT}" ] || fail "the build did not produce ${BUILT}"
VERSION="$(cd "${REPO}" && cargo pkgid -p "${PACKAGE}" | sed 's/.*[#@]//')"

# Built beside the old bundle, which is replaced only once the new one is
# complete, so a failed build leaves the old one in place.
STAGE="${OUT}/.staging.app"
rm -rf "${STAGE}"
mkdir -p "${STAGE}/Contents/MacOS" "${STAGE}/Contents/Resources"
cp "${BUILT}" "${STAGE}/Contents/MacOS/${PACKAGE}"

ICONSET="${OUT}/${ICON_NAME}.iconset"
rm -rf "${ICONSET}"
mkdir -p "${ICONSET}"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z "${size}" "${size}" "${ICON_SOURCE}" --out "${ICONSET}/icon_${size}x${size}.png" >/dev/null
    sips -z "${double}" "${double}" "${ICON_SOURCE}" --out "${ICONSET}/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "${ICONSET}" -o "${STAGE}/Contents/Resources/${ICON_NAME}.icns"
rm -rf "${ICONSET}"

cat >"${STAGE}/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>${APP_TITLE}</string>
    <key>CFBundleDisplayName</key>
    <string>${APP_TITLE}</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleExecutable</key>
    <string>${PACKAGE}</string>
    <key>CFBundleIconFile</key>
    <string>${ICON_NAME}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key>
    <string>${MIN_MACOS}</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST
plutil -lint "${STAGE}/Contents/Info.plist" >/dev/null || fail "Info.plist is not valid"

# A signature made on this Mac alone; enough for the system to run it here.
codesign --force --sign - "${STAGE}" >/dev/null 2>&1 || fail "could not sign the bundle for local use"

rm -rf "${APP}"
mv "${STAGE}" "${APP}"
echo "Built ${APP}"
