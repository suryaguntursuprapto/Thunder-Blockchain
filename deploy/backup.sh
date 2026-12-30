#!/usr/bin/env bash
# ---------------------------------------------------------------------------
#  Thunder Network: back up a node's chain data (run as root).
# ---------------------------------------------------------------------------
#  Stops the node for the copy (RocksDB files are only consistent while it is
#  stopped), then starts it again, even if the copy fails. Keeps the newest
#  $KEEP archives in $BACKUP_DIR.
#
#  The keystore and its password are NOT in these archives: keep the keystore
#  (encrypted) offline and the password in a password manager.
#
#  A stopped validator does not vote. With 4 equal validators the chain stops
#  while 2 are down, so never back up two validators at the same time: give
#  each host its own time in thunder-backup.timer.
# ---------------------------------------------------------------------------
set -euo pipefail
umask 077

BACKUP_DIR=${BACKUP_DIR:-/var/backups/thunder}
KEEP=${KEEP:-7}
STATE=/var/lib/thunder
SERVICE=thunder-node

[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
[ -d "$STATE/data" ] || { echo "no chain data in $STATE/data" >&2; exit 1; }
case $KEEP in '' | *[!0-9]* | 0) echo "KEEP must be a positive number" >&2; exit 1 ;; esac

install -d -m 0700 "$BACKUP_DIR"
stamp=$(date -u +%Y%m%dT%H%M%SZ)
archive="$BACKUP_DIR/data-$stamp.tar.gz"

was_active=no
if systemctl is-active --quiet "$SERVICE"; then
    was_active=yes
    systemctl stop "$SERVICE"
fi
restart() {
    if [ "$was_active" = yes ]; then
        systemctl start "$SERVICE"
    fi
}
trap restart EXIT

tar -C "$STATE" -czf "$archive.partial" data
mv "$archive.partial" "$archive"
cp /etc/thunder/genesis.json "$BACKUP_DIR/genesis-$stamp.json"

restart
trap - EXIT

# Drop all but the newest $KEEP archives (and their genesis copies). The
# names carry UTC timestamps, so name order is age order.
find "$BACKUP_DIR" -maxdepth 1 -name 'data-*.tar.gz' | sort -r | tail -n +$((KEEP + 1)) | while read -r old; do
    rm -f -- "$old" "$BACKUP_DIR/genesis-$(basename "$old" .tar.gz | cut -d- -f2-).json"
done

echo "backup: $archive ($(du -h "$archive" | cut -f1))"
