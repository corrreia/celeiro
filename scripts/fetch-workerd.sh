#!/usr/bin/env bash
# Downloads the pinned workerd release (from GitHub, as the nodes do) into
# ./bin/workerd. GITHUB=<mirror of github.com> to use a mirror.
set -euo pipefail
VERSION="${WORKERD_VERSION:-1.20261209.1}"
case "$(uname -m)" in
  x86_64) ARCH=64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) echo "unsupported arch $(uname -m)" >&2; exit 1 ;;
esac
DEST="${1:-$(dirname "$0")/../bin}"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
GITHUB="${GITHUB:-https://github.com}"
curl -fsSL "$GITHUB/cloudflare/workerd/releases/download/v${VERSION}/workerd-linux-${ARCH}.gz" | gunzip > "$TMP/workerd"
mkdir -p "$DEST"
install -m 0755 "$TMP/workerd" "$DEST/workerd"
# workerd is Apache-2.0; its license travels with the binary.
curl -fsSL "$GITHUB/cloudflare/workerd/raw/v${VERSION}/LICENSE" -o "$DEST/workerd.LICENSE"
"$DEST/workerd" --version
