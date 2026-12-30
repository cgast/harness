#!/usr/bin/env sh
# Harness binary installer for macOS & Linux (no sudo required).
# Downloads the latest (or specified) GitHub Release binary, verifies its SHA-256
# checksum against SHA256SUMS.txt, and installs `harness` into ~/.local/bin.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/cgast/harness/main/scripts/install.sh | sh
#   HARNESS_VERSION=v0.2.0 sh install.sh

set -eu

REPO="${HARNESS_REPO:-cgast/harness}"
INSTALL_DIR="${HARNESS_INSTALL_DIR:-$HOME/.local/bin}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}:${ARCH}" in
  Darwin:arm64|Darwin:aarch64)
    TARGET="aarch64-apple-darwin"
    ;;
  Darwin:x86_64)
    TARGET="x86_64-apple-darwin"
    ;;
  Linux:x86_64|Linux:amd64)
    # Prefer static musl binary so it works cleanly across NixOS, Alpine, Debian, Arch, etc.
    TARGET="x86_64-unknown-linux-musl"
    ;;
  Linux:aarch64|Linux:arm64)
    TARGET="aarch64-unknown-linux-gnu"
    ;;
  *)
    echo "Unsupported platform: ${OS} ${ARCH}" >&2
    exit 1
    ;;
esac

if [ -n "${HARNESS_VERSION:-}" ]; then
  TAG="${HARNESS_VERSION}"
else
  TAG="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    | head -n 1)"
fi

if [ -z "${TAG}" ]; then
  echo "Failed to determine latest release tag from GitHub (${REPO})." >&2
  exit 1
fi

ARCHIVE="harness-${TAG}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

echo "Downloading ${ARCHIVE} (${TAG})..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

echo "Verifying SHA-256 checksum..."
EXPECTED="$(grep "  ${ARCHIVE}\$" "${TMP_DIR}/SHA256SUMS.txt" | awk '{print $1}')"
if [ -z "${EXPECTED}" ]; then
  echo "Checksum entry for ${ARCHIVE} not found in SHA256SUMS.txt" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{print $1}')"
else
  echo "Neither sha256sum nor shasum found; cannot verify download." >&2
  exit 1
fi

if [ "${EXPECTED}" != "${ACTUAL}" ]; then
  echo "Checksum mismatch! expected=${EXPECTED} actual=${ACTUAL}" >&2
  exit 1
fi

tar -C "${TMP_DIR}" -xzf "${TMP_DIR}/${ARCHIVE}"
mkdir -p "${INSTALL_DIR}"
install -m 755 "${TMP_DIR}/harness-${TAG}-${TARGET}/harness" "${INSTALL_DIR}/harness"

echo "Installed harness ${TAG} to ${INSTALL_DIR}/harness"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo "Note: add ${INSTALL_DIR} to your PATH, e.g.:"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac
