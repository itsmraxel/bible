#!/usr/bin/env bash
# Builds dist/Hephzibah Bible.app on macOS.
#
#   scripts/bundle-macos.sh              # native architecture, ad-hoc signature (no Apple Developer ID needed)
#   UNIVERSAL=1 scripts/bundle-macos.sh  # arm64 + x86_64 universal binary
#   SIGN_IDENTITY="Developer ID Application: …" scripts/bundle-macos.sh  # signed + hardened runtime
#
# API keys placed in a gitignored `.env.keys` file (or exported as HEPHZIBAH_* env vars) are
# automatically compiled into the binary by crates/core/build.rs.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "bundle-macos.sh must run on macOS (needs sips, iconutil, lipo, codesign)" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "workspace version '$VERSION' is not MAJOR.MINOR.PATCH" >&2
  exit 1
fi
COPYRIGHT="$(sed -n 's/^Copyright (c) /Copyright © /p' LICENSE | head -1)"
APP="dist/Hephzibah Bible.app"
ENTITLEMENTS="packaging/macos/entitlements.plist"
FEED_URL="${FEED_URL:-https://github.com/itsmraxel/bible/releases/latest/download/appcast.xml}"
SPARKLE_PUBLIC_KEY="${SPARKLE_PUBLIC_KEY:-}"

# Only embed Sparkle when signing with a Developer ID and a Sparkle public key is configured
# (or explicitly requested via INCLUDE_SPARKLE=1). Unsigned / ad-hoc builds skip Sparkle so they
# run cleanly on any Mac with no library-validation errors and no network fetch at build time.
USE_SPARKLE=0
if [[ "${INCLUDE_SPARKLE:-0}" == "1" || ( -n "${SIGN_IDENTITY:-}" && -n "$SPARKLE_PUBLIC_KEY" ) ]]; then
  USE_SPARKLE=1
  SPARKLE="$(scripts/fetch-sparkle.sh)"
fi

export MACOSX_DEPLOYMENT_TARGET=11.0

if [[ "${UNIVERSAL:-0}" == "1" ]]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  cargo build --release -p hephzibah-bible --bin hephzibah-bible \
    --target aarch64-apple-darwin --target x86_64-apple-darwin
  BIN="$(mktemp -d)/hephzibah-bible"
  lipo -create -output "$BIN" \
    target/aarch64-apple-darwin/release/hephzibah-bible \
    target/x86_64-apple-darwin/release/hephzibah-bible
else
  cargo build --release -p hephzibah-bible --bin hephzibah-bible
  BIN="target/release/hephzibah-bible"
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks"
cp "$BIN" "$APP/Contents/MacOS/Hephzibah Bible"

# Bundle dynamically linked third-party libraries (e.g. Homebrew libonnxruntime on Intel macOS)
# into Contents/Frameworks so the .app is self-contained with no external dylib dependencies.
if [[ "${ORT_PREFER_DYNAMIC_LINK:-0}" == "1" ]] && command -v dylibbundler >/dev/null 2>&1; then
  dylibbundler -od -b -x "$APP/Contents/MacOS/Hephzibah Bible" \
    -d "$APP/Contents/Frameworks" \
    -p "@executable_path/../Frameworks/"
  for dylib in "$APP/Contents/Frameworks/"*.dylib; do
    [[ -f "$dylib" ]] || continue
    chmod u+w "$dylib"
  done
fi

if [[ "$USE_SPARKLE" == "1" ]]; then
  FRAMEWORK="$APP/Contents/Frameworks/Sparkle.framework"
  ditto "$SPARKLE/Sparkle.framework" "$FRAMEWORK"
  for part in XPCServices Headers PrivateHeaders Modules; do
    rm -rf "${FRAMEWORK:?}/$part" "${FRAMEWORK:?}/Versions/B/$part"
  done
fi

# App icon from the 1024 px PNG.
ICONSET="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$ICONSET"
SRC="crates/app/assets/icon.png"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$SRC" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$SRC" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"

SPARKLE_PLIST=""
if [[ "$USE_SPARKLE" == "1" ]]; then
  SPARKLE_PLIST=$(cat <<SP
  <key>SUFeedURL</key><string>${FEED_URL}</string>
  <key>SUPublicEDKey</key><string>${SPARKLE_PUBLIC_KEY}</string>
  <key>SURequireSignedFeed</key><true/>
  <key>SUVerifyUpdateBeforeExtraction</key><true/>
  <key>SUEnableAutomaticChecks</key><true/>
SP
)
fi

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Hephzibah Bible</string>
  <key>CFBundleDisplayName</key><string>Hephzibah Bible</string>
  <key>CFBundleIdentifier</key><string>app.hephzibah.bible</string>
  <key>CFBundleExecutable</key><string>Hephzibah Bible</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>${MACOSX_DEPLOYMENT_TARGET}</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.reference</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSRequiresAquaSystemAppearance</key><false/>
  <key>NSMicrophoneUsageDescription</key><string>Hephzibah Bible uses the microphone locally on your computer to detect spoken Bible verses, record sessions, and advance Presentation Mode. Audio never leaves your device.</string>
  <key>NSAudioCaptureUsageDescription</key><string>Hephzibah Bible captures system audio locally on your computer to cleanly record and transcribe sermons or calls (Zoom, Google Meet, WhatsApp) and track spoken verses. Audio never leaves your device.</string>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleURLName</key><string>app.hephzibah.bible.passage</string>
      <key>CFBundleURLSchemes</key><array><string>bible</string></array>
      <key>CFBundleTypeRole</key><string>Viewer</string>
    </dict>
  </array>
  <key>NSHumanReadableCopyright</key><string>${COPYRIGHT}. MIT License. Bundled translations are public domain.</string>
${SPARKLE_PLIST}
</dict>
</plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null

# Signed Developer ID builds use Hardened Runtime + secure timestamp (for notarization).
# Unsigned / ad-hoc builds use a plain ad-hoc signature (required on Apple Silicon) without
# Hardened Runtime so recipients can run the app on any Mac after clearing quarantine.
if [[ -n "${SIGN_IDENTITY:-}" ]]; then
  SIGN=(codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY")
else
  SIGN=(codesign --force --sign -)
fi

if [[ "$USE_SPARKLE" == "1" ]]; then
  "${SIGN[@]}" "$FRAMEWORK/Versions/B/Autoupdate"
  "${SIGN[@]}" "$FRAMEWORK/Versions/B/Updater.app"
  "${SIGN[@]}" "$FRAMEWORK"
fi
for dylib in "$APP/Contents/Frameworks/"*.dylib; do
  [[ -f "$dylib" ]] || continue
  "${SIGN[@]}" "$dylib"
done
"${SIGN[@]}" --entitlements "$ENTITLEMENTS" "$APP"

echo "Built $APP ($VERSION, $(lipo -archs "$APP/Contents/MacOS/Hephzibah Bible"))"
