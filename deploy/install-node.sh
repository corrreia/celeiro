#!/usr/bin/env bash
# Installs celeiro on a Debian/Ubuntu host over SSH; from then on the node
# updates itself (`celeirod settings celeiro`).
#   deploy/install-node.sh <user@host> <env-file> [bin-dir]
# bin-dir must contain `celeirod` and `workerd` built for the target's glibc
# (e.g. extracted from the Docker image: see docs/running.md). The env file holds the
# CELEIRO_BUCKET and its credentials and is installed as /etc/celeiro/env (mode 600).
set -euo pipefail
host=$1 envfile=$2 bindir=${3:-dist}
here=$(cd "$(dirname "$0")" && pwd)
scp -q "$bindir/celeirod" "$bindir/workerd" "$here/celeiro.service" "$here/sysctl.conf" "$host:/tmp/"
scp -q "$envfile" "$host:/tmp/celeiro.env"
ssh "$host" 'sudo bash -euo pipefail' <<'REMOTE'
id celeiro >/dev/null 2>&1 || useradd --system --home /var/lib/celeiro --shell /usr/sbin/nologin celeiro
v=$(/tmp/celeirod --version | cut -d' ' -f2)
install -d -o celeiro -g celeiro -m 0755 /opt/celeiro "/opt/celeiro/$v"
install -o celeiro -g celeiro -m 0755 /tmp/celeirod /tmp/workerd "/opt/celeiro/$v/"
# The node binary was `celeiro` before the rename: a unit file of that age
# runs that name.
ln -sfn celeirod "/opt/celeiro/$v/celeiro"
chown -h celeiro:celeiro "/opt/celeiro/$v/celeiro"
ln -sfn "$v" /opt/celeiro/current
chown -h celeiro:celeiro /opt/celeiro/current
install -d -m 0750 -o root -g celeiro /etc/celeiro
install -m 0640 -o root -g celeiro /tmp/celeiro.env /etc/celeiro/env
install -m 0644 /tmp/celeiro.service /etc/systemd/system/celeiro.service
install -m 0644 /tmp/sysctl.conf /etc/sysctl.d/60-celeiro.conf
rm -f /tmp/celeirod /tmp/workerd /tmp/celeiro.env /tmp/celeiro.service /tmp/sysctl.conf
sysctl -q -p /etc/sysctl.d/60-celeiro.conf
systemctl daemon-reload
systemctl enable celeiro >/dev/null 2>&1
systemctl restart celeiro
sleep 2
systemctl is-active celeiro
REMOTE
