#!/usr/bin/env python3
"""Generate a validator's session keys in its node's keystore and print them for a chain spec.

Usage: python3 pq-session-keys.py RPC_URL [--spec SPEC_FILE --index N]

Calls `author_rotateKeys` (the node needs `--rpc-methods unsafe`), decodes the result with the
`SessionKeys_decode_session_keys` runtime API, and prints a JSON object mapping each `SessionKeys`
field to its SS58 public key. With `--spec`, writes the keys into entry N of
`genesis.runtimeGenesis.{patch,config}.session.keys` of SPEC_FILE (a non-raw spec) instead.
"""

import hashlib
import json
import sys
import urllib.request

# Key type id -> `SessionKeys` field name.
FIELDS = {
    "gran": "grandpa",
    "babe": "babe",
    "imon": "im_online",
    "audi": "authority_discovery",
    "mixn": "mixnet",
    "beef": "beefy",
    "pqsl": "pq_seal",
}
ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
SS58_PREFIX = 42


def rpc(url, method, params):
    req = urllib.request.Request(
        url,
        data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=60) as r:
        out = json.load(r)
    if "error" in out:
        raise RuntimeError(out["error"])
    return out["result"]


def compact(n):
    if n < 1 << 6:
        return bytes([n << 2])
    if n < 1 << 14:
        return ((n << 2) | 1).to_bytes(2, "little")
    if n < 1 << 30:
        return ((n << 2) | 2).to_bytes(4, "little")
    raise ValueError("length too large")


def read_compact(b, i):
    mode = b[i] & 3
    if mode == 0:
        return b[i] >> 2, i + 1
    if mode == 1:
        return int.from_bytes(b[i : i + 2], "little") >> 2, i + 2
    if mode == 2:
        return int.from_bytes(b[i : i + 4], "little") >> 2, i + 4
    raise ValueError("big-integer compact not supported")


def ss58(public):
    body = bytes([SS58_PREFIX]) + public
    checksum = hashlib.blake2b(b"SS58PRE" + body, digest_size=64).digest()[:2]
    data = body + checksum
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = ALPHABET[r] + out
    return "1" * (len(data) - len(data.lstrip(b"\0"))) + out


def decode_session_keys(url, raw):
    arg = compact(len(raw)) + raw
    res = bytes.fromhex(rpc(url, "state_call", ["SessionKeys_decode_session_keys", "0x" + arg.hex()])[2:])
    if res[0] != 1:
        raise RuntimeError("runtime could not decode the session keys")
    count, i = read_compact(res, 1)
    keys = {}
    for _ in range(count):
        length, i = read_compact(res, i)
        public = res[i : i + length]
        i += length
        key_type = res[i : i + 4].decode()
        i += 4
        keys[FIELDS.get(key_type, key_type)] = ss58(public)
    # The hybrid `grpq` key is `grandpa` when it is the only GRANDPA key, `grandpa_pq` beside an
    # ed25519 one.
    if "grpq" in keys:
        keys["grandpa_pq" if "grandpa" in keys else "grandpa"] = keys.pop("grpq")
    return keys


def main():
    args = sys.argv[1:]
    if not args or ("--spec" in args) != ("--index" in args):
        sys.exit(__doc__)
    url = args[0]
    spec = entry = None
    if "--spec" in args:
        try:
            spec_path = args[args.index("--spec") + 1]
            index = int(args[args.index("--index") + 1])
        except (IndexError, ValueError):
            sys.exit(__doc__)
        with open(spec_path) as f:
            spec = json.load(f)
        genesis = spec["genesis"].get("runtimeGenesis", {})
        genesis = genesis.get("patch") or genesis.get("config")
        if genesis is None:
            sys.exit("raw chain specs are not supported; pass the output of build-spec without --raw")
        keys_list = genesis["session"]["keys"]
        if not 0 <= index < len(keys_list):
            sys.exit(f"--index {index} out of range (spec has {len(keys_list)} validators)")
        entry = keys_list[index]
    raw = bytes.fromhex(rpc(url, "author_rotateKeys", [])[2:])
    keys = decode_session_keys(url, raw)
    if spec is None:
        print(json.dumps(keys, indent=2))
        return
    missing = set(entry[2]) - set(keys)
    if missing:
        sys.exit(f"node returned no key for: {', '.join(sorted(missing))}")
    entry[2] = {name: keys[name] for name in entry[2]}
    with open(spec_path, "w") as f:
        json.dump(spec, f, indent=2)
    print(f"wrote session keys of {entry[1]} into {spec_path}")


if __name__ == "__main__":
    main()
