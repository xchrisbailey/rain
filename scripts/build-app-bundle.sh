#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

PROFILE="${RAIN_BUILD_PROFILE:-debug}"
APP_NAME="Rain.app"
OUT_DIR="${RAIN_APP_BUNDLE_OUT:-$ROOT_DIR/target/$PROFILE}"
APP_DIR="$OUT_DIR/$APP_NAME"
BUNDLE_ID="com.xchrisbailey.rain"
ICON_SRC="$ROOT_DIR/crates/rain-app/assets/AppIcon.icns"
ENTITLEMENTS="$ROOT_DIR/scripts/entitlements/rain.plist"
HELPER_SWIFT="$ROOT_DIR/crates/rain-server/helper/eventkit_helper.swift"
HELPER_PLIST_SRC="$ROOT_DIR/crates/rain-server/helper/Info.plist"

# shellcheck source=lib/codesign.sh
source "$ROOT_DIR/scripts/lib/codesign.sh"

VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' "$ROOT_DIR/Cargo.toml")"
if [[ -z "$VERSION" ]]; then
  VERSION="0.1.0"
fi

CARGO_FLAGS=(-p rain-app)
if [[ "$PROFILE" == "release" ]]; then
  CARGO_FLAGS+=(--release)
fi

cargo build "${CARGO_FLAGS[@]}"

APP_BIN="$ROOT_DIR/target/$PROFILE/rain-app"
if [[ ! -x "$APP_BIN" ]]; then
  echo "error: missing built binary $APP_BIN" >&2
  exit 1
fi
if [[ ! -f "$ICON_SRC" ]]; then
  echo "error: missing icon asset $ICON_SRC" >&2
  exit 1
fi

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

HELPER_PLIST="$WORK_DIR/helper-Info.plist"
cp "$HELPER_PLIST_SRC" "$HELPER_PLIST"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$HELPER_PLIST"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $VERSION" "$HELPER_PLIST"

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$APP_BIN" "$APP_DIR/Contents/MacOS/rain-app"
chmod +x "$APP_DIR/Contents/MacOS/rain-app"
cp "$ICON_SRC" "$APP_DIR/Contents/Resources/AppIcon.icns"

# Compile the EventKit helper directly into Contents/MacOS so it can be signed with hardened
# runtime + calendar entitlements and notarized alongside rain-app.
swiftc \
  -swift-version 5 \
  -O \
  -framework EventKit \
  -framework Foundation \
  -framework CoreGraphics \
  -Xlinker -sectcreate \
  -Xlinker __TEXT \
  -Xlinker __info_plist \
  -Xlinker "$HELPER_PLIST" \
  "$HELPER_SWIFT" \
  -o "$APP_DIR/Contents/MacOS/rain-eventkit-helper"
chmod +x "$APP_DIR/Contents/MacOS/rain-eventkit-helper"

cat >"$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>English</string>
	<key>CFBundleDisplayName</key>
	<string>Rain</string>
	<key>CFBundleExecutable</key>
	<string>rain-app</string>
	<key>CFBundleIconFile</key>
	<string>AppIcon</string>
	<key>CFBundleIdentifier</key>
	<string>$BUNDLE_ID</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Rain</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$VERSION</string>
	<key>CFBundleVersion</key>
	<string>$VERSION</string>
	<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key>
			<string>$BUNDLE_ID</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>rain</string>
			</array>
		</dict>
	</array>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.productivity</string>
	<key>LSMinimumSystemVersion</key>
	<string>13.0</string>
	<key>NSCalendarsFullAccessUsageDescription</key>
	<string>Rain reads your macOS calendars (including iCloud and Gmail) to display your schedule and create linked event notes.</string>
	<key>NSCalendarsUsageDescription</key>
	<string>Rain reads your macOS calendars (including iCloud and Gmail) to display your schedule and create linked event notes.</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSSupportsAutomaticGraphicsSwitching</key>
	<true/>
</dict>
</plist>
EOF

# Sign inside-out: helper executable first, then the outer app bundle.
rain_sign "$APP_DIR/Contents/MacOS/rain-eventkit-helper" "$ENTITLEMENTS"
rain_sign "$APP_DIR" "$ENTITLEMENTS"
codesign --verify --deep --strict "$APP_DIR"

echo "Built and signed: $APP_DIR"
