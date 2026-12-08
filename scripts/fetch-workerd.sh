#!/usr/bin/env bash
# Downloads the pinned workerd release (from npm) into ./bin/workerd.
set -euo pipefail
VERSION="${WORKERD_VERSION:-1.20261203.1}"
case "$(uname -m)" in
  x86_64) ARCH=64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) echo "unsupported arch $(uname -m)" >&2; exit 1 ;;
esac
DEST="${1:-$(dirname "$0")/../bin}"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
curl -fsSL "https://registry.npmjs.org/@cloudflare/workerd-linux-${ARCH}/-/workerd-linux-${ARCH}-${VERSION}.tgz" | tar xz -C "$TMP"
mkdir -p "$DEST"
install -m 0755 "$TMP/package/bin/workerd" "$DEST/workerd"
# workerd is Apache-2.0; its license travels with the binary.
curl -fsSL "https://raw.githubusercontent.com/cloudflare/workerd/v${VERSION}/LICENSE" -o "$DEST/workerd.LICENSE"
"$DEST/workerd" --version
