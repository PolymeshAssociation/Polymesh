#!/usr/bin/env python3
"""Insert every session key except pq_seal into a running node via author_insertKey.

Usage: python3 pq-insert-keys.py SPEC VALIDATOR_INDEX RPC_URL SURI [BINARY]
SPEC is a chain id (`local`, `dev`, ...) or a chain spec file.
"""

import json
import subprocess
import sys
import time
import urllib.error
import urllib.request

ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
KEYS = [
    ("grandpa", "gran"),
    ("babe", "babe"),
    ("im_online", "imon"),
    ("authority_discovery", "audi"),
    ("beefy", "beef"),
]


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


spec_arg, index, suri = sys.argv[1], int(sys.argv[2]), sys.argv[4]
binary = sys.argv[5] if len(sys.argv) > 5 else "./target/release/polymesh"
if spec_arg.endswith(".json"):
    with open(spec_arg) as f:
        spec = json.load(f)
else:
    spec = json.loads(
        subprocess.check_output(
            [binary, "build-spec", "--chain", spec_arg], stderr=subprocess.DEVNULL
        )
    )

genesis = spec["genesis"]["runtimeGenesis"]
genesis = genesis.get("patch") or genesis["config"]
keys = genesis["session"]["keys"][index][2]
# A hybrid GRANDPA key (1,984 B, or 929 B with FN-DSA-512) is filed under `grpq`; `grandpa_pq`
# sits beside an ed25519 one.
if len(ss58_to_hex(keys["grandpa"])) > 2 + 64:
    KEYS[0] = ("grandpa", "grpq")
if "grandpa_pq" in keys:
    KEYS.append(("grandpa_pq", "grpq"))

for name, key_type in KEYS:
    for attempt in range(30):
        try:
            rpc("author_insertKey", [key_type, suri, ss58_to_hex(keys[name])])
            print(f"inserted {key_type}")
            break
        except (RuntimeError, urllib.error.URLError):
            if attempt == 29:
                raise
            time.sleep(1)

for name, key_type in KEYS:
    assert rpc("author_hasKey", [ss58_to_hex(keys[name]), key_type]), f"{key_type} missing"
assert not rpc("author_hasKey", [ss58_to_hex(keys["pq_seal"]), "pqsl"]), "pq_seal present"
print("all session keys present, pq_seal absent")
