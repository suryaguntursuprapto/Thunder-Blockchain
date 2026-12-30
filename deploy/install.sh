#!/usr/bin/env bash
# ---------------------------------------------------------------------------
#  Thunder Network: install a node on a Debian 12 / Ubuntu 22.04+ VPS.
# ---------------------------------------------------------------------------
#  Run as root from this directory:  ./install.sh /path/to/thunder-cli
#
#  Installs the binary, the thunder user, the systemd units, the journald
#  limit and the backup script. Safe to run again (an upgrade): existing
#  settings, keys and chain data are never replaced. It does not start the
#  node; see README.md for the keystore and genesis steps first.
# ---------------------------------------------------------------------------
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
bin=${1:-}

[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
[ -n "$bin" ] && [ -f "$bin" ] || { echo "usage: $0 /path/to/thunder-cli" >&2; exit 1; }
# A binary built for another system (glibc, architecture) fails here, not
# at the first start.
"$bin" --help >/dev/null || { echo "$bin does not run on this system" >&2; exit 1; }
command -v systemctl >/dev/null || { echo "systemd is required" >&2; exit 1; }

if ! id thunder >/dev/null 2>&1; then
    useradd --system --home-dir /var/lib/thunder --no-create-home \
        --shell /usr/sbin/nologin thunder
fi

install -m 0755 "$bin" /usr/local/bin/thunder-cli.new
mv /usr/local/bin/thunder-cli.new /usr/local/bin/thunder-cli

# Settings: readable by the node's group; keys: root only (systemd passes
# them to the service as credentials).
install -d -m 0750 -o root -g thunder /etc/thunder
if [ ! -f /etc/thunder/node.env ]; then
    install -m 0640 -o root -g thunder "$here/thunder-node.env.example" /etc/thunder/node.env
fi

install -m 0644 "$here/systemd/thunder-node.service" /etc/systemd/system/thunder-node.service
install -m 0644 "$here/systemd/thunder-backup.service" /etc/systemd/system/thunder-backup.service
install -m 0644 "$here/systemd/thunder-backup.timer" /etc/systemd/system/thunder-backup.timer
install -m 0755 "$here/backup.sh" /usr/local/sbin/thunder-backup

install -d -m 0755 /etc/systemd/journald.conf.d
install -m 0644 "$here/journald-thunder.conf" /etc/systemd/journald.conf.d/thunder.conf

systemctl daemon-reload
systemctl restart systemd-journald

echo "Installed $(/usr/local/bin/thunder-cli --help | head -1 || true)"
missing=""
for f in /etc/thunder/genesis.json /etc/thunder/node.keystore /etc/thunder/keystore.password; do
    [ -f "$f" ] || missing="$missing $f"
done
if [ -n "$missing" ]; then
    echo "Before the first start, create:$missing  (README.md, steps 3-5)"
else
    echo "Ready: systemctl enable --now thunder-node"
fi
