#!/usr/bin/env sh
# Standalone installer for dpdm-fast (macOS & Linux, zero Node.js required)
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/GrinZero/dpdm-fast/master/scripts/install.sh | sh
#   DPDM_VERSION=v1.0.14 DPDM_INSTALL_DIR=/usr/local/bin sh install.sh

set -eu

REPO="GrinZero/dpdm-fast"
INSTALL_DIR="${DPDM_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${DPDM_VERSION:-latest}"

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "Error: required command '$1' not found." >&2
    exit 1
  fi
}

need_cmd curl
need_cmd tar

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64|aarch64) TRIPLE="aarch64-apple-darwin" ;;
      x86_64|amd64)  TRIPLE="x86_64-apple-darwin" ;;
      *) echo "Unsupported macOS architecture: $ARCH" >&2; exit 1 ;;
    esac
    ;;
  Linux)
    LIBC="gnu"
    if [ -f /etc/alpine-release ] || (command -v ldd >/dev/null 2>&1 && ldd --version 2>&1 | grep -qi musl); then
      LIBC="musl"
    fi
    case "$ARCH" in
      x86_64|amd64)  TRIPLE="x86_64-unknown-linux-${LIBC}" ;;
      aarch64|arm64) TRIPLE="aarch64-unknown-linux-${LIBC}" ;;
      *) echo "Unsupported Linux architecture: $ARCH" >&2; exit 1 ;;
    esac
    ;;
  *)
    echo "Unsupported OS: $OS (on Windows, use scripts/install.ps1)" >&2
    exit 1
    ;;
esac

if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  case "$VERSION" in
    v*) TAG="$VERSION" ;;
    *)  TAG="v$VERSION" ;;
  esac
  BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
fi

ARCHIVE="dpdm-${TRIPLE}.tar.xz"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT INT TERM

echo "Downloading ${ARCHIVE}..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMPDIR}/${ARCHIVE}"

if curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMPDIR}/SHA256SUMS.txt" 2>/dev/null; then
  EXPECTED="$(grep " ${ARCHIVE}\$" "${TMPDIR}/SHA256SUMS.txt" | awk '{print $1}')"
  if [ -n "$EXPECTED" ]; then
    if command -v sha256sum >/dev/null 2>&1; then
      ACTUAL="$(sha256sum "${TMPDIR}/${ARCHIVE}" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
      ACTUAL="$(shasum -a 256 "${TMPDIR}/${ARCHIVE}" | awk '{print $1}')"
    else
      ACTUAL=""
    fi
    if [ -n "$ACTUAL" ] && [ "$ACTUAL" != "$EXPECTED" ]; then
      echo "Checksum verification failed for ${ARCHIVE}!" >&2
      echo "  expected: $EXPECTED" >&2
      echo "  actual:   $ACTUAL" >&2
      exit 1
    fi
    echo "Verified SHA256 checksum."
  fi
fi

mkdir -p "$INSTALL_DIR"
tar -xJf "${TMPDIR}/${ARCHIVE}" -C "$TMPDIR"
chmod 755 "${TMPDIR}/dpdm"
mv "${TMPDIR}/dpdm" "${INSTALL_DIR}/dpdm"

echo "Installed dpdm to ${INSTALL_DIR}/dpdm"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo ""
    echo "Add ${INSTALL_DIR} to your PATH:"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac
