#!/usr/bin/env bash
# ---------------------------------------------------------------------------
#  Thunder Network: firewall of a node (ufw, run as root).
# ---------------------------------------------------------------------------
#  Opens SSH (rate limited) and the P2P port; on the public RPC host also
#  80/443 for nginx. JSON-RPC (8080) and /metrics stay closed: they listen on
#  127.0.0.1 only.
#
#    P2P_PORT=30303 SSH_PORT=22 PUBLIC_RPC=no ./firewall.sh
# ---------------------------------------------------------------------------
set -euo pipefail

P2P_PORT=${P2P_PORT:-30303}
SSH_PORT=${SSH_PORT:-22}
PUBLIC_RPC=${PUBLIC_RPC:-no}

[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
command -v ufw >/dev/null || { echo "ufw is not installed: apt install ufw" >&2; exit 1; }
for port in "$P2P_PORT" "$SSH_PORT"; do
    case $port in '' | *[!0-9]*) echo "not a port: $port" >&2; exit 1 ;; esac
done
case $PUBLIC_RPC in yes | no) ;; *) echo "PUBLIC_RPC must be yes or no" >&2; exit 1 ;; esac

# Refuse to lock out the SSH session this runs in.
if [ -n "${SSH_CONNECTION:-}" ]; then
    current=$(echo "$SSH_CONNECTION" | awk '{print $4}')
    if [ "$current" != "$SSH_PORT" ]; then
        echo "this SSH session uses port $current, not SSH_PORT=$SSH_PORT: refusing" >&2
        exit 1
    fi
fi

ufw default deny incoming
ufw default allow outgoing
ufw limit "$SSH_PORT/tcp" comment 'SSH'
ufw allow "$P2P_PORT/tcp" comment 'Thunder P2P'
if [ "$PUBLIC_RPC" = yes ]; then
    ufw allow 80/tcp comment 'HTTP (TLS certificates, redirect)'
    ufw allow 443/tcp comment 'Thunder RPC over HTTPS'
fi
ufw --force enable
ufw status verbose
