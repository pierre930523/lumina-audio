#!/usr/bin/env bash
# Assemble and verify Lumina Audio macOS Release bundle (.app and optional .dmg).
# Usage: bash scripts/build_release_macos.sh [--universal] [--dmg] [--sign <identity>]
set -euo pipefail

UNIVERSAL=0
MAKE_DMG=0
SIGN_IDENTITY="-"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --universal) UNIVERSAL=1; shift ;;
    --dmg) MAKE_DMG=1; shift ;;
    --sign) SIGN_IDENTITY="${2:?missing signing identity}"; shift 2 ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="${REPO_ROOT}/app"
VENDOR_DIR="${APP_DIR}/macos/vendor/bin"
APP_BUNDLE="${APP_DIR}/build/macos/Build/Products/Release/lumina_app.app"
FRAMEWORKS_DIR="${APP_BUNDLE}/Contents/Frameworks"
RESOURCES_BIN_DIR="${APP_BUNDLE}/Contents/Resources/bin"

echo "=== Lumina Audio macOS Release Build ==="
echo "Repo root     : $REPO_ROOT"
echo "Universal     : $UNIVERSAL"
echo "Sign identity : $SIGN_IDENTITY"

# 1. Build Rust core-ffi (+ lumina CLI)
if [[ "$UNIVERSAL" -eq 1 ]]; then
  echo "[1/5] Building universal Rust core-ffi (arm64 + x86_64)..."
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  (cd "$REPO_ROOT" && cargo build --release -p core-ffi --target aarch64-apple-darwin)
  (cd "$REPO_ROOT" && cargo build --release -p core-ffi --target x86_64-apple-darwin)
  DYLIB_OUT="${REPO_ROOT}/target/release/libcore_ffi.dylib"
  CLI_OUT="${REPO_ROOT}/target/release/lumina"
  mkdir -p "${REPO_ROOT}/target/release"
  lipo -create -output "$DYLIB_OUT" \
    "${REPO_ROOT}/target/aarch64-apple-darwin/release/libcore_ffi.dylib" \
    "${REPO_ROOT}/target/x86_64-apple-darwin/release/libcore_ffi.dylib"
  lipo -create -output "$CLI_OUT" \
    "${REPO_ROOT}/target/aarch64-apple-darwin/release/lumina" \
    "${REPO_ROOT}/target/x86_64-apple-darwin/release/lumina"
else
  echo "[1/5] Building native Rust core-ffi..."
  (cd "$REPO_ROOT" && cargo build --release -p core-ffi)
  DYLIB_OUT="${REPO_ROOT}/target/release/libcore_ffi.dylib"
  CLI_OUT="${REPO_ROOT}/target/release/lumina"
fi

# 2. Build Flutter macOS release app
echo "[2/5] Running flutter build macos --release..."
(cd "$APP_DIR" && flutter build macos --release)

# 3. Embed libcore_ffi.dylib, lumina CLI, and vendored runtime binaries
echo "[3/5] Embedding native libraries and runtime tools..."
mkdir -p "$FRAMEWORKS_DIR" "$RESOURCES_BIN_DIR"
cp -f "$DYLIB_OUT" "${FRAMEWORKS_DIR}/libcore_ffi.dylib"
install_name_tool -id "@rpath/libcore_ffi.dylib" "${FRAMEWORKS_DIR}/libcore_ffi.dylib"
cp -f "$CLI_OUT" "${RESOURCES_BIN_DIR}/lumina"
chmod +x "${RESOURCES_BIN_DIR}/lumina"

if [[ -d "$VENDOR_DIR" ]]; then
  cp -Rf "${VENDOR_DIR}/." "$RESOURCES_BIN_DIR/"
  for tool in yt-dlp deno ffmpeg qjs; do
    if [[ -f "${RESOURCES_BIN_DIR}/${tool}" ]]; then
      chmod +x "${RESOURCES_BIN_DIR}/${tool}"
    fi
  done
  echo "  [OK] Copied vendor assets from $VENDOR_DIR"
else
  echo "  [WARN] $VENDOR_DIR not found; run scripts/prepare_release_deps_macos.sh first if bundling yt-dlp/deno."
fi

# 4. Codesign .app bundle
echo "[4/5] Signing app bundle (${SIGN_IDENTITY})..."
codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_BUNDLE"

# 5. Verify deliverables & optional DMG
echo "[5/5] Verifying bundle contents..."
test -s "${FRAMEWORKS_DIR}/libcore_ffi.dylib"
test -s "${RESOURCES_BIN_DIR}/lumina"
echo "  [OK] Contents/Frameworks/libcore_ffi.dylib"
echo "  [OK] Contents/Resources/bin/lumina"

if [[ "$MAKE_DMG" -eq 1 ]]; then
  DMG_PATH="${APP_DIR}/build/macos/Ovelo-macOS.dmg"
  echo "Creating DMG: $DMG_PATH"
  rm -f "$DMG_PATH"
  hdiutil create -volname "Ovelo" -srcfolder "$APP_BUNDLE" -ov -format UDZO "$DMG_PATH"
  echo "  [OK] Created $DMG_PATH"
fi

echo "=== Lumina Audio macOS Release Build SUCCEEDED ==="
