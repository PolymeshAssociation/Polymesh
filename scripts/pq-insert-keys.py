#!/usr/bin/env python3
"""Insert every session key except the skipped ones into a running node via author_insertKey.

Usage: python3 pq-insert-keys.py SPEC_FILE VALIDATOR_INDEX RPC_URL SURI [BINARY]

`$PQ_SKIP_KEY_TYPES` lists the key types left out, comma-separated (default `pqsl`).
"""

import os

import json
import subprocess
import sys
import time
import urllib.request

ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


def b58dec(s):
    n = 0
    for c in s:
        n = n * 58 + ALPHABET.index(c)
    return n.to_bytes((n.bit_length() + 7) // 8, "big")


def ss58_to_hex(s):
    return "0x" + b58dec(s)[1:-2].hex()


def rpc(method, params):
    req = urllib.request.Request(
        sys.argv[3],
        data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        out = json.load(r)
    if "error" in out:
        raise RuntimeError(out["error"])
    return out["result"]


spec_file, index, suri = sys.argv[1], int(sys.argv[2]), sys.argv[4]
binary = sys.argv[5] if len(sys.argv) > 5 else "./target/release/polymesh"
if spec_file in ("local", "dev", "staging"):
    spec = json.loads(
        subprocess.check_output(
            [binary, "build-spec", "--chain", spec_file],
            stderr=subprocess.DEVNULL,
        )
    )
else:
    with open(spec_file) as f:
        spec = json.load(f)

keys = spec["genesis"]["runtimeGenesis"]["patch"]["session"]["keys"][index][2]
SKIP = set(os.environ.get("PQ_SKIP_KEY_TYPES", "pqsl").split(","))
ALL_KEY_TYPES = [
    ("grandpa", "gran"),
    ("babe", "babe"),
    ("im_online", "imon"),
    ("authority_discovery", "audi"),
    ("beefy", "beef"),
    ("pq_seal", "pqsl"),
    ("im_online_pq", "impq"),
    ("grandpa_pq", "grpq"),
]
KEY_TYPES = [(name, key_type) for name, key_type in ALL_KEY_TYPES if key_type not in SKIP]
for name, key_type in KEY_TYPES:
    for attempt in range(30):
        try:
            rpc("author_insertKey", [key_type, suri, ss58_to_hex(keys[name])])
            print(f"inserted {key_type}")
            break
        except (RuntimeError, urllib.error.URLError) as e:
            if attempt == 29:
                raise
            time.sleep(1)

# Verify every inserted key is present (author_hasKey takes the raw public hex).
for name, key_type in KEY_TYPES:
    assert rpc("author_hasKey", [ss58_to_hex(keys[name]), key_type]), f"{key_type} missing"
# The spec's keys of the skipped types are the ones the runtime expects; assert they are absent.
for name, key_type in ALL_KEY_TYPES:
    if key_type in SKIP:
        assert not rpc("author_hasKey", [ss58_to_hex(keys[name]), key_type]), f"{key_type} present"
print(f"session keys present except {','.join(sorted(SKIP))}")
