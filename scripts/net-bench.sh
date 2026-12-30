#!/usr/bin/env bash
# ---------------------------------------------------------------------------
#  Thunder network benchmark: N validators as separate processes on this
#  machine, connected over encrypted P2P on 127.0.0.1, loaded through their
#  JSON-RPC by netload (Core-Engine/thunder-cli/examples/netload.rs).
#
#    scripts/net-bench.sh [NODES] [SENDERS] [DIR]
#
#  Defaults: 4 nodes, 2000 senders (10,000 measured transfers), a new
#  temporary directory. Ports 31000+i (P2P) and 18000+i (RPC) must be free.
#  All nodes share this machine's cores, so CPU-bound work counts N times.
# ---------------------------------------------------------------------------
set -euo pipefail

NODES=${1:-4}
SENDERS=${2:-2000}
DIR=${3:-$(mktemp -d -t thunder-net-bench)}
ROOT=$(cd "$(dirname "$0")/.." && pwd)

cargo build --release -q --manifest-path "$ROOT/Cargo.toml" -p thunder-cli --bin thunder-cli --example netload
BIN="$ROOT/target/release/thunder-cli"
LOAD="$ROOT/target/release/examples/netload"

"$LOAD" setup --dir "$DIR" --nodes "$NODES" --senders "$SENDERS"

PIDS=()
stop() { [ ${#PIDS[@]} -gt 0 ] && kill "${PIDS[@]}" 2>/dev/null; wait 2>/dev/null || true; }
trap stop EXIT

RPCS=()
for i in $(seq 0 $((NODES - 1))); do
    BOOT=()
    [ "$i" -gt 0 ] && BOOT=(--bootnode "127.0.0.1:31000")
    "$BIN" node start --data-dir "$DIR/node$i" --port $((31000 + i)) \
        --rpc-port $((18000 + i)) --genesis "$DIR/genesis.json" \
        --secret-file "$DIR/node$i.secret" ${BOOT[@]+"${BOOT[@]}"} > "$DIR/node$i.log" 2>&1 &
    PIDS+=($!)
    RPCS+=("http://127.0.0.1:$((18000 + i))")
done
URLS=$(IFS=,; echo "${RPCS[*]}")

# Until every node answers.
for url in "${RPCS[@]}"; do
    for try in $(seq 1 300); do
        if curl -s -m 1 -X POST -H 'Content-Type: application/json' \
            -d '{"jsonrpc":"2.0","method":"thunder_blockNumber","params":{},"id":1}' \
            "$url" | grep -q height; then
            break
        fi
        if [ "$try" -eq 300 ]; then
            echo "no node answers at $url; see $DIR/node*.log" >&2
            exit 1
        fi
        sleep 0.2
    done
done

"$LOAD" run --rpc "$URLS" --senders "$SENDERS"
echo "   logs                   $DIR/node*.log"
