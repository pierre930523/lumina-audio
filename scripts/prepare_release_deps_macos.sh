#!/usr/bin/env bash
# Prepare vendored macOS runtime dependencies into app/macos/vendor/bin/
# Usage: bash scripts/prepare_release_deps_macos.sh [--force] [--skip-deno]
set -euo pipefail

FORCE=0
SKIP_DENO=0
for arg in "$@"; do
  case "$arg" in
    --force) FORCE=1 ;;
    --skip-deno) SKIP_DENO=1 ;;
    *) echo "Unknown argument: $arg" >&2; exit 2 ;;
  esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${REPO_ROOT}/app/macos/vendor/bin"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

mkdir -p "$OUT_DIR"

echo "=== Lumina Audio macOS Vendor Prep ==="
echo "Output dir: $OUT_DIR"

# 1. yt-dlp_macos (universal binary)
YTDLP_BIN="${OUT_DIR}/yt-dlp"
if [[ "$FORCE" -eq 1 || ! -s "$YTDLP_BIN" ]]; then
  echo "[1/3] Downloading yt-dlp_macos..."
  curl -fsSL -L -o "${TMP_DIR}/yt-dlp_macos" \
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos"
  if curl -fsSL -L -o "${TMP_DIR}/SHA2-256SUMS" \
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS"; then
    EXPECTED="$(awk '$2 == "yt-dlp_macos" { print tolower($1); exit }' "${TMP_DIR}/SHA2-256SUMS")"
    if [[ -n "$EXPECTED" ]]; then
      ACTUAL="$(shasum -a 256 "${TMP_DIR}/yt-dlp_macos" | awk '{ print tolower($1) }')"
      if [[ "$EXPECTED" != "$ACTUAL" ]]; then
        echo "SHA256 mismatch for yt-dlp_macos! expected=$EXPECTED actual=$ACTUAL" >&2
        exit 1
      fi
      echo "  [OK] SHA256 verified ($ACTUAL)"
    fi
  fi
  mv "${TMP_DIR}/yt-dlp_macos" "$YTDLP_BIN"
  chmod +x "$YTDLP_BIN"
else
  echo "[1/3] yt-dlp already present (use --force to re-download)."
fi

# 2. deno (JS runtime matching host arch)
DENO_BIN="${OUT_DIR}/deno"
if [[ "$SKIP_DENO" -eq 1 ]]; then
  echo "[2/3] Skipping deno (--skip-deno)."
elif [[ "$FORCE" -eq 1 || ! -s "$DENO_BIN" ]]; then
  ARCH="$(uname -m)"
  case "$ARCH" in
    arm64) DENO_TARGET="aarch64-apple-darwin" ;;
    x86_64) DENO_TARGET="x86_64-apple-darwin" ;;
    *) echo "Unsupported macOS architecture: $ARCH" >&2; exit 1 ;;
  esac
  echo "[2/3] Downloading deno (${DENO_TARGET})..."
  curl -fsSL -L -o "${TMP_DIR}/deno.zip" \
    "https://github.com/denoland/deno/releases/latest/download/deno-${DENO_TARGET}.zip"
  unzip -qo "${TMP_DIR}/deno.zip" -d "${TMP_DIR}/deno_extract"
  mv "${TMP_DIR}/deno_extract/deno" "$DENO_BIN"
  chmod +x "$DENO_BIN"
  echo "  [OK] deno installed for ${DENO_TARGET}"
else
  echo "[2/3] deno already present (use --force to re-download)."
fi

# 3. Licenses manifest
echo "[3/3] Writing THIRD_PARTY_LICENSES.txt..."
cat > "${OUT_DIR}/THIRD_PARTY_LICENSES.txt" <<'EOF'
Lumina Audio — Third-Party Runtime Notices (macOS)

1. yt-dlp (https://github.com/yt-dlp/yt-dlp)
   License: The Unlicense (Public Domain) and bundled PyInstaller notices.

2. Deno (https://github.com/denoland/deno)
   License: MIT License.
EOF

echo "=== macOS Vendor Prep Complete ==="
