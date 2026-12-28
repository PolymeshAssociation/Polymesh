#!/usr/bin/env bash
# Runs the 4-validator `local` chain (Alice, Bob, Charlie, Dave) on this machine.
#
# Usage: scripts/pq-local-net.sh [--bin PATH] [--bin-for NAME=PATH] [--chain SPEC]
#                                [--base-dir DIR] [--only NAMES] [--no-pq-seal NAMES]
#                                [--skip-keys NAME=TYPES]
#                                [--classical --bin PATH] [--prometheus] [-- EXTRA_NODE_ARGS...]
#   --bin         node binary (default: ./target/release/polymesh)
#   --bin-for     binary for one validator, e.g. "dave=./polymesh-attack"; repeatable
#   --chain       chain id or spec file (default: local)
#   --base-dir    data, keys and logs (default: a new temp dir); the chain starts fresh unless
#                 the directory already holds one
#   --only        comma-separated subset to start, e.g. "alice,bob,charlie" (one validator down)
#   --no-pq-seal  comma-separated validators started with every session key except the PQ seal key
#   --skip-keys   a validator started with every session key except the listed key types, e.g.
#                 "dave=impq,babe"; repeatable. These validators get their keys over RPC after start,
#                 and GRANDPA reads its key at a set start: restart them once `NAME.keys.log`
#                 reports the keys (the base dir keeps the keystore)
#   --classical   start without PQ keys (classical baseline binary)
#   --prometheus  serve metrics on port 9615+i
# Node i listens on p2p port 30340+i and RPC port 9950+i. Alice is the bootnode. Ctrl-C stops
# every node this script started.
set -euo pipefail
((BASH_VERSINFO[0] >= 4)) || { echo "needs bash >= 4" >&2; exit 1; }

BIN=./target/release/polymesh
CHAIN=local
NO_PQ_SEAL=""
BASE_DIR=""
ONLY="alice,bob,charlie,dave"
CLASSICAL=0
PROMETHEUS=0
EXTRA=()
declare -A BIN_FOR=()
declare -A SKIP_KEYS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin) BIN="$2"; shift 2 ;;
    --bin-for) BIN_FOR["${2%%=*}"]="${2#*=}"; shift 2 ;;
    --base-dir) BASE_DIR="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    --chain) CHAIN="$2"; shift 2 ;;
    --no-pq-seal) NO_PQ_SEAL="$2"; shift 2 ;;
    --skip-keys) SKIP_KEYS["${2%%=*}"]="${2#*=}"; shift 2 ;;
    --classical) CLASSICAL=1; shift ;;
    --prometheus) PROMETHEUS=1; shift ;;
    --) shift; EXTRA=("$@"); break ;;
    *) echo "unknown argument: $1" >&2; exit 1 ;;
  esac
done

[[ -x "$BIN" ]] || { echo "node binary not found: $BIN" >&2; exit 1; }
for name in ${NO_PQ_SEAL//,/ }; do SKIP_KEYS[$name]=pqsl; done
BASE_DIR="${BASE_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/pq-local-net.XXXXXX")}"
mkdir -p "$BASE_DIR"
echo "base dir: $BASE_DIR"

NAMES=(alice bob charlie dave)
# Alice's node key is fixed so the others can name her as bootnode.
ALICE_KEY="$BASE_DIR/alice.node-key"
[[ -f "$ALICE_KEY" ]] || printf '%064x' 1 > "$ALICE_KEY"
ALICE_PEER_ID=$("$BIN" key inspect-node-key --file "$ALICE_KEY")
BOOTNODE="/ip4/127.0.0.1/tcp/30340/p2p/$ALICE_PEER_ID"

PIDS=()
cleanup() {
  for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

for i in "${!NAMES[@]}"; do
  name="${NAMES[$i]}"
  [[ ",$ONLY," == *",$name,"* ]] || continue
  args=(
    --chain "$CHAIN"
    --base-path "$BASE_DIR/$name"
    --port $((30340 + i))
    --rpc-port $((9950 + i))
    --rpc-cors all
    --no-telemetry --no-hardware-benchmarks --no-mdns
    --unsafe-force-node-key-generation
  )
  if [[ "$PROMETHEUS" == 1 ]]; then
    args+=(--prometheus-port $((9615 + i)))
  else
    args+=(--no-prometheus)
  fi
  if [[ "$CLASSICAL" == 1 ]]; then
    suri="//${name^}"
    for kt in gran:ed25519 babe:sr25519 imon:sr25519 audi:sr25519 beef:ecdsa; do
      "$BIN" key insert --chain "$CHAIN" --base-path "$BASE_DIR/$name" \
        --suri "$suri" --key-type "${kt%%:*}" --scheme "${kt##*:}"
    done
    args+=(--validator --name "${name^}")
  elif [[ -n "${SKIP_KEYS[$name]:-}" ]]; then
    # Start without a dev seed, then insert every session key except the skipped ones through the
    # unsafe RPC.
    # `key insert --scheme` cannot build ML-DSA keys.
    args+=(--validator --name "${name^}" --rpc-methods unsafe)
  else
    args+=("--$name")
  fi
  if [[ "$name" == alice ]]; then
    args+=(--node-key-file "$ALICE_KEY")
  else
    args+=(--bootnodes "$BOOTNODE")
  fi
  bin="${BIN_FOR[$name]:-$BIN}"
  [[ -x "$bin" ]] || { echo "node binary not found: $bin" >&2; exit 1; }
  "$bin" "${args[@]}" ${EXTRA[@]+"${EXTRA[@]}"} > "$BASE_DIR/$name.log" 2>&1 &
  PIDS+=($!)
  echo "$name: pid $! bin $bin rpc ws://127.0.0.1:$((9950 + i)) log $BASE_DIR/$name.log"
  if [[ -n "${SKIP_KEYS[$name]:-}" ]]; then
    (
      PQ_SKIP_KEY_TYPES="${SKIP_KEYS[$name]}" python3 "$(dirname "$0")/pq-insert-keys.py" "$CHAIN" "$i" \
        "http://127.0.0.1:$((9950 + i))" "//${name^}" "$BIN" \
        > "$BASE_DIR/$name.keys.log" 2>&1
    ) &
    PIDS+=($!)
  fi
done

wait
