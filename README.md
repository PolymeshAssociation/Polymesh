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

## Post-quantum consensus

BABE blocks carry an ML-DSA-65 seal beside the sr25519 one, GRANDPA votes carry an ML-DSA-65
signature beside the ed25519 one, and ImOnline heartbeats are signed with both. Each engine has
its own phase, set by root: `Off` (PQ signatures not produced), `Shadow` (produced and checked, a
missing or invalid one is logged and counted) and `Required` (a missing or invalid one is
rejected). The design is in [docs/plans/pqc-parallel-consensus.md](docs/plans/pqc-parallel-consensus.md).

A four-validator `local` chain (Alice, Bob, Charlie, Dave) with every session key, including the
PQ seal (`pqsl`), GRANDPA PQ (`grpq`) and ImOnline PQ (`impq`) keys:

```bash
cargo build --release --features ci-runtime
cargo build --release --features ci-runtime --example pq_tx
scripts/pq-local-net.sh
```

Validator i serves RPC on port 9950+i. The header of `scripts/pq-local-net.sh` lists the options for
starting a subset, another binary for one validator, or a validator without some keys.

The phases are moved with polkadot-sdk's `substrate/bin/node/scripts/pq-net.py`, run from the
polkadot-sdk root against this net:

```bash
export PQ_BIN=../Polymesh/target/release/polymesh
export PQ_TOOL=../Polymesh/target/release/examples/pq_tx
export PQ_SESSION_KEYS="grandpa:gran:32,babe:babe:32,im_online:imon:32,authority_discovery:audi:32,beefy:beef:33,pq_seal:pqsl:1952,im_online_pq:impq:1952,grandpa_pq:grpq:1952"
python3 substrate/bin/node/scripts/pq-net.py phase shadow           # BABE seal
python3 substrate/bin/node/scripts/pq-net.py grandpa-phase shadow   # GRANDPA, from the next set
python3 substrate/bin/node/scripts/pq-net.py status
python3 substrate/bin/node/scripts/pq-net.py grandpa
```

Recovery when a phase stops the chain:

- GRANDPA stalled under `Required`: `pq-net.py grandpa-force-phase shadow DELAY BEST_FINALIZED`
  enacts a lower phase without finality. The next release lists the forced change in the chain
  spec extension `grandpaForcedChanges`, so warp sync can cross it. Until nodes run that release,
  fresh nodes sync with `--sync full`.
- BABE halted under `Required` (no author can seal): restart the validators with
  `--pq-seal-override`, which reads `Required` as `Shadow`, and lower the phase with
  `pq-net.py phase shadow`. The next release lists the blocks authored under the flag in the chain
  spec extension `pqSealExemptions`, and the validators restart without it.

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
