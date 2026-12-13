#!/usr/bin/env bash
# Builds a ready-to-share unsigned macOS package of Hephzibah Bible (no paid Apple Developer ID needed).
#
# Usage:
#   scripts/package-macos-unsigned.sh              # native Mac architecture (fast)
#   UNIVERSAL=1 scripts/package-macos-unsigned.sh  # Apple Silicon + Intel universal zip
#
# Output in dist/:
#   dist/Hephzibah-Bible-<version>-macOS.zip
#     ├── Hephzibah Bible.app
#     ├── Install Hephzibah Bible.command   (1-click installer: copies to /Applications, clears quarantine, opens app)
#     └── READ ME FIRST.txt
#
# Optional: create `.env.keys` (gitignored; see `.env.keys.example`) before running this script to
# bake your API keys into the build so recipients don't have to set up their own keys.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "package-macos-unsigned.sh must run on macOS" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
ARCH_TAG="$(uname -m)"
if [[ "${UNIVERSAL:-0}" == "1" ]]; then
  ARCH_TAG="universal"
fi

if [[ -f "$ROOT/.env.keys" ]]; then
  echo "==> Found .env.keys — configured API keys will be bundled into Hephzibah Bible."
else
  echo "==> Note: no .env.keys file found (using env vars if set, otherwise no bundled API keys)."
fi

# Build the ad-hoc signed Hephzibah Bible.app
SIGN_IDENTITY="" scripts/bundle-macos.sh

APP="$ROOT/dist/Hephzibah Bible.app"
STAGE_NAME="Hephzibah-Bible-${VERSION}-macOS-${ARCH_TAG}"
STAGE="$ROOT/dist/$STAGE_NAME"
ZIP="$ROOT/dist/${STAGE_NAME}.zip"

rm -rf "$STAGE" "$ZIP"
mkdir -p "$STAGE"
ditto "$APP" "$STAGE/Hephzibah Bible.app"

cat > "$STAGE/Install Hephzibah Bible.command" <<'CMD'
#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="$HERE/Hephzibah Bible.app"
DEST="/Applications/Hephzibah Bible.app"

if [[ ! -d "$SRC" ]]; then
  echo "Could not find 'Hephzibah Bible.app' next to this installer."
  echo "Make sure you extracted the zip file first."
  read -r -p "Press Enter to close..." _
  exit 1
fi

echo "Installing Hephzibah Bible to /Applications..."
rm -rf "$DEST" 2>/dev/null || true
if ! ditto "$SRC" "$DEST" 2>/dev/null; then
  echo "Admin permission is needed to copy into /Applications:"
  sudo rm -rf "$DEST"
  sudo ditto "$SRC" "$DEST"
fi

echo "Clearing macOS download quarantine so the app opens cleanly..."
xattr -cr "$DEST" 2>/dev/null || sudo xattr -cr "$DEST"

echo "Done! Opening Hephzibah Bible..."
open "$DEST"
CMD
chmod +x "$STAGE/Install Hephzibah Bible.command"

cat > "$STAGE/READ ME FIRST.txt" <<'TXT'
Hephzibah Bible for macOS
=========================

Because this build is shared directly (without a paid Apple Developer ID),
macOS may warn you the first time you open a downloaded file.

EASIEST WAY TO INSTALL (10 seconds):
1. Double-click "Install Hephzibah Bible.command".
   - If macOS says it cannot be opened: RIGHT-CLICK (or Control-click)
     "Install Hephzibah Bible.command" -> choose "Open" -> click "Open".
2. It will copy Hephzibah Bible into your Applications folder, remove the
   download quarantine flag, and launch the app automatically.
3. After that, open Hephzibah Bible normally from Applications or Spotlight!

MANUAL OPTION:
1. Drag "Hephzibah Bible.app" into your Applications folder.
2. Open Terminal and run:
     xattr -cr "/Applications/Hephzibah Bible.app"
3. Open Hephzibah Bible from Applications.
TXT

# Use ditto -c -k so macOS resource forks, permissions, and executable bit on .command stay intact.
(cd "$ROOT/dist" && ditto -c -k --sequesterRsrc --keepParent "$STAGE_NAME" "$ZIP")

echo ""
echo "Ready to share:"
ls -lh "$ZIP"
echo "Contents:"
ls -la "$STAGE"
