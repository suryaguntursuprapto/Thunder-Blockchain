#!/usr/bin/env bash
# ---------------------------------------------------------------------------
#  Thunder network benchmark across machines: one validator per line of a
#  hosts file, started over SSH, loaded through their JSON-RPC by netload
#  from this machine, which then prints where each node's time went.
#
#    scripts/multi-bench.sh HOSTS_FILE [SENDERS]
#
#  HOSTS_FILE has one line per validator:  <ssh-target> <ip>
#    ssh-target  what `ssh` connects to (user@host), or `local` for this
#                machine;
#    ip          the address the other nodes and netload reach it at.
#  Lines starting with # are skipped. The first line is everyone's bootnode.
#  Nodes sharing an IP get the next ports.
#
#  Every host needs a thunder-cli built for it (cargo build --release -p
#  thunder-cli), at $REMOTE_BIN. Each run starts in a new directory under
#  $REMOTE_DIR on every host and leaves it there; its logs are copied here.
#
#  On other hosts P2P and JSON-RPC listen on $BIND_HOST, by default 0.0.0.0
#  (a cloud machine's public IP is often not on its interface), and the RPC
#  has no authentication: run this on a private network, or with the ports
#  closed to the internet. A `local` node listens on its given IP only.
#
#  Environment (defaults):
#    REMOTE_BIN  thunder-cli          the node binary on each host
#    REMOTE_DIR  /tmp/thunder-bench   where each run's directory goes
#    P2P_PORT    31000                first P2P port
#    RPC_PORT    18000                first JSON-RPC port
#    BIND_HOST   0.0.0.0              interface nodes on other hosts listen on
# ---------------------------------------------------------------------------
set -euo pipefail

HOSTS_FILE=${1:?usage: scripts/multi-bench.sh HOSTS_FILE [SENDERS]}
SENDERS=${2:-2000}
REMOTE_BIN=${REMOTE_BIN:-thunder-cli}
REMOTE_DIR=${REMOTE_DIR:-/tmp/thunder-bench}
P2P_PORT=${P2P_PORT:-31000}
RPC_PORT=${RPC_PORT:-18000}
BIND_HOST=${BIND_HOST:-0.0.0.0}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
RUN=run-$(date +%Y%m%d-%H%M%S)
DIR=$(mktemp -d -t thunder-multi-bench)

TARGETS=()
IPS=()
while read -r target ip _; do
    [ -z "${target:-}" ] && continue
    case "$target" in \#*) continue ;; esac
    TARGETS+=("$target")
    IPS+=("${ip:?missing ip for $target in $HOSTS_FILE}")
done < "$HOSTS_FILE"
NODES=${#TARGETS[@]}
[ "$NODES" -gt 0 ] || { echo "no hosts in $HOSTS_FILE" >&2; exit 1; }

# Run on node i's host; "local" runs here.
on() {
    local i=$1
    shift
    if [ "${TARGETS[$i]}" = local ]; then
        bash -c "$*"
    else
        ssh -o BatchMode=yes "${TARGETS[$i]}" "$*"
    fi
}
copy_to() {
    local i=$1 from=$2 to=$3
    if [ "${TARGETS[$i]}" = local ]; then cp "$from" "$to"; else scp -q "$from" "${TARGETS[$i]}:$to"; fi
}
copy_from() {
    local i=$1 from=$2 to=$3
    if [ "${TARGETS[$i]}" = local ]; then cp "$from" "$to"; else scp -q "${TARGETS[$i]}:$from" "$to"; fi
}

# Ports: the next pair for each further node on the same IP.
P2P=()
RPC=()
for ((i = 0; i < NODES; i++)); do
    same=0
    for ((j = 0; j < i; j++)); do
        [ "${IPS[$j]}" = "${IPS[$i]}" ] && same=$((same + 1))
    done
    P2P+=($((P2P_PORT + same)))
    RPC+=($((RPC_PORT + same)))
done

cargo build --release -q --manifest-path "$ROOT/Cargo.toml" -p thunder-cli --example netload
LOAD="$ROOT/target/release/examples/netload"
"$LOAD" setup --dir "$DIR" --nodes "$NODES" --senders "$SENDERS"

stop() {
    for ((i = 0; i < NODES; i++)); do
        local rd="$REMOTE_DIR/$RUN"
        on "$i" "[ -f $rd/node$i.pid ] && kill \$(cat $rd/node$i.pid) 2>/dev/null; true" || true
        copy_from "$i" "$rd/node$i.log" "$DIR/node$i.log" 2>/dev/null || true
    done
    echo "   logs                   $DIR/node*.log"
}
trap stop EXIT

BOOT="${IPS[0]}:${P2P[0]}"
for ((i = 0; i < NODES; i++)); do
    rd="$REMOTE_DIR/$RUN"
    on "$i" "mkdir -p $rd"
    copy_to "$i" "$DIR/genesis.json" "$rd/genesis.json"
    copy_to "$i" "$DIR/node$i.secret" "$rd/node$i.secret"
    boot=""
    [ "$i" -gt 0 ] && boot="--bootnode $BOOT"
    bin=$REMOTE_BIN
    host=$BIND_HOST
    if [ "${TARGETS[$i]}" = local ]; then
        host=${IPS[$i]}
        [ "$bin" = thunder-cli ] && bin="$ROOT/target/release/thunder-cli"
    fi
    on "$i" "nohup $bin node start --data-dir $rd/node$i --port ${P2P[$i]} --p2p-host $host \
        --rpc-port ${RPC[$i]} --rpc-host $host --genesis $rd/genesis.json \
        --secret-file $rd/node$i.secret $boot > $rd/node$i.log 2>&1 < /dev/null & echo \$! > $rd/node$i.pid"
done

URLS=()
for ((i = 0; i < NODES; i++)); do
    url="http://${IPS[$i]}:${RPC[$i]}"
    URLS+=("$url")
    for try in $(seq 1 300); do
        if curl -s -m 1 -X POST -H 'Content-Type: application/json' \
            -d '{"jsonrpc":"2.0","method":"thunder_blockNumber","params":{},"id":1}' \
            "$url" | grep -q height; then
            break
        fi
        if [ "$try" -eq 300 ]; then
            echo "no node answers at $url" >&2
            exit 1
        fi
        sleep 0.2
    done
done

"$LOAD" run --rpc "$(IFS=,; echo "${URLS[*]}")" --senders "$SENDERS"
