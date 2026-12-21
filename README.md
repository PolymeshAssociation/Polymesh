[![Discord](https://img.shields.io/badge/Discord-Join_our_server-blue.svg?style=social&logo=discord)](https://polymesh.network/discord) 
![Twitter Follow](https://img.shields.io/twitter/follow/PolymeshNetwork?style=social)

<img src="Polymesh-logo.svg" width="70%" alt="Polymesh"/>

# Polymesh Blockchain

Polymesh is a blockchain for regulated securities and open finance.

# Whitepaper

<https://info.polymesh.network/hubfs/Files/Polymesh-Whitepaper.pdf>

# Audit

See the `audit` folder for details of audits undertaken on the Polymesh code base.

Independent audits were completed by:  
https://www.srlabs.de/  
https://www.atredis.com/  
https://hacken.io/  
https://hashlock.com/  
https://leastauthority.com/

# Networks

We run two public networks, the mainnet and the testnet.

Generally these two networks will be at the same version of Polymesh, although they may differ briefly during an upgrade cycle.

We provide linux binaries for each release.

The latest release for Polymesh can be found at:  
<https://github.com/PolymeshAssociation/Polymesh/releases>

Generally you should be able to run the latest release for both networks, although the on-chain version of the network might differ during upgrade cycles.

Below are simple instructions for running a non-operating node (i.e. a node that does not produce blocks or vote on the correctness of other blocks).

For more details on monitoring infrastructure for nodes and running an operator node, see the https://github.com/PolymeshAssociation/polymesh-tools repository.

## Polymesh Testnet

The Testnet does not offer incentives to users to participate and test with it. It has a simple onboarding process (no-KYC required).
Each new identity's primary key receives 100,000 POLYX for testing purposes.

To run a node which connects to the Testnet, you can start your node with:

```bash
./target/release/polymesh --chain testnet
```

## Polymesh Mainnet

The public mainnet is the official Polymesh blockchain. Onboarding requires users to go through a simple KYC process (called Customer Due Diligence or CDD) in order to access the network.

To run a node which connects to the Mainnet, you can start your node with:

```bash
./target/release/polymesh --chain mainnet
```

# Operators (aka Validators)

A guide to running an operator node can be found at:

<https://github.com/PolymeshAssociation/polymesh-tools/tree/main/docs/operator>

# Documentation

Further details on Polymesh concepts and networks can be found at:

<https://developers.polymesh.network/>

Code documentation can be found at:

<https://docs.polymesh.live/>

# Build

To prepare your development environment with the required compiler and tools refer to https://docs.polkadot.com/ for instructions applicable to your operating system.

Build Wasm and native code:

```bash
cargo build --release
```

Run unit tests:

```bash
./scripts/test.sh
```

# Branches

- The `mainnet` branch tracks code deployed to the Polymesh Public Mainnet.
- The `testnet` branch tracks code deployed to the Polymesh Public Testnet.
- The `staging` branch tracks mainnet except during a release cycle where it is upgraded ahead of mainnet.
- The `develop` branch is the working branch with the latest code changes.

# Development

## Single node development chain

You can start a development chain with:

```bash
./target/release/polymesh --dev
```

Detailed logs may be shown by running the node with the following environment variables set:
`RUST_LOG=debug RUST_BACKTRACE=1 ./target/release/polymesh --dev`.

[Web Interface]: https://mainnet-app.polymesh.network/#/explorer

To access the Polymesh Chain using the [Web Interface] do the following:

1. Click on the Polymesh logo in the top-left corner of the UI. You can then select "Local Node" under the Development section.

   > Note: if the `polymesh` node above is on a different machine than your browser (e.g., a server on your local network), you'll need to use a *"custom endpoint"*, e.g., `ws://192.168.0.100:9944/`.
   > The [Web Interface] uses `https`, but your `polymesh` instance does not, so you'll need `ws://` as opposed to `wss://`.  
   > Finally, add `--rpc-external --ws-external --rpc-cors all` to the `polymesh` invocation above.

2. If you have [custom types definitions](https://github.com/PolymeshAssociation/Polymesh/blob/develop/polymesh_schema.json) that differ from the Polymesh Testnet, you can update these in [Settings](https://app.polymesh.live/#/settings) tab under the `Developer` section.

3. Reload the page.

# Post-quantum consensus keys (PoC)

On this branch, validators sign with post-quantum (PQ) keys:
- **Block seal.** Every block carries a PQ seal: a `Seal(*b"pqsl", sig)` digest item, placed before the BABE seal.
- **GRANDPA.** Votes are hybrid ed25519 + ML-DSA-65.
- **ImOnline.** Heartbeats are signed with ML-DSA-65.

BABE's VRF stays on sr25519. The consensus crates come from the polkadot-sdk branch
[`pqc-consensus-new`](https://github.com/PolymeshAssociation/polkadot-sdk/tree/pqc-consensus-new)
(`sp-consensus-pq-seal`, `pallet-pq-seal`, `sc-consensus-pq-seal`). The design, threat model and
measurements are in [docs/plans/pqc-consensus-poc.md](docs/plans/pqc-consensus-poc.md).

## Build

```bash
cargo build --release --features pq-hybrid   # ML-DSA-65 seal and ImOnline, ed25519 + ML-DSA-65 GRANDPA
cargo build --release --features pq-fn-dsa   # FN-DSA-512 seal and ImOnline, ed25519 + FN-DSA-512 GRANDPA
```

The feature fixes the key types at compile time, so every validator of a network must run a build
with the same feature. Without either feature, the seal and ImOnline still use ML-DSA-65, but
GRANDPA stays ed25519.

## Turning the seal on

The genesis flag `pqSeal.sealRequired` controls enforcement:
- **Off.** A block that carries a seal must have a valid one. A block without a seal is accepted.
- **On.** Every block needs a valid seal from its author's `pqsl` session key.

Root can change the flag on a running chain with `pqSeal.setSealRequired`. Start from a non-raw spec
and set the flag:

```bash
./target/release/polymesh build-spec --chain local > pq-spec.json
python3 -c 'import json,sys; p=sys.argv[1]; s=json.load(open(p)); s["genesis"]["runtimeGenesis"]["patch"]["pqSeal"]={"sealRequired":True}; json.dump(s,open(p,"w"),indent=2)' pq-spec.json
```

## Local network with dev keys

```bash
scripts/pq-local-net.sh --chain pq-spec.json
```

This starts Alice, Bob, Charlie and Dave with `--alice` .. `--dave`. Each node derives every session
key, PQ keys included, from its dev seed. Node `i` listens for p2p on port `30340+i` and for RPC on
port `9950+i`. Logs and data go to a temporary directory, which the script prints. Ctrl-C stops
all four nodes.

`--no-pq-seal dave` starts Dave with every session key except `pqsl`. With the seal on, Dave's
proposals fail with `seal key ... not in the keystore`, and the other three keep authoring and
finalizing.

## Network with generated keys

`polymesh key insert` cannot create ML-DSA or hybrid keys. So each validator's node generates its
own keys with `author_rotateKeys`, and the public keys go into the chain spec.
`scripts/pq-session-keys.py` does the RPC calls and the spec edit.

1. Start a throwaway node for each validator, on any chain, with a keystore directory that will
   outlive it. Use `--keystore-path`: the default keystore sits under the chain's id, which changes
   with the spec.

   ```bash
   ./target/release/polymesh --chain local --base-path /tmp/gen0 --keystore-path /srv/v0/keystore \
     --rpc-port 9950 --rpc-methods unsafe
   ```

2. Generate that validator's keys and write them into entry `0` of `session.keys` in `pq-spec.json`.
   The entry keeps its accounts; only the keys change. Repeat for each validator with its own node
   and index, then stop the throwaway nodes.

   ```bash
   python3 scripts/pq-session-keys.py http://127.0.0.1:9950 --spec pq-spec.json --index 0
   ```

   Without `--spec`, the script prints the keys as JSON instead.

3. Start each validator on the spec with its keystore. Give the first node a fixed node key, and
   give the others its address as `--bootnodes`. `polymesh key inspect-node-key --file <file>`
   prints the peer id.

   ```bash
   ./target/release/polymesh --chain pq-spec.json --validator --name v0 \
     --base-path /srv/v0/data --keystore-path /srv/v0/keystore
   ```

4. Check the headers. Each block's digest ends with a 3,316 B `pqsl` seal followed by the BABE
   seal, and `chain_getFinalizedHead` follows the head by two or three blocks.

The validators in `session.keys` must also be genesis validators of the spec, with their
identities and `validators` config. The `local` spec already sets this up for Alice to Dave. For
other accounts, edit those genesis sections too.

A validator joining a running chain calls `author_rotateKeysWithOwner(owner)` on its node, then
submits `session.setKeys(keys, proof)` from the owner account. This path is not tested yet. The
owner account still signs with a classical key; making accounts PQ is separate work.

# Unit Tests

Unit tests are packaged with the Rust code. To run these, you can execute:

```bash
cargo test --package polymesh-runtime-tests
cargo test --package pallet-validators
cargo test --package pallet-pips
cargo test --package polymesh-primitives
cargo test --package node-rpc-runtime-api
cargo test --package polymesh-transaction-payment
```

# Benchmarks

Polymesh runtime benchmarks can be run with a command that specifies the pallet and the name of the
extrinsic to be benchmarked (or `*` for all), for example:

```bash
cargo run --release --features runtime-benchmarks -- \
    benchmark pallet -p="*" -e="*"
```

Note that the CLI binary should be built in release mode and that the feature flag
`runtime-benchmarks` should be set to enable the CLI option `benchmark`.

# Debug

## Environment

Install GDB for your distribution.

## Build

Binary should be built in *debug mode*, using `cargo build` without `--release` parameter:

```bash
cargo build
```

Test cases are built in *debug mode* by default.

## Using GDB

Using `rust-gdb` you will get pretty printed values for more types than directly with `gdb`.

The following example, starts `gdb`, sets a breakpoint, and starts our compiled `polymesh`:

```bash
$> rust-gdb ./target/debug/polymesh
GNU gdb (Ubuntu 8.2.91.20190405-0ubuntu3) 8.2.91.20190405-git
Copyright (C) 2019 Free Software Foundation, Inc.
License GPLv3+: GNU GPL version 3 or later <http://gnu.org/licenses/gpl.html>
This is free software: you are free to change and redistribute it.
There is NO WARRANTY, to the extent permitted by law.
Type "show copying" and "show warranty" for details.
This GDB was configured as "x86_64-linux-gnu".
Type "show configuration" for configuration details.
For bug reporting instructions, please see:
<http://www.gnu.org/software/gdb/bugs/>.
Find the GDB manual and other documentation resources online at:
    <http://www.gnu.org/software/gdb/documentation/>.

For help, type "help".
Type "apropos word" to search for commands related to "word"...
Reading symbols from ./target/debug/polymesh...

(gdb) b balances/src/lib.rs : 390
Breakpoint 1 at 0x2b792d0: balances/src/lib.rs:390. (2 locations)

(gdb) run --dev
Starting program: ./target/debug/polymesh --dev
[Thread debugging using libthread_db enabled]
Using host libthread_db library "/lib/x86_64-linux-gnu/libthread_db.so.1".
2020-02-26 12:48:37 Running in --dev mode, RPC CORS has been disabled.
2020-02-26 12:48:37 Polymesh Node
...
```

# License

[LICENSE](https://github.com/PolymeshAssociation/Polymesh/blob/develop/LICENSE)

# Substrate Framework

Polymesh is built using the [Substrate Framework](https://www.parity.io/what-is-substrate/).

# Polymesh

[Polymesh Website](https://polymesh.network)
