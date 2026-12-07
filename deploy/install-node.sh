#!/usr/bin/env bash
# Installs or upgrades cellar on a Debian/Ubuntu host over SSH.
#   deploy/install-node.sh <user@host> <env-file> [bin-dir]
# bin-dir must contain `cellar` and `workerd` built for the target's glibc
# (e.g. extracted from the Docker image: see README). The env file holds the
# CELLAR_S3_* settings and is installed as /etc/cellar/env (mode 600).
set -euo pipefail
host=$1 envfile=$2 bindir=${3:-dist}
here=$(cd "$(dirname "$0")" && pwd)
scp -q "$bindir/cellar" "$bindir/workerd" "$here/cellar.service" "$host:/tmp/"
scp -q "$envfile" "$host:/tmp/cellar.env"
ssh "$host" 'sudo bash -euo pipefail' <<'REMOTE'
id cellar >/dev/null 2>&1 || useradd --system --home /var/lib/cellar --shell /usr/sbin/nologin cellar
install -m 0755 /tmp/cellar /tmp/workerd /usr/local/bin/
install -d -m 0750 -o root -g cellar /etc/cellar
install -m 0640 -o root -g cellar /tmp/cellar.env /etc/cellar/env
install -m 0644 /tmp/cellar.service /etc/systemd/system/cellar.service
rm -f /tmp/cellar /tmp/workerd /tmp/cellar.env /tmp/cellar.service
systemctl daemon-reload
systemctl enable cellar >/dev/null 2>&1
systemctl restart cellar
sleep 2
systemctl is-active cellar
REMOTE
