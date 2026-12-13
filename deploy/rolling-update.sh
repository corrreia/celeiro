#!/usr/bin/env bash
# Moves running nodes to another celeiro release, one node at a time.
#   deploy/rolling-update.sh <version | release-url> <user@host>...
# A version (0.1.1) is the GitHub release v0.1.1; a URL is a directory with
# the same files (celeiro-linux-<arch>.tar.gz and its .sha256).
# A node is installed and restarted (it drains and hands its Durable
# Objects over) only while every other one answers /readyz, and must answer
# again within READY_TIMEOUT seconds (120) before the next; the script stops
# at the first that does not: a node that is down can be updated, but not
# while another is down. Nodes already on the version are skipped.
# For Proxmox and hand-installed nodes; cloud groups take a new
# celeiro_version through Terraform instead.
# SSH="ssh -J bastion" to reach the nodes another way.
set -euo pipefail
[ $# -ge 2 ] || { sed -n '2,13p' "$0" >&2; exit 2; }
target=$1
shift
case $target in
  http://* | https://* | file://*) url=${target%/} want= ;;
  *) want=${target#v} url=https://github.com/corrreia/celeiro/releases/download/v${target#v} ;;
esac
timeout=${READY_TIMEOUT:-120}
read -ra ssh <<<"${SSH:-ssh}"

on() { # <host> <script> [args]: runs a script as root on the node
  local host=$1 script=$2
  shift 2
  "${ssh[@]}" "$host" sudo sh -s -- "$@" <<<"$script"
}

# The node's own /readyz, at the address CELEIRO_OPS_LISTEN gives.
readyz='
l=$(sed -n "s/^CELEIRO_OPS_LISTEN=//p" /etc/celeiro/env 2>/dev/null | tail -n 1 | tr -d "\"")
l=${l:-0.0.0.0:8081}
h=${l%:*} p=${l##*:}
case $h in 0.0.0.0 | "") h=127.0.0.1 ;; "[::]") h="[::1]" ;; esac
curl -gs -o /dev/null -w "%{http_code}" --max-time 3 "http://$h:$p/readyz" || true'

install='
set -eu
f="celeiro-linux-$(dpkg --print-architecture).tar.gz"
tmp=$(mktemp -d)
trap "rm -rf $tmp" EXIT
cd "$tmp"
curl -fsSLo "$f" "$1/$f"
curl -fsSLo "$f.sha256" "$1/$f.sha256"
sha256sum -c --quiet "$f.sha256"
tar xzf "$f"
install -m 0755 celeiro workerd /usr/local/bin/
systemctl restart celeiro'

version() { on "$1" '/usr/local/bin/celeiro --version' | awk '{print $2}'; }

for h in "$@"; do
  for o in "$@"; do
    [ "$o" = "$h" ] && continue
    code=$(on "$o" "$readyz")
    [ "$code" = 200 ] || { echo "$o: /readyz $code; not restarting $h while it is down" >&2; exit 1; }
  done
  now=$(version "$h")
  if [ -n "$want" ] && [ "$now" = "$want" ]; then
    echo "$h: already $now"
    continue
  fi
  echo "$h: $now -> ${want:-$url}"
  on "$h" "$install" "$url"
  deadline=$((SECONDS + timeout))
  until [ "$(on "$h" "$readyz")" = 200 ]; do
    [ $SECONDS -lt $deadline ] || { echo "$h: not ready after ${timeout}s; stopping here" >&2; exit 1; }
    sleep 2
  done
  echo "$h: ready on $(version "$h")"
done
